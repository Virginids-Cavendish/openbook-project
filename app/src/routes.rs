use crate::AppState;
use crate::auth::{LoginError, SESSION_COOKIE, SESSION_TTL_SECS};
use crate::catalog::{ExactSearchField, ExactSearchResponse};
use crate::vector::VectorSearchResponse;
use crate::chapter::{
    EditPayload, chapter_revision, plan_contribution, validate_single_edit,
};
use crate::store::{
    ApiError, BookMeta, BookSummary, atomic_write_json, build_chapter_response,
    build_offline_manifest, canonical_inside, cover_file, direct_folders, direct_id, is_symlink,
    load_chapter_blocks, load_json_typed, load_site_book_stored, local_meta, local_summary,
    re_image_name, re_local_key, re_site_key, site_meta_from_stored, site_summary_from_stored,
    public_summary_value, public_meta_value,
};
use axum::Json;
use axum::extract::{ConnectInfo, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rand::RngCore;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};

pub const SANDBOX_SVG_CSP: &str =
    "sandbox; default-src 'none'; style-src 'unsafe-inline'";

pub fn api_error_response(err: ApiError) -> Response {
    (err.status, Json(json!({ "detail": err.detail }))).into_response()
}

pub fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("txt") => "text/plain; charset=utf-8",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn serve_file(path: &Path, custom_csp: Option<&'static str>) -> Response {
    match fs::read(path) {
        Ok(bytes) => {
            let mut resp = (
                StatusCode::OK,
                [(header::CONTENT_TYPE, HeaderValue::from_static(mime_for_path(path)))],
                bytes,
            )
                .into_response();
            if let Some(csp) = custom_csp {
                resp.headers_mut().insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(csp),
                );
            }
            resp
        }
        Err(_) => api_error_response(ApiError::not_found("文件不存在")),
    }
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6
                    .to_ipv4_mapped()
                    .map(|v4| v4.is_loopback())
                    .unwrap_or(false)
        }
    }
}

fn host_header_hostname(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::HOST)?.to_str().ok()?.trim();
    if let Some(rest) = raw.strip_prefix('[') {
        let host = rest.split(']').next()?;
        Some(host.to_ascii_lowercase())
    } else {
        let host = raw.split(':').next()?;
        Some(host.to_ascii_lowercase())
    }
}

pub fn is_local_request(state: &AppState, peer: SocketAddr, headers: &HeaderMap) -> bool {
    if state.workspace.is_none() || state.direct {
        return false;
    }
    if !is_loopback_ip(peer.ip()) {
        return false;
    }
    let host_ok = matches!(
        host_header_hostname(headers).as_deref(),
        Some("127.0.0.1") | Some("localhost") | Some("::1")
    );
    if !host_ok {
        return false;
    }
    let sfs_ok = match headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        None | Some("none") | Some("same-origin") => true,
        _ => false,
    };
    if !sfs_ok {
        return false;
    }
    let forwarded = headers.contains_key("forwarded")
        || headers.contains_key("x-forwarded-for")
        || headers.contains_key("x-forwarded-host");
    !forwarded
}

fn cookie_header_str(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::COOKIE).and_then(|v| v.to_str().ok())
}

fn is_admin_req(state: &AppState, headers: &HeaderMap) -> bool {
    state.auth.is_admin(cookie_header_str(headers))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Read,
    Edit,
    Publish,
}

fn check_permission(admin: bool, action: Action, public: bool) -> Result<(), ApiError> {
    if admin {
        return Ok(());
    }
    match action {
        Action::Read if public => Ok(()),
        Action::Read => Err(ApiError::not_found("未找到书籍")),
        Action::Edit | Action::Publish => Err(ApiError::forbidden("请先登录管理员")),
    }
}

