use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use openbook_server::auth::set_password;
use openbook_server::catalog::normalize_tags;
use openbook_server::store::{atomic_write_json, import_site_book};
use openbook_server::{AppConfig, AppState, build_router};
use serde_json::{Value, json};
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(feature = "semantic-cloud")]
use std::sync::Mutex;
use tempfile::TempDir;
use tower::ServiceExt;

use openbook_server::vector::{
    Embedder, EmbedderInfo, l2_normalize, slugify_model,
};
#[cfg(feature = "semantic-local")]
use openbook_server::vector::{LocalOnnxEmbedder, default_model_cache_dir, dot_product};
#[cfg(feature = "semantic-cloud")]
use openbook_server::vector::OpenAiCompatEmbedder;
use std::sync::atomic::{AtomicUsize, Ordering};

struct MockConceptEmbedder {
    model_name: String,
    passage_calls: AtomicUsize,
}

impl MockConceptEmbedder {
    fn new(model_name: &str) -> Arc<Self> {
        Arc::new(Self {
            model_name: model_name.to_string(),
            passage_calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.passage_calls.load(Ordering::SeqCst)
    }

    fn vec_for(text: &str) -> Vec<f32> {
        let lower = text.to_lowercase();
        let mut v = if lower.contains("concept_alpha_philosophy")
            || lower.contains("辩证")
            || lower.contains("phenomenology")
            || lower.contains("hegel")
            || lower.contains("黑格尔")
        {
            vec![1.0, 0.0, 0.0, 0.0]
        } else if lower.contains("concept_beta_finance")
            || lower.contains("央行")
            || lower.contains("liquidity")
            || lower.contains("货币金融")
        {
            vec![0.0, 1.0, 0.0, 0.0]
        } else if lower.contains("concept_gamma_secret")
            || lower.contains("secret_unpublished_token_999")
            || lower.contains("机密未公开")
        {
            vec![0.0, 0.0, 1.0, 0.0]
        } else {
            vec![0.0, 0.0, 0.0, 1.0]
        };
        l2_normalize(&mut v);
        v
    }
}

impl Embedder for MockConceptEmbedder {
    fn info(&self) -> EmbedderInfo {
        EmbedderInfo {
            provider: "mock".to_string(),
            model: self.model_name.clone(),
            model_slug: slugify_model("mock", &self.model_name),
            dimensions: 4,
        }
    }

    fn min_score(&self) -> f32 {
        0.5
    }

    fn embed_passages(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        self.passage_calls.fetch_add(1, Ordering::SeqCst);
        Ok(texts.iter().map(|t| Self::vec_for(t)).collect())
    }

    fn embed_query(&self, query: &str) -> Result<Vec<f32>, String> {
        Ok(Self::vec_for(query))
    }
}
struct TestEnv {
    _tmp: TempDir,
    data_dir: PathBuf,
    books_dir: PathBuf,
    workspace_dir: PathBuf,
    web_dir: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let data_dir = root.join("data");
        let books_dir = data_dir.join("books");
        let workspace_dir = root.join("openbook-library");
        let web_dir = root.join("web");
        fs::create_dir_all(&books_dir).unwrap();
        fs::create_dir_all(&workspace_dir).unwrap();
        fs::create_dir_all(&web_dir).unwrap();
        fs::write(web_dir.join("index.html"), "<!doctype html><title>OpenBook Project</title>")
            .unwrap();
        fs::write(web_dir.join("offline-worker.js"), "// worker").unwrap();
        Self {
            _tmp: tmp,
            data_dir,
            books_dir,
            workspace_dir,
            web_dir,
        }
    }

    fn state(&self, site_only: bool) -> Arc<AppState> {
        self.state_with_embedder(site_only, Some(MockConceptEmbedder::new("default-mock")))
    }

    fn state_with_embedder(
        &self,
        site_only: bool,
        embedder: Option<Arc<dyn Embedder>>,
    ) -> Arc<AppState> {
        AppState::from_config(AppConfig {
            app_root: self._tmp.path().to_path_buf(),
            web_dir: self.web_dir.clone(),
            data_dir: self.data_dir.clone(),
            books_dir: self.books_dir.clone(),
            workspace: if site_only {
                None
            } else {
                Some(self.workspace_dir.clone())
            },
            direct: false,
            embedder,
            vector_readonly: false,
        })
    }

    fn add_local_book(
        &self,
        folder_name: &str,
        project_json: Value,
        chapters: &[(&str, Value)],
        editions: &[(&str, &str, Value)],
    ) -> PathBuf {
        let dir = self.workspace_dir.join(folder_name);
        fs::create_dir_all(dir.join("数据").join("原文")).unwrap();
        atomic_write_json(&dir.join("数据").join("项目.json"), &project_json).unwrap();
        for (cid, blocks) in chapters {
            atomic_write_json(
                &dir.join("数据").join("原文").join(format!("{}.json", cid)),
                blocks,
            )
            .unwrap();
        }
        for (ed, cid, tr) in editions {
            let ed_dir = dir.join("数据").join(ed);
            fs::create_dir_all(&ed_dir).unwrap();
            atomic_write_json(&ed_dir.join(format!("{}.json", cid)), tr).unwrap();
        }
        dir
    }
}

async fn send_req(
    router: &axum::Router,
    method: Method,
    uri: &str,
    peer: SocketAddr,
    headers: Vec<(&str, &str)>,
    body: Body,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8797");
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let mut req = builder.body(body).unwrap();
    req.extensions_mut().insert(ConnectInfo(peer));
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, resp_headers, bytes)
}

