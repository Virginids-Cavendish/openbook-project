use crate::store::{atomic_write_json, load_json_typed};
use rand::RngCore;
use scrypt::{Params, scrypt};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

pub const SESSION_COOKIE: &str = "obl_session";
pub const SESSION_TTL_SECS: u64 = 12 * 3600;
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const RATE_LIMIT_MAX_ATTEMPTS: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountFile {
    pub salt: String,
    pub hash: String,
}

#[derive(Debug, Clone)]
struct SessionEntry {
    expires_at: u64,
    salt: String,
}

pub struct AuthManager {
    account_path: PathBuf,
    sessions: RwLock<HashMap<String, SessionEntry>>,
    attempts: Arc<Mutex<VecDeque<Instant>>>,
    verification: Arc<Semaphore>,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn password_hash(password: &str, salt_hex: &str) -> Result<String, String> {
    let salt = hex::decode(salt_hex).map_err(|_| "账户盐值格式无效".to_string())?;
    let params = Params::new(15, 8, 3, 64).map_err(|_| "scrypt 参数初始化失败".to_string())?;
    let mut output = [0u8; 64];
    scrypt(password.as_bytes(), &salt, &params, &mut output)
        .map_err(|_| "密码哈希计算失败".to_string())?;
    Ok(hex::encode(output))
}

pub fn set_password(account_path: &Path, password: &str) -> Result<(), String> {
    let char_len = password.chars().count();
    if !(12..=200).contains(&char_len) {
        return Err("密码长度需为 12 到 200 个字符".to_string());
    }
    let mut salt_bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt_bytes);
    let salt = hex::encode(salt_bytes);
    let hash = password_hash(password, &salt)?;
    let record = AccountFile { salt, hash };
    atomic_write_json(account_path, &record).map_err(|e| format!("写入账户文件失败：{}", e))
}

pub fn extract_cookie(cookie_header: Option<&str>, name: &str) -> Option<String> {
    let header = cookie_header?;
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim() == name {
                let val = v.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn generate_session_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

#[derive(Debug)]
pub enum LoginError {
    NotConfigured,
    RateLimited,
    InvalidPassword,
    Internal(String),
}

impl AuthManager {
    pub fn new(account_path: PathBuf) -> Self {
        Self {
            account_path,
            sessions: RwLock::new(HashMap::new()),
            attempts: Arc::new(Mutex::new(VecDeque::new())),
            verification: Arc::new(Semaphore::new(1)),
        }
    }

    pub fn account_path(&self) -> &Path {
        &self.account_path
    }

    pub fn is_admin(&self, cookie_header: Option<&str>) -> bool {
        let Some(token) = extract_cookie(cookie_header, SESSION_COOKIE) else {
            return false;
        };
        let session = {
            let guard = self.sessions.read().unwrap_or_else(|e| e.into_inner());
            guard.get(&token).cloned()
        };
        let Some(entry) = session else {
            return false;
        };
        if entry.expires_at <= unix_now() {
            return false;
        }
        let Ok(account) = load_json_typed::<AccountFile>(&self.account_path) else {
            return false;
        };
        account.salt == entry.salt
    }

    /// Global eight-failures-per-minute budget:
    /// one expensive verification at a time. Keeping the owned permit inside the
    /// blocking task prevents an abandoned HTTP request from freeing capacity
    /// before its scrypt computation and failure accounting finish.
    pub async fn login(&self, _ip: IpAddr, password: String) -> Result<String, LoginError> {
        let permit = self.verification.clone().acquire_owned().await
            .map_err(|_| LoginError::Internal("后台校验异常".to_string()))?;
        let account_path = self.account_path.clone();
        let attempts = self.attempts.clone();
        let account = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if !account_path.is_file() {
                return Err(LoginError::NotConfigured);
            }
            {
                let now = Instant::now();
                let mut queue = attempts.lock().unwrap_or_else(|e| e.into_inner());
                while queue.front().is_some_and(|front| now.duration_since(*front) >= RATE_LIMIT_WINDOW) {
                    queue.pop_front();
                }
                if queue.len() >= RATE_LIMIT_MAX_ATTEMPTS {
                    return Err(LoginError::RateLimited);
                }
            }
            let account = load_json_typed::<AccountFile>(&account_path)
                .map_err(|_| LoginError::NotConfigured)?;
            let computed = password_hash(&password, &account.salt).map_err(LoginError::Internal)?;
            let matched = computed.len() == account.hash.len()
                && bool::from(computed.as_bytes().ct_eq(account.hash.as_bytes()));
            if !matched {
                let mut queue = attempts.lock().unwrap_or_else(|e| e.into_inner());
                queue.push_back(Instant::now());
                return Err(LoginError::InvalidPassword);
            }
            Ok(account)
        })
        .await
        .map_err(|e| LoginError::Internal(format!("后台校验异常：{}", e)))??;

        let now = unix_now();
        let token = generate_session_token();
        let mut guard = self.sessions.write().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, entry| entry.expires_at > now);
        guard.insert(
            token.clone(),
            SessionEntry {
                expires_at: now + SESSION_TTL_SECS,
                salt: account.salt,
            },
        );
        Ok(token)
    }

    pub fn logout(&self, cookie_header: Option<&str>) {
        if let Some(token) = extract_cookie(cookie_header, SESSION_COOKIE) {
            let mut guard = self.sessions.write().unwrap_or_else(|e| e.into_inner());
            guard.remove(&token);
        }
    }
}