pub fn resolve_book(
    state: &AppState,
    peer: SocketAddr,
    headers: &HeaderMap,
    key: &str,
    edition: Option<&str>,
    action: Action,
) -> Result<(PathBuf, BookMeta), ApiError> {
    let admin = is_admin_req(state, headers);
    let local_req = is_local_request(state, peer, headers);

    if state.direct || (local_req && re_local_key().is_match(key)) {
        let root = if state.direct {
            Some(state.books_dir.as_path())
        } else {
            state.workspace.as_deref()
        };
        if let Some(root_dir) = root {
            if let Some(folder) = direct_folders(root_dir, &state.app_root)
                .into_iter()
                .find(|f| direct_id(f) == key)
            {
                if !state.direct && action != Action::Read {
                    return Err(ApiError::forbidden("本机稿只在浏览器保存修改"));
                }
                let meta = local_meta(&folder, edition, state.direct, &state.toc_cache)?;
                if state.direct {
                    check_permission(admin, action, meta.public)?;
                }
                return Ok((folder, meta));
            }
        }
        if state.direct {
            return Err(ApiError::not_found("未找到书籍"));
        }
    }

    if !re_site_key().is_match(key) {
        return Err(ApiError::not_found("未找到书籍"));
    }
    let folder = state.books_dir.join(key);
    let Some(canon_folder) = canonical_inside(&folder, &state.books_dir) else {
        return Err(ApiError::not_found("未找到书籍"));
    };
    let stored = load_site_book_stored(&canon_folder)?;
    let meta = site_meta_from_stored(&canon_folder, &stored);
    check_permission(admin, action, meta.public)?;
    Ok((canon_folder, meta))
}

fn collect_visible_books(
    state: &AppState,
    peer: SocketAddr,
    headers: &HeaderMap,
) -> (bool, Vec<(PathBuf, BookSummary)>) {
    let admin = is_admin_req(state, headers);
    let local_req = is_local_request(state, peer, headers);
    let mut items = Vec::new();

    if state.direct || local_req {
        let root = if state.direct {
            Some(state.books_dir.as_path())
        } else {
            state.workspace.as_deref()
        };
        if let Some(root_dir) = root {
            for folder in direct_folders(root_dir, &state.app_root) {
                if let Ok(Some(sum)) = local_summary(&folder, None, state.direct) {
                    items.push((folder, sum));
                }
            }
        }
        if state.direct {
            return (admin, items);
        }
    }

    if let Ok(entries) = fs::read_dir(&state.books_dir) {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && !is_symlink(p)
                    && p.file_name()
                        .and_then(|s| s.to_str())
                        .map(|n| !n.starts_with('.'))
                        .unwrap_or(false)
            })
            .collect();
        dirs.sort();
        for dir in dirs {
            if let Ok(stored) = load_site_book_stored(&dir) {
                if admin || stored.public {
                    let sum = site_summary_from_stored(&dir, &stored);
                    items.push((dir, sum));
                }
            }
        }
    }

    (admin, items)
}

// ---------- Static Routes ----------

pub async fn get_home(State(state): State<Arc<AppState>>) -> Response {
    serve_file(&state.web_dir.join("index.html"), None)
}

pub async fn get_offline_worker(State(state): State<Arc<AppState>>) -> Response {
    serve_file(&state.web_dir.join("offline-worker.js"), None)
}

pub async fn get_web_asset(
    State(state): State<Arc<AppState>>,
    AxumPath(rel): AxumPath<String>,
) -> Response {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') {
        return api_error_response(ApiError::not_found("资源不存在"));
    }
    let rel_path = Path::new(&rel);
    for comp in rel_path.components() {
        if !matches!(comp, Component::Normal(_)) {
            return api_error_response(ApiError::not_found("资源不存在"));
        }
    }
    let target = state.web_dir.join(rel_path);
    let Some(canon) = canonical_inside(&target, &state.web_dir) else {
        return api_error_response(ApiError::not_found("资源不存在"));
    };
    if !canon.is_file() {
        return api_error_response(ApiError::not_found("资源不存在"));
    }
    serve_file(&canon, None)
}

// ---------- Auth Routes ----------

#[derive(Deserialize)]
pub struct LoginRequest {
    pub password: String,
}