async fn send_json(
    router: &axum::Router,
    method: Method,
    uri: &str,
    peer: SocketAddr,
    cookie: Option<&str>,
    payload: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut hdrs = vec![("x-obl", "1"), ("content-type", "application/json")];
    if let Some(c) = cookie {
        hdrs.push(("cookie", c));
    }
    let body = match payload {
        Some(v) => Body::from(serde_json::to_vec(&v).unwrap()),
        None => Body::empty(),
    };
    let (status, resp_headers, bytes) = send_req(router, method, uri, peer, hdrs, body).await;
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, resp_headers, val)
}

#[test]
fn test_unit_chapter_validation() {
    use openbook_server::chapter::{chapter_revision, validate_chapter};
    use std::collections::BTreeMap;

    // Duplicate IDs rejected
    let src = json!([
        {"id": "B1", "kind": "paragraph", "text": "One[^1]"},
        {"id": "B1", "kind": "paragraph", "text": "Two"}
    ]);
    let (errs, _) = validate_chapter(&src, &json!({}), false);
    assert!(!errs.is_empty());

    // Footnote mismatch: error in strict mode, warning in legacy import mode
    let src2 = json!([{"id": "B1", "kind": "paragraph", "text": "Text[^a][^b]"}]);
    let tr2 = json!({"B1": "译文[^b][^a]"});
    let (errs, _) = validate_chapter(&src2, &tr2, false);
    assert_eq!(errs.len(), 1);
    let (errs2, warns2) = validate_chapter(&src2, &tr2, true);
    assert!(errs2.is_empty());
    assert_eq!(warns2.len(), 1);

    // Canonical revision determinism
    let mut m = BTreeMap::new();
    m.insert("B2".to_string(), "测试".to_string());
    m.insert("B1".to_string(), "一".to_string());
    let r1 = chapter_revision(&m);
    assert_eq!(r1.len(), 64);


}

fn loopback() -> SocketAddr {
    "127.0.0.1:54321".parse().unwrap()
}