#[cfg(test)]
mod parity_tests {
    use super::*;

    const SALT: &str = "0102030405060708090a0b0c0d0e0f10";
    const PASSWORD: &str = "fictional-密码-fixture";
    // Account format: scrypt N=32768, r=8, p=3, 64 bytes.
    const HASH: &str = "b0c4cb395a562da903294e17ba7537dd0232c50b1870cef05d0f026e6e23a5d6a595485cbc00c8d514c28a1784185d3f9ba8c65bb48be523656dc8e6b892fd56";

    fn fixture() -> (tempfile::TempDir, AuthManager) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        atomic_write_json(&path, &AccountFile{salt:SALT.into(),hash:HASH.into()}).unwrap();
        (dir, AuthManager::new(path))
    }

    #[tokio::test]
    async fn account_login_logout_and_password_reset() {
        let (_dir, auth) = fixture();
        assert_eq!(password_hash(PASSWORD, SALT).unwrap(), HASH);
        let ip = "127.0.0.1".parse().unwrap();
        let token = auth.login(ip, PASSWORD.to_string()).await.unwrap();
        let cookie = format!("{SESSION_COOKIE}={token}");
        assert!(auth.is_admin(Some(&cookie)));
        auth.logout(Some(&cookie));
        assert!(!auth.is_admin(Some(&cookie)));
        let token = auth.login(ip,PASSWORD.to_string()).await.unwrap();
        let cookie = format!("{SESSION_COOKIE}={token}");
        atomic_write_json(auth.account_path(), &AccountFile{salt:"00".repeat(16),hash:HASH.into()}).unwrap();
        assert!(!auth.is_admin(Some(&cookie)));
    }

    #[tokio::test]
    async fn two_concurrent_ips_cannot_bypass_global_failure_budget() {
        let (_dir, auth) = fixture();
        auth.attempts.lock().unwrap().extend(std::iter::repeat_n(Instant::now(), 7));
        let (first, second) = tokio::join!(
            auth.login("127.0.0.1".parse().unwrap(), "wrong".into()),
            auth.login("127.0.0.2".parse().unwrap(), "wrong".into()),
        );
        assert!(matches!((first, second),
            (Err(LoginError::InvalidPassword),Err(LoginError::RateLimited)) |
            (Err(LoginError::RateLimited),Err(LoginError::InvalidPassword))));
        assert_eq!(auth.attempts.lock().unwrap().len(),8);
        assert!(matches!(auth.login("127.0.0.3".parse().unwrap(), PASSWORD.into()).await,Err(LoginError::RateLimited)));
    }
}