pub async fn post_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<LoginRequest>,
) -> Response {
    if body.password.chars().count() > 200 {
        return api_error_response(ApiError::bad_request("密码长度超限"));
    }
    match state.auth.login(peer.ip(), body.password).await {
        Ok(token) => {
            let is_https = headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.eq_ignore_ascii_case("https"))
                .unwrap_or(false);
            let mut cookie = format!(
                "{}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
                SESSION_COOKIE, token, SESSION_TTL_SECS
            );
            if is_https {
                cookie.push_str("; Secure");
            }
            let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
            if let Ok(hv) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert(header::SET_COOKIE, hv);
            }
            resp
        }
        Err(LoginError::NotConfigured) => {
            api_error_response(ApiError::forbidden("请先在服务器设置管理员密码"))
        }
        Err(LoginError::RateLimited) => {
            api_error_response(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "请稍后再试"))
        }
        Err(LoginError::InvalidPassword) => {
            api_error_response(ApiError::new(StatusCode::UNAUTHORIZED, "密码不正确"))
        }
        Err(LoginError::Internal(msg)) => api_error_response(ApiError::internal(msg)),
    }
}

pub async fn post_logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    state.auth.logout(cookie_header_str(&headers));
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    let clear = format!(
        "{}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0",
        SESSION_COOKIE
    );
    if let Ok(hv) = HeaderValue::from_str(&clear) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

// ---------- Books & Reader Routes ----------

pub async fn get_books(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let st = state.clone();
    let res = tokio::task::spawn_blocking(move || collect_visible_books(&st, peer, &headers)).await;
    match res {
        Ok((admin, items)) => {
            let books: Vec<Value> = items.iter().map(|(_, s)| public_summary_value(s)).collect();
            (
                StatusCode::OK,
                Json(json!({
                    "admin": admin,
                    "books": books
                })),
            )
                .into_response()
        }
        Err(_) => api_error_response(ApiError::internal("读取书架失败")),
    }
}

#[derive(Deserialize)]
pub struct EditionQuery {
    pub edition: Option<String>,
}

pub async fn get_book(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
    Query(query): Query<EditionQuery>,
) -> Response {
    let st = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        resolve_book(&st, peer, &headers, &key, query.edition.as_deref(), Action::Read)
    })
    .await;
    match res {
        Ok(Ok((_, meta))) => (StatusCode::OK, Json(public_meta_value(&meta))).into_response(),
        Ok(Err(e)) => api_error_response(e),
        Err(_) => api_error_response(ApiError::internal("读取书籍信息失败")),
    }
}

pub async fn get_chapter(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath((key, cid)): AxumPath<(String, String)>,
    Query(query): Query<EditionQuery>,
) -> Response {
    let st = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        let (folder, meta) =
            resolve_book(&st, peer, &headers, &key, query.edition.as_deref(), Action::Read)?;
        build_chapter_response(&folder, &meta, &cid, st.direct, &st.image_registry)
    })
    .await;
    match res {
        Ok(Ok((rows, revision))) => {
            let mut resp = (StatusCode::OK, Json(rows)).into_response();
            if let Ok(hv) = HeaderValue::from_str(&revision) {
                resp.headers_mut().insert("x-chapter-revision", hv);
            }
            resp
        }
        Ok(Err(e)) => api_error_response(e),
        Err(_) => api_error_response(ApiError::internal("读取章节失败")),
    }
}

pub async fn get_cover(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
    Query(query): Query<EditionQuery>,
) -> Response {
    let st = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        let (folder, _) = resolve_book(&st, peer, &headers, &key, query.edition.as_deref(), Action::Read)?;
        cover_file(&folder).ok_or_else(|| ApiError::not_found("无封面"))
    })
    .await;
    match res {
        Ok(Ok(path)) => serve_file(&path, Some(SANDBOX_SVG_CSP)),
        Ok(Err(e)) => api_error_response(e),
        Err(_) => api_error_response(ApiError::internal("读取封面失败")),
    }
}