#[tokio::test]
async fn test_core_reader_books_chapter_and_numeric_version_inheritance() {
    let env = TestEnv::new();
    env.add_local_book(
        "黑格尔导论",
        json!({"title": "黑格尔导论", "author": "测试作者", "public_tags": ["哲学", "历史"]}),
        &[(
            "C001",
            json!([
                {"id": "C001-B0001", "kind": "heading", "level": 1, "text": "Introduction"},
                {"id": "C001-B0002", "kind": "paragraph", "text": "Dialectic moves through negation."},
                {"id": "C001-B0003", "kind": "paragraph", "text": "Second paragraph kept from V1."}
            ]),
        )],
        &[
            (
                "V1",
                "C001",
                json!({
                    "C001-B0001": "导言",
                    "C001-B0002": "辩证法通过否定推进。",
                    "C001-B0003": "来自 V1 的第二段译文。"
                }),
            ),
            (
                "V2",
                "C001",
                json!({
                    "C001-B0002": "辩证法经由否定而展开（V2 修订）。"
                }),
            ),
        ],
    );
    // Source-only book with NO translation folder at all
    env.add_local_book(
        "纯原文书",
        json!({"title": "纯原文书", "public_tags": ["文学"]}),
        &[(
            "C001",
            json!([{"id": "C001-B0001", "kind": "paragraph", "text": "Only original English text."}]),
        )],
        &[],
    );

    let router = build_router(env.state(false));
    let (st, _, books_resp) = send_json(&router, Method::GET, "/api/books", loopback(), None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(books_resp.get("preset_tags").is_none());

    let books = books_resp["books"].as_array().unwrap();
    assert_eq!(books.len(), 2);
    let hegel = books.iter().find(|b| b["title"] == "黑格尔导论").unwrap();
    assert_eq!(hegel["edition"], "V2");
    assert_eq!(hegel["local"], true);
    assert_eq!(hegel["public_tags"], json!(["哲学", "历史"]));
    assert!(hegel.get("tags").is_none());

    let hegel_id = hegel["id"].as_str().unwrap();
    let (st, _, meta) = send_json(
        &router,
        Method::GET,
        &format!("/api/book/{}?edition=V2", hegel_id),
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(meta["toc"][0]["title"], "导言");
    assert_eq!(meta["toc"][0]["id"], "C001");

    // Verify numeric version inheritance (V2 inherits B0001 & B0003 from V1!)
    let (st, ch_headers, ch) = send_json(
        &router,
        Method::GET,
        &format!("/api/book/{}/chapter/C001?edition=V2", hegel_id),
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(ch_headers.contains_key("x-chapter-revision"));
    let rows = ch.as_array().unwrap();
    assert_eq!(rows[0]["translated"], "导言");
    assert_eq!(rows[1]["translated"], "辩证法经由否定而展开（V2 修订）。");
    assert_eq!(rows[2]["translated"], "来自 V1 的第二段译文。");
    assert_eq!(rows[1]["versions"]["V1"], "辩证法通过否定推进。");

    // Source-only book must open cleanly without error
    let raw_book = books.iter().find(|b| b["title"] == "纯原文书").unwrap();
    let raw_id = raw_book["id"].as_str().unwrap();
    let (st, _, raw_ch) = send_json(
        &router,
        Method::GET,
        &format!("/api/book/{}/chapter/C001?edition=V1", raw_id),
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(raw_ch[0]["translated"], "");
    assert_eq!(raw_ch[0]["text"], "Only original English text.");
}

#[tokio::test]
async fn test_admin_login_rate_limit_edit_contributions_and_offline() {
    let env = TestEnv::new();
    let src_dir = env.add_local_book(
        "demo-src",
        json!({"title": "示例译本", "author": "编辑部", "tags": ["文学"]}),
        &[(
            "C001",
            json!([
                {"id": "C001-B0001", "kind": "heading", "level": 1, "text": "Title"},
                {"id": "C001-B0002", "kind": "paragraph", "text": "Body with note[^1]."}
            ]),
        )],
        &[(
            "V1",
            "C001",
            json!({"C001-B0001": "标题", "C001-B0002": "带注码正文[^1]。"}),
        )],
    );
    // Add static SVG cover
    fs::create_dir_all(src_dir.join("数据").join("资源")).unwrap();
    fs::write(
        src_dir.join("数据").join("资源").join("封面.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10"/></svg>"#,
    )
    .unwrap();

    import_site_book(
        &src_dir,
        &env.books_dir,
        &env.data_dir,
        "demo-site",
        "示例译本",
        "编辑部",
        "V1",
        "C001",
        1,
        false, // start unpublished
    )
    .unwrap();

    set_password(&env.data_dir.join("account.json"), "correct-admin-password-2026").unwrap();
    let router = build_router(env.state(true));

    // Unpublished book is hidden from guest
    let (st, _, _) = send_json(&router, Method::GET, "/api/book/demo-site", loopback(), None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = send_json(
        &router,
        Method::GET,
        "/api/offline/book/demo-site",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Establish an admin session before consuming the global failure budget.
    let (st, login_hdrs, _) = send_json(
        &router,
        Method::POST,
        "/api/login",
        loopback(),
        None,
        Some(json!({"password": "correct-admin-password-2026"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let set_cookie = login_hdrs
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();

    // Authentication contract: eight failed attempts are a global budget across IPs.
    let bad_ip: SocketAddr = "127.0.0.2:40000".parse().unwrap();
    for _ in 0..8 {
        let (st, _, _) = send_json(
            &router,
            Method::POST,
            "/api/login",
            bad_ip,
            None,
            Some(json!({"password": "wrong-password-123"})),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/login",
        bad_ip,
        None,
        Some(json!({"password": "correct-admin-password-2026"})),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

    let (st, _, _) = send_json(
        &router,
        Method::POST,
        "/api/login",
        loopback(),
        None,
        Some(json!({"password": "correct-admin-password-2026"})),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

    // Publish via PUT /api/book/{key}/visibility
    let (st, _, vis) = send_json(
        &router,
        Method::PUT,
        "/api/book/demo-site",
        loopback(),
        Some(&cookie),
        Some(json!({"public": true})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(vis["public"], true);

    // Cover has sandbox CSP; path traversal on /asset is rejected
    let (st, cov_hdrs, _) = send_req(
        &router,
        Method::GET,
        "/api/book/demo-site/cover",
        loopback(),
        vec![],
        Body::empty(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        cov_hdrs.get(header::CONTENT_SECURITY_POLICY).unwrap(),
        &HeaderValue::from_static("sandbox; default-src 'none'; style-src 'unsafe-inline'")
    );
    let (st, _, _) = send_req(
        &router,
        Method::GET,
        "/api/book/demo-site/asset/..%2F..%2Fbook.json",
        loopback(),
        vec![],
        Body::empty(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Offline manifest now works and includes book meta, chapter, and cover
    let (st, _, manifest) = send_json(
        &router,
        Method::GET,
        "/api/offline/book/demo-site",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(manifest["files"]["/api/book/demo-site"].is_object());
    assert!(manifest["files"]["/api/book/demo-site/chapter/C001"].is_object());
    assert!(manifest["files"]["/api/book/demo-site/cover"].is_object());

    // Edit chapter: footnote mismatch -> 400; stale previous -> 409; valid -> 200
    let (st, _, _) = send_json(
        &router,
        Method::PATCH,
        "/api/book/demo-site/chapter/C001",
        loopback(),
        Some(&cookie),
        Some(json!({"id": "C001-B0002", "previous": "带注码正文[^1]。", "text": "丢失注码。"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, _, _) = send_json(
        &router,
        Method::PATCH,
        "/api/book/demo-site/chapter/C001",
        loopback(),
        Some(&cookie),
        Some(json!({"id": "C001-B0002", "previous": "过期旧文", "text": "新文[^1]。"})),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Contribution apply + undo
    let (st, _, apply_resp) = send_json(
        &router,
        Method::PATCH,
        "/api/book/demo-site/chapter/C001/contributions",
        loopback(),
        Some(&cookie),
        Some(json!({
            "edition": "V1",
            "selected": [
                {"id": "C001-B0002", "previous": "带注码正文[^1]。", "text": "已校订正文[^1]。"}
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let txn = apply_resp["transaction"].as_str().unwrap().to_string();

    let (_, _, ch_after) = send_json(
        &router,
        Method::GET,
        "/api/book/demo-site/chapter/C001",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(ch_after[1]["translated"], "已校订正文[^1]。");

    let (st, _, _) = send_json(
        &router,
        Method::PATCH,
        "/api/book/demo-site/chapter/C001/contributions/undo",
        loopback(),
        Some(&cookie),
        Some(json!({"edition": "V1", "transaction": txn})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (_, _, ch_restored) = send_json(
        &router,
        Method::GET,
        "/api/book/demo-site/chapter/C001",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(ch_restored[1]["translated"], "带注码正文[^1]。");
}

#[tokio::test]
async fn test_security_middleware_csrf_and_streaming_body_limit() {
    let env = TestEnv::new();
    let router = build_router(env.state(false));

    // Missing X-OBL header -> 403
    let (st, _, _) = send_req(
        &router,
        Method::POST,
        "/api/logout",
        loopback(),
        vec![],
        Body::empty(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Cross-site Sec-Fetch-Site -> 403
    let (st, _, _) = send_req(
        &router,
        Method::POST,
        "/api/logout",
        loopback(),
        vec![("x-obl", "1"), ("sec-fetch-site", "cross-site")],
        Body::empty(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Mismatched Origin -> 403
    let (st, _, _) = send_req(
        &router,
        Method::POST,
        "/api/logout",
        loopback(),
        vec![("x-obl", "1"), ("origin", "https://evil.example")],
        Body::empty(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Streaming body exceeding 512 KiB without Content-Length header -> 413
    let big = vec![b'a'; 600 * 1024];
    let (st, _, _) = send_req(
        &router,
        Method::POST,
        "/api/login",
        loopback(),
        vec![("x-obl", "1"), ("content-type", "application/json")],
        Body::from(big),
    )
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    // The unpublished upload preview route must remain unmounted.
    let big_txt = "第一章 大文本测试\n\n".to_string() + &"这是一段测试正文。".repeat(30_000);
    assert!(big_txt.len() > 600 * 1024);
    let (st, _, _) = send_req(
        &router,
        Method::POST,
        "/api/library/upload/preview?filename=big.txt",
        loopback(),
        vec![("x-obl", "1"), ("content-type", "application/octet-stream")],
        Body::from(big_txt),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_tags_and_cross_book_search_with_visibility_isolation() {
    assert_eq!(
        normalize_tags(&[
            "经济学".into(),
            "未知标签".into(),
            "历史".into(),
            "历史".into()
        ]),
        vec!["历史".to_string(), "经济学".to_string()]
    );

    let env = TestEnv::new();
    let phi = env.add_local_book(
        "辩证法讲义",
        json!({"title": "辩证法讲义", "author": "甲", "public_tags": ["哲学", "历史"]}),
        &[(
            "C001",
            json!([
                {"id": "C001-B0001", "kind": "heading", "level": 1, "text": "Hegel and Spirit"},
                {"id": "C001-B0002", "kind": "paragraph", "text": "Phenomenology of Spirit unfolds dialectically."}
            ]),
        )],
        &[(
            "V1",
            "C001",
            json!({
                "C001-B0001": "黑格尔与精神",
                "C001-B0002": "精神现象学在辩证运动中不断展开。"
            }),
        )],
    );
    let fin = env.add_local_book(
        "货币金融导论",
        json!({"title": "货币金融导论", "author": "乙", "public_tags": ["金融学", "经济学"]}),
        &[(
            "C001",
            json!([{"id": "C001-B0001", "kind": "paragraph", "text": "Central bank liquidity and interest rates."}]),
        )],
        &[("V1", "C001", json!({"C001-B0001": "央行流动性与利率传导机制。"}))],
    );

    // Import published snapshots for semantic mode. Workspace sources remain
    // accessible to local exact search, never transmit/index them implicitly.
    for (src, key, title, author) in [(&phi, "public-phi", "辩证法讲义", "甲"),
                                      (&fin, "public-fin", "货币金融导论", "乙")] {
        import_site_book(src, &env.books_dir, &env.data_dir, key, title, author,
            "V1", "C001", 0, true).unwrap();
    }

    // Unpublished site draft book containing secret token
    let secret_src = env.add_local_book(
        "_hidden_src",
        json!({"title": "未上架草稿", "public_tags": ["密码学"]}),
        &[(
            "C001",
            json!([{"id": "C001-B0001", "kind": "paragraph", "text": "SECRET_UNPUBLISHED_TOKEN_999"}]),
        )],
        &[("V1", "C001", json!({"C001-B0001": "机密未公开内容 SECRET_UNPUBLISHED_TOKEN_999"}))],
    );
    import_site_book(
        &secret_src,
        &env.books_dir,
        &env.data_dir,
        "draft-secret",
        "未上架草稿",
        "",
        "V1",
        "C001",
        0,
        false,
    )
    .unwrap();
    fs::remove_dir_all(&secret_src).unwrap();

    set_password(&env.data_dir.join("account.json"), "search-admin-password-2026").unwrap();
    let state = env.state(false);
    state.vector_engine.trigger_sync_all(state.all_indexable_books().into_iter()
        .filter(|(_, book)| book.public && !book.local).collect());
    state.vector_engine.wait_idle();
    let router = build_router(state.clone());

    // Verify /api/search/status reports ready index
    let (st, _, idx_status) = send_json(
        &router,
        Method::GET,
        "/api/search/status",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(idx_status["ready"], true);
    assert_eq!(idx_status["enabled"], true);
    assert!(idx_status.get("indexed_books").is_none());
    assert_eq!(state.vector_engine.status().indexed_books, 2);

    // Guest cannot find unpublished site book even via matching concept vector
    let (st, _, res) = send_json(
        &router,
        Method::GET,
        "/api/search?mode=semantic&q=concept_gamma_secret",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["total_books"], 0);
    assert_eq!(res["total_hits"], 0);

    // Pure vector search with ZERO literal text overlap retrieves philosophy book by cosine similarity
    let (st, _, res) = send_json(
        &router,
        Method::GET,
        "/api/search?mode=semantic&q=concept_alpha_philosophy&shelf=site",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["total_books"], 1);
    assert!(res["hits"][0]["score"].as_f64().unwrap() > 0.99);
    assert_eq!(res["hits"][0]["book_title"], "辩证法讲义");

    // Exact substring present in book ("利率传导机制") with orthogonal vector returns 0 (no exact fallback!)
    let (st, _, no_exact) = send_json(
        &router,
        Method::GET,
        "/api/search?mode=semantic&q=%E5%88%A9%E7%8E%87%E4%BC%A0%E5%AF%BC%E6%9C%BA%E5%88%B6&shelf=site",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(no_exact["total_hits"], 0);

    // Combined tag + vector filtering
    let (st, _, res) = send_json(
        &router,
        Method::GET,
        "/api/search?mode=semantic&q=concept_alpha_philosophy&tags=%E5%93%B2%E5%AD%A6,%E5%8E%86%E5%8F%B2&shelf=site",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res["total_books"], 1);

    let (st, _, res_mismatch) = send_json(
        &router,
        Method::GET,
        "/api/search?mode=semantic&q=concept_alpha_philosophy&tags=%E9%87%91%E8%9E%8D%E5%AD%A6&shelf=site",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res_mismatch["total_books"], 0);

    // Explicit local semantic requests return no books, even with injected mock.
    let (st, _, local_semantic) = send_json(&router, Method::GET,
        "/api/search?mode=semantic&q=concept_alpha_philosophy&shelf=local",
        loopback(), None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(local_semantic["total_hits"], 0);

    // Default search is exact, reading the existing workspace without a vector model.
    let (st, _, exact) = send_json(&router, Method::GET,
        "/api/search?q=Dialectically&shelf=local", loopback(), None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(exact["mode"], "exact");
    assert_eq!(exact["total_books"], 1);
    let (st, _, secret_exact) = send_json(&router, Method::GET,
        "/api/search?q=SECRET_UNPUBLISHED_TOKEN_999&shelf=site", loopback(), None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(secret_exact["total_books"], 0);

    // Book tags are managed as source metadata; there is no HTTP tag mutation endpoint.
    let (_, _, books_resp) = send_json(&router, Method::GET, "/api/books", loopback(), None, None).await;
    let fin_id = books_resp["books"].as_array().unwrap().iter()
        .find(|b| b["title"] == "货币金融导论" && b["local"] == true).unwrap()["id"].as_str().unwrap();
    let info_path = env.workspace_dir.join("货币金融导论/数据/项目.json");
    let before = fs::read(&info_path).unwrap();
    let (st, _, _) = send_json(
        &router, Method::PUT, &format!("/api/book/{}/tags", fin_id), loopback(), None,
        Some(json!({"tags": ["经济学", "数学", "金融学"]})),
    ).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(before, fs::read(info_path).unwrap());

}



#[tokio::test]
async fn test_real_tcp_chunked_streaming_body_limit() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let env = TestEnv::new();
    let router = build_router(env.state(false));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    // Send a Transfer-Encoding: chunked request exceeding 512 KiB to /api/login
    // Reading concurrently prevents Windows TCP RST when the server returns 413 mid-stream.
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (mut rx, mut tx) = stream.into_split();
    let reader = tokio::spawn(async move {
        let mut resp = Vec::new();
        let _ = rx.read_to_end(&mut resp).await;
        resp
    });
    let headers = format!(
        "POST /api/login HTTP/1.1\r\nHost: {}\r\nX-OBL: 1\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        addr
    );
    tx.write_all(headers.as_bytes()).await.unwrap();
    let chunk_data = vec![b'x'; 64 * 1024];
    let chunk_hdr = format!("{:x}\r\n", chunk_data.len());
    for _ in 0..10 {
        if tx.write_all(chunk_hdr.as_bytes()).await.is_err() {
            break;
        }
        if tx.write_all(&chunk_data).await.is_err() {
            break;
        }
        if tx.write_all(b"\r\n").await.is_err() {
            break;
        }
        let _ = tx.flush().await;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let _ = tx.write_all(b"0\r\n\r\n").await;
    drop(tx);

    let resp = reader.await.unwrap();
    let resp_text = String::from_utf8_lossy(&resp);
    assert!(
        resp_text.starts_with("HTTP/1.1 413"),
        "expected HTTP 413 on oversized chunked request, got: {}",
        resp_text.lines().next().unwrap_or("")
    );
    server.abort();
}

#[test]
fn test_cli_version_and_password_command() {
    let bin = env!("CARGO_BIN_EXE_openbook-server");
    let out = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("OpenBook Project"));

    let tmp = TempDir::new().unwrap();
    let out = std::process::Command::new(bin)
        .arg("password")
        .env("OBL_DATA", tmp.path())
        .env("OBL_ADMIN_PASSWORD", "cli-password-test-2026")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "password cmd failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(tmp.path().join("account.json").is_file());
}

#[tokio::test]
async fn test_vector_shard_persistence_invalidation_and_model_isolation() {
    let env = TestEnv::new();
    let book_dir = env.add_local_book(
        "黑格尔讲义",
        json!({"title": "黑格尔讲义", "author": "甲", "tags": ["哲学"]}),
        &[(
            "C001",
            json!([
                {"id": "C001-B0001", "kind": "heading", "level": 1, "text": "Hegel"},
                {"id": "C001-B0002", "kind": "paragraph", "text": "Dialectic and spirit."}
            ]),
        )],
        &[("V1", "C001", json!({"C001-B0001": "黑格尔", "C001-B0002": "辩证运动与精神展开。"}))],
    );

    let mock1 = MockConceptEmbedder::new("v1");
    let st1 = env.state_with_embedder(false, Some(mock1.clone()));
    let books = st1.all_indexable_books();
    let book_id = books[0].1.id.clone();
    st1.vector_engine.trigger_sync_all(books.clone());
    st1.vector_engine.wait_idle();

    assert_eq!(mock1.calls(), 1, "initial build should embed once");
    let shard_v1 = env
        .data_dir
        .join("vectors")
        .join("mock_v1")
        .join(format!("{}.bin", book_id));
    assert!(shard_v1.is_file(), "binary shard file should be persisted");

    // Restart with fresh engine using same model -> must load from .bin shard with ZERO embed calls!
    let mock1_reload = MockConceptEmbedder::new("v1");
    let st2 = env.state_with_embedder(false, Some(mock1_reload.clone()));
    st2.vector_engine.trigger_sync_all(st2.all_indexable_books());
    st2.vector_engine.wait_idle();
    assert_eq!(
        mock1_reload.calls(),
        0,
        "restarted engine should load unchanged shard from disk without re-embedding"
    );
    let status2 = st2.vector_engine.status();
    assert!(status2.ready);
    assert_eq!(status2.indexed_books, 1);
    assert!(status2.indexed_chunks >= 2);

    // Mutate chapter file size/content -> signature changes -> triggers incremental re-embed!
    atomic_write_json(
        &book_dir.join("数据").join("V1").join("C001.json"),
        &json!({
            "C001-B0001": "黑格尔修订版",
            "C001-B0002": "辩证运动与精神展开，以及新增的一段更长的补充说明文本。"
        }),
    )
    .unwrap();
    st2.vector_engine.trigger_sync_all(st2.all_indexable_books());
    st2.vector_engine.wait_idle();
    assert_eq!(
        mock1_reload.calls(),
        1,
        "modified chapter should invalidate content_sig and re-embed"
    );

    // Different model slug writes into isolated directory without touching mock_v1!
    let mock2 = MockConceptEmbedder::new("v2");
    let st3 = env.state_with_embedder(false, Some(mock2.clone()));
    st3.vector_engine.trigger_sync_all(st3.all_indexable_books());
    st3.vector_engine.wait_idle();
    assert_eq!(mock2.calls(), 1);
    assert!(
        env.data_dir
            .join("vectors")
            .join("mock_v2")
            .join(format!("{}.bin", book_id))
            .is_file()
    );
    assert!(shard_v1.is_file());
}

#[cfg(feature = "semantic-cloud")]
#[tokio::test]
async fn test_openai_compat_embedder_http_mock() {
    use axum::Json;
    use axum::routing::post;

    let seen_batches = Arc::new(Mutex::new(Vec::<usize>::new()));
    let batches_ref = seen_batches.clone();

    let mock_app = axum::Router::new().route(
        "/v1/embeddings",
        post(
            move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
                let batches_ref = batches_ref.clone();
                async move {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth != "Bearer test-secret-key" {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "invalid token"})),
                        );
                    }
                    let inputs = body["input"].as_array().unwrap();
                    batches_ref.lock().unwrap().push(inputs.len());
                    // Deliberately return items in reverse order to test index sorting + L2 norm.
                    let mut data = Vec::new();
                    for (idx, _) in inputs.iter().enumerate().rev() {
                        data.push(json!({
                            "index": idx,
                            "embedding": [3.0, 4.0, 0.0]
                        }));
                    }
                    (StatusCode::OK, Json(json!({ "data": data })))
                }
            },
        ),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, mock_app).await.unwrap();
    });

    let base_url = format!("http://{}/v1", addr);
    // Run blocking reqwest inside spawn_blocking so it never blocks Tokio worker threads.
    let (vecs, info_after, bad_err) = tokio::task::spawn_blocking(move || {
        let emb = OpenAiCompatEmbedder::new(
            base_url.clone(),
            "test-secret-key".to_string(),
            "custom-embed-model".to_string(),
            2,
        )
        .unwrap();
        let passages: Vec<String> = (0..5).map(|i| format!("passage {}", i)).collect();
        let vecs = emb.embed_passages(&passages).unwrap();
        let qv = emb.embed_query("hello").unwrap();
        assert_eq!(qv.len(), 3);
        let info_after = emb.info();

        let bad_emb = OpenAiCompatEmbedder::new(
            base_url,
            "wrong-key".to_string(),
            "custom-embed-model".to_string(),
            2,
        )
        .unwrap();
        let bad_err = bad_emb.embed_query("hello").unwrap_err();
        (vecs, info_after, bad_err)
    })
    .await
    .unwrap();

    assert_eq!(vecs.len(), 5);
    // [3, 4, 0] L2-normalized -> [0.6, 0.8, 0.0]
    assert!((vecs[0][0] - 0.6).abs() < 1e-5);
    assert!((vecs[0][1] - 0.8).abs() < 1e-5);
    assert_eq!(info_after.dimensions, 3);
    assert_eq!(info_after.provider, "openai-compat");
    assert_eq!(*seen_batches.lock().unwrap(), vec![2, 2, 1, 1]);
    assert!(bad_err.contains("401"));

    server.abort();
}

#[cfg(feature = "semantic-local")]
#[test]
#[ignore = "requires explicit provision of ONNX model files; no default model download"]
fn test_real_local_onnx_multilingual_semantic_retrieval() {
    let cache_dir = default_model_cache_dir(&std::env::temp_dir().join("openbook-server-test-data"));
    let emb = LocalOnnxEmbedder::load_or_download(&cache_dir)
        .expect("real LocalOnnxEmbedder should load/download intfloat/multilingual-e5-small qint8");

    let info = emb.info();
    assert_eq!(info.provider, "local-onnx");
    assert_eq!(info.dimensions, 384);

    let passages = vec![
        "阿尔都塞指出，意识形态通过国家机器的实践不断询唤个体，使其在无意识的认同中将自身体验为自由行动的主体。".to_string(),
        "林纳斯·托瓦兹在赫尔辛基大学读书期间，出于对个人电脑操作系统的浓厚兴趣，从零编写了一个自由共享的系统内核，并在网络社区协作下演变为 Linux。".to_string(),
        "Central banks adjust benchmark interest rates and open-market operations to manage market liquidity and keep inflation expectations anchored.".to_string(),
        "凛冬将至，北境的临冬城笼罩在皑皑白雪之中，守夜人在长城上警惕地注视着塞外森林的动静。".to_string(),
    ];
    let p_vecs = emb.embed_passages(&passages).unwrap();
    assert_eq!(p_vecs.len(), 4);
    assert_eq!(p_vecs[0].len(), 384);

    // Check L2 normalization
    let norm0: f32 = p_vecs[0].iter().map(|x| x * x).sum::<f32>().sqrt();
    assert!((norm0 - 1.0).abs() < 1e-4, "expected unit norm, got {}", norm0);

    // 1. Chinese conceptual query with NO literal title overlap -> must pick passage 0 (Althusser/ideology)
    let q1 = emb.embed_query("为什么社会观念和制度会把个人塑造成服从体系的人").unwrap();
    let s1: Vec<f32> = p_vecs.iter().map(|v| dot_product(&q1, v)).collect();
    println!("Q1 (ZH concept -> Althusser) scores: {:?}", s1);
    assert!(s1[0] > s1[1] && s1[0] > s1[2] && s1[0] > s1[3], "Q1 scores: {:?}", s1);

    // 2. Cross-lingual EN -> ZH query -> must pick passage 1 (Linux origin)
    let q2 = emb
        .embed_query("how did an open source operating system kernel start as a student hobby")
        .unwrap();
    let s2: Vec<f32> = p_vecs.iter().map(|v| dot_product(&q2, v)).collect();
    println!("Q2 (EN -> ZH Linux) scores: {:?}", s2);
    assert!(s2[1] > s2[0] && s2[1] > s2[2] && s2[1] > s2[3], "Q2 scores: {:?}", s2);

    // 3. Cross-lingual ZH -> EN query -> must pick passage 2 (Central bank)
    let q3 = emb.embed_query("中央银行如何通过调整利率来控制通货膨胀和市场资金").unwrap();
    let s3: Vec<f32> = p_vecs.iter().map(|v| dot_product(&q3, v)).collect();
    println!("Q3 (ZH -> EN Central Bank) scores: {:?}", s3);
    assert!(s3[2] > s3[0] && s3[2] > s3[1] && s3[2] > s3[3], "Q3 scores: {:?}", s3);
}

#[tokio::test]
async fn test_query_only_vector_mode_and_status_readonly_flag() {
    let env = TestEnv::new();
    let src_dir = env._tmp.path().join("ro-pub-src");
    fs::create_dir_all(src_dir.join("数据").join("原文")).unwrap();
    fs::create_dir_all(src_dir.join("数据").join("V1")).unwrap();
    atomic_write_json(
        &src_dir.join("数据").join("原文").join("C001.json"),
        &json!([
            {"id": "C001-B0001", "kind": "heading", "level": 1, "text": "Philosophy"},
            {"id": "C001-B0002", "kind": "paragraph", "text": "Dialectical movement of spirit."}
        ]),
    )
    .unwrap();
    atomic_write_json(
        &src_dir.join("数据").join("V1").join("C001.json"),
        &json!({
            "C001-B0001": "哲学导论",
            "C001-B0002": "辩证运动与精神现象学的展开。"
        }),
    )
    .unwrap();
    import_site_book(
        &src_dir,
        &env.books_dir,
        &env.data_dir,
        "ro-site-book",
        "只读分片哲学书",
        "作者甲",
        "V1",
        "C001",
        0,
        true,
    )
    .unwrap();
    fs::remove_dir_all(&src_dir).unwrap();

    // Step 1: Build shard normally using MockConceptEmbedder("ro-v1")
    let mock_build = MockConceptEmbedder::new("ro-v1");
    let st_build = env.state_with_embedder(true, Some(mock_build.clone()));
    let books = st_build.all_indexable_books();
    st_build.vector_engine.trigger_sync_all(books.clone());
    st_build.vector_engine.wait_idle();
    assert_eq!(mock_build.calls(), 1);

    let router_rw = build_router(st_build);
    let (code, _, st_json) =
        send_json(&router_rw, Method::GET, "/api/search/status", loopback(), None, None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(st_json["readonly"], false);

    // Step 2: Simulate transfer mtime drift on the imported chapter file
    std::thread::sleep(std::time::Duration::from_millis(20));
    let ch_file = env.books_dir.join("ro-site-book").join("数据").join("V1").join("C001.json");
    let mut raw = fs::read(&ch_file).unwrap();
    raw.push(b'\n');
    fs::write(&ch_file, &raw).unwrap();

    // Step 3: Start read-only AppState and verify /api/search/status + semantic query with 0 passage embeds
    let mock_ro = MockConceptEmbedder::new("ro-v1");
    let st_ro = AppState::from_config(AppConfig {
        app_root: env._tmp.path().to_path_buf(),
        web_dir: env.web_dir.clone(),
        data_dir: env.data_dir.clone(),
        books_dir: env.books_dir.clone(),
        workspace: None,
        direct: false,
        embedder: Some(mock_ro.clone()),
        vector_readonly: true,
    });
    let router_ro = build_router(st_ro.clone());

    let (code, _, sem) = send_json(
        &router_ro,
        Method::GET,
        "/api/search?mode=semantic&q=concept_alpha_philosophy",
        loopback(),
        None,
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(sem["mode"], "semantic");
    assert_eq!(sem["matched_book_ids"], json!(["ro-site-book"]));
    assert_eq!(mock_ro.calls(), 0, "readonly mode must never embed passages");

    let (code, _, ro_status) =
        send_json(&router_ro, Method::GET, "/api/search/status", loopback(), None, None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(ro_status["enabled"], true);
    assert_eq!(ro_status["ready"], true);
    assert_eq!(ro_status["indexing"], false);
    assert_eq!(ro_status["readonly"], true);
}