pub async fn get_image(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath((key, name)): AxumPath<(String, String)>,
    Query(query): Query<EditionQuery>,
) -> Response {
    let st = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        let (folder, meta) = resolve_book(&st, peer, &headers, &key, query.edition.as_deref(), Action::Read)?;
        if st.direct || meta.local {
            let path = st
                .image_registry
                .read()
                .ok()
                .and_then(|g| g.get(&(folder.clone(), name.clone())).cloned())
                .ok_or_else(|| ApiError::not_found("图片不存在"))?;
            let res_root = folder.join("数据").join("资源");
            let canon =
                canonical_inside(&path, &res_root).ok_or_else(|| ApiError::not_found("图片不存在"))?;
            if !canon.is_file() {
                return Err(ApiError::not_found("图片不存在"));
            }
            return Ok(canon);
        }
        if !re_image_name().is_match(&name) {
            return Err(ApiError::not_found("图片不存在"));
        }
        let res_root = folder.join("数据").join("资源");
        let file = res_root.join(&name);
        let canon =
            canonical_inside(&file, &res_root).ok_or_else(|| ApiError::not_found("图片不存在"))?;
        if !canon.is_file() {
            return Err(ApiError::not_found("图片不存在"));
        }
        Ok(canon)
    })
    .await;
    match res {
        Ok(Ok(path)) => serve_file(&path, None),
        Ok(Err(e)) => api_error_response(e),
        Err(_) => api_error_response(ApiError::internal("读取图片失败")),
    }
}

pub async fn get_offline_book(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
) -> Response {
    if state.direct {
        return api_error_response(ApiError::not_found("直读模式不支持离线清单"));
    }
    let st = state.clone();
    // Match the legacy snapshot contract: serialize against mutations during hashing.
    let res = tokio::task::spawn_blocking(move || {
        let _guard = st.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (folder, meta) = resolve_book(&st, peer, &headers, &key, None, Action::Read)?;
        if !meta.public || meta.local || meta.id != key {
            return Err(ApiError::not_found("此书不可离线保存"));
        }
        build_offline_manifest(&folder, &meta, &st.image_registry)
    })
    .await;
    match res {
        Ok(Ok(manifest)) => (StatusCode::OK, Json(manifest)).into_response(),
        Ok(Err(e)) => api_error_response(e),
        Err(_) => api_error_response(ApiError::internal("生成离线清单失败")),
    }
}

// ---------- Admin & Edit Routes ----------

#[derive(Deserialize)]
pub struct VisibilityRequest {
    pub public: bool,
}

pub async fn put_visibility(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath(key): AxumPath<String>,
    Json(body): Json<VisibilityRequest>,
) -> Response {
    let st = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        let _guard = st.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (folder, mut meta) = resolve_book(&st, peer, &headers, &key, None, Action::Publish)?;
        if st.direct || meta.local {
            return Err(ApiError::forbidden("只允许更改站内副本公开状态"));
        }
        let book_json = folder.join("book.json");
        let mut raw = load_json_typed::<serde_json::Map<String, Value>>(&book_json)
            .map_err(|_| ApiError::internal("读取站内书目失败"))?;
        raw.insert("public".to_string(), Value::Bool(body.public));
        atomic_write_json(&book_json, &raw)
            .map_err(|e| ApiError::internal(format!("保存公开状态失败：{}", e)))?;
        meta.public = body.public;
        Ok::<BookMeta, ApiError>(meta)
    })
    .await;
    match res {
        Ok(Ok(meta)) => (StatusCode::OK, Json(public_meta_value(&meta))).into_response(),
        Ok(Err(e)) => api_error_response(e),
        Err(_) => api_error_response(ApiError::internal("更新可见性失败")),
    }
}

pub async fn patch_chapter_edit(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath((key, cid)): AxumPath<(String, String)>,
    Json(body): Json<EditPayload>,
) -> Response {
    if body.text.chars().count() > 100_000 {
        return api_error_response(ApiError::bad_request("段落内容过长"));
    }
    let st = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        let _guard = st.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (folder, meta) = resolve_book(&st, peer, &headers, &key, None, Action::Edit)?;
        if st.direct || meta.local {
            return Err(ApiError::forbidden("只允许编辑站内副本"));
        }
        let (rows, path, mut tr) =
            load_chapter_blocks(&folder, &meta, &cid, st.direct, &st.image_registry)?;
        let Some(row) = rows.iter().find(|r| r.id == body.id) else {
            return Err(ApiError::bad_request("段落不可编辑"));
        };
        if row.kind == "figure" || row.kind == "gap" {
            return Err(ApiError::bad_request("段落不可编辑"));
        }
        let current = tr.get(&body.id).map(|s| s.as_str()).unwrap_or("");
        if current != body.previous {
            return Err(ApiError::conflict("此段已有更新，请保留输入并刷新对照"));
        }
        if let Err(err) = validate_single_edit(row, &body.text) {
            return Err(ApiError::bad_request(err));
        }
        tr.insert(body.id, body.text);
        atomic_write_json(&path, &tr)
            .map_err(|e| ApiError::internal(format!("保存译文失败：{}", e)))?;
        Ok::<(), ApiError>(())
    })
    .await;
    match res {
        Ok(Ok(())) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Ok(Err(e)) => api_error_response(e),
        Err(_) => api_error_response(ApiError::internal("保存段落失败")),
    }
}

#[derive(Deserialize)]
pub struct ContributionApplyRequest {
    pub edition: String,
    pub selected: Vec<EditPayload>,
}

#[derive(Deserialize)]
pub struct ContributionUndoRequest {
    pub edition: String,
    pub transaction: String,
}

#[derive(Serialize, Deserialize)]
struct UndoJournal {
    book: String,
    chapter: String,
    edition: String,
    after: String,
    previous: BTreeMap<String, String>,
    #[serde(rename = "hadFile")]
    had_file: bool,
}

pub async fn patch_contributions_apply(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath((key, cid)): AxumPath<(String, String)>,
    Json(body): Json<ContributionApplyRequest>,
) -> Response {
    if body.edition.is_empty()
        || body.edition.chars().count() > 120
        || body.selected.is_empty()
        || body.selected.len() > 50
    {
        return api_error_response(ApiError::bad_request("改稿请求参数无效"));
    }
    let st = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        let _guard = st.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (folder, meta) = resolve_book(&st, peer, &headers, &key, None, Action::Edit)?;
        if st.direct || meta.local {
            return Err(ApiError::forbidden("只允许在站内副本合入"));
        }
        if meta.edition != body.edition {
            return Err(ApiError::conflict("站内底本已变化，请重新预检"));
        }
        let (rows, path, translated) =
            load_chapter_blocks(&folder, &meta, &cid, st.direct, &st.image_registry)?;
        if is_symlink(&path) {
            return Err(ApiError::conflict("站内译文路径异常"));
        }
        let after = plan_contribution(&rows, &translated, &body.selected).map_err(|err| {
            if err.stale {
                ApiError::conflict(err.message)
            } else {
                ApiError::bad_request(err.message)
            }
        })?;

        let mut handle_bytes = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut handle_bytes);
        let handle = hex::encode(handle_bytes);

        let journal = UndoJournal {
            book: key,
            chapter: cid,
            edition: body.edition,
            after: chapter_revision(&after),
            previous: translated,
            had_file: path.is_file(),
        };
        let journal_path = st
            .data_dir
            .join("contribution-undo")
            .join(format!("{}.json", handle));
        atomic_write_json(&journal_path, &journal)
            .map_err(|e| ApiError::internal(format!("写入撤销记录失败：{}", e)))?;
        atomic_write_json(&path, &after)
            .map_err(|e| ApiError::internal(format!("写入合入译文失败：{}", e)))?;
        Ok::<String, ApiError>(handle)
    })
    .await;

    match res {
        Ok(Ok(handle)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "transaction": handle })),
        )
            .into_response(),
        Ok(Err(e)) => api_error_response(e),
        Err(_) => api_error_response(ApiError::internal("合入改稿失败")),
    }
}

pub async fn patch_contributions_undo(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxumPath((key, cid)): AxumPath<(String, String)>,
    Json(body): Json<ContributionUndoRequest>,
) -> Response {
    static RE_TXN: OnceLock<Regex> = OnceLock::new();
    let re_txn = RE_TXN.get_or_init(|| Regex::new(r"^[a-f0-9]{32}$").unwrap());
    if body.edition.is_empty() || body.edition.chars().count() > 120 || !re_txn.is_match(&body.transaction) {
        return api_error_response(ApiError::bad_request("撤销参数无效"));
    }
    let st = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        let _guard = st.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (folder, meta) = resolve_book(&st, peer, &headers, &key, None, Action::Edit)?;
        if st.direct || meta.local {
            return Err(ApiError::forbidden("只允许在站内副本合入"));
        }
        if meta.edition != body.edition {
            return Err(ApiError::conflict("站内底本已变化，请重新预检"));
        }
        let (_, path, translated) =
            load_chapter_blocks(&folder, &meta, &cid, st.direct, &st.image_registry)?;
        let journal_path = st
            .data_dir
            .join("contribution-undo")
            .join(format!("{}.json", body.transaction));
        if !journal_path.is_file() || is_symlink(&journal_path) {
            return Err(ApiError::not_found("找不到撤销记录"));
        }
        let undo = load_json_typed::<UndoJournal>(&journal_path)
            .map_err(|_| ApiError::not_found("撤销记录损坏"))?;
        if undo.book != key || undo.chapter != cid || undo.edition != body.edition {
            return Err(ApiError::not_found("撤销记录不属于本章"));
        }
        if chapter_revision(&translated) != undo.after {
            return Err(ApiError::conflict("本章在合入后又有修改，不能自动撤销"));
        }
        if undo.had_file {
            atomic_write_json(&path, &undo.previous)
                .map_err(|e| ApiError::internal(format!("恢复译文失败：{}", e)))?;
        } else if path.exists() {
            fs::remove_file(&path)
                .map_err(|e| ApiError::internal(format!("恢复译文失败：{}", e)))?;
        }
        let _ = fs::remove_file(&journal_path);
        Ok::<(), ApiError>(())
    })
    .await;

    match res {
        Ok(Ok(())) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Ok(Err(e)) => api_error_response(e),
        Err(_) => api_error_response(ApiError::internal("撤销合入失败")),
    }
}

// ---------- Cross-Book Search Routes ----------

#[derive(Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    pub q: String,
    pub mode: Option<String>,
    pub field: Option<String>,
    #[serde(default)]
    pub tags: String,
    pub shelf: Option<String>,
    pub limit: Option<usize>,
}

pub async fn get_search_status(State(state): State<Arc<AppState>>) -> Response {
    let status = state.vector_engine.status();
    // Never return configuration, paths or provider error text to an anonymous caller.
    (StatusCode::OK, Json(json!({
        "enabled": state.vector_engine.enabled(),
        "ready": status.ready,
        "indexing": status.indexing,
        "readonly": status.readonly,
    }))).into_response()
}

pub async fn get_search(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Response {
    let mode = query
        .mode
        .as_deref()
        .unwrap_or("exact")
        .trim()
        .to_ascii_lowercase();
    if mode != "semantic" && mode != "exact" {
        return api_error_response(ApiError::bad_request(
            "不支持的搜索模式，请使用 semantic 或 exact",
        ));
    }
    if query.q.chars().count() > 500 {
        return api_error_response(ApiError::bad_request("搜索词过长"));
    }
    let exact_field = if mode == "exact" {
        match ExactSearchField::parse(query.field.as_deref()) {
            Ok(f) => Some(f),
            Err(e) => return api_error_response(e),
        }
    } else {
        None
    };

    let st = state.clone();
    let res = tokio::task::spawn_blocking(move || {
        let (_, candidates) = collect_visible_books(&st, peer, &headers);
        let tags: Vec<String> = query
            .tags
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let shelf = query
            .shelf
            .as_deref()
            .filter(|s| *s == "local" || *s == "site");
        if let Some(field) = exact_field {
            let exact = st.exact_search.search(
                &candidates,
                &query.q,
                field,
                &tags,
                shelf,
                query.limit,
            );
            Ok::<Value, ApiError>(serde_json::to_value::<ExactSearchResponse>(exact).unwrap())
        } else {
            // Defense in depth: semantic providers never receive workspace/direct
            // books or private site drafts, even when the request is from an admin.
            let public_site = candidates.into_iter()
                .filter(|(_, book)| !st.direct && book.public && !book.local)
                .collect::<Vec<_>>();
            if st.vector_engine.enabled() {
                st.vector_engine.trigger_sync_all(public_site.clone());
            }
            let sem = st
                .vector_engine
                .search(&public_site, &query.q, &tags, shelf, query.limit)?;
            Ok::<Value, ApiError>(serde_json::to_value::<VectorSearchResponse>(sem).unwrap())
        }
    })
    .await;
    match res {
        Ok(Ok(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(Err(e)) => api_error_response(e),
        Err(_) => api_error_response(ApiError::internal("搜索服务执行失败")),
    }
}
