//! Database-backed coverage for the succession-plan document centre.
//!
//! Set `WATCHDOG_TEST_DATABASE_URL` to a throwaway PostgreSQL database to run
//! these; without it they skip, matching the other DB suites in this crate.

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use inheritx_backend::{create_router, AppState, DbManager, PlanCache};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const PDF: &[u8] = b"%PDF-1.7\n\xff\xfe binary";

/// `PLAN_DOCUMENT_STORAGE_DIR` is process-wide, so tests take turns.
fn env_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct Wallet(SigningKey);

impl Wallet {
    fn new() -> Self {
        Self(SigningKey::generate(&mut rand::thread_rng()))
    }

    fn address(&self) -> String {
        stellar_strkey::ed25519::PublicKey(self.0.verifying_key().to_bytes())
            .to_string()
            .as_str()
            .to_owned()
    }

    fn request(&self, method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
        // Distinct timestamps keep ed25519's deterministic signatures unique.
        static OFFSET: AtomicI64 = AtomicI64::new(0);
        let timestamp =
            chrono::Utc::now().timestamp() - 200 + OFFSET.fetch_add(1, Ordering::Relaxed);
        let body = body.map(|value| value.to_string()).unwrap_or_default();
        let signature = self.0.sign(format!("{timestamp}.{body}").as_bytes());
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                "X-Public-Key",
                hex::encode(self.0.verifying_key().to_bytes()),
            )
            .header("X-Signature", hex::encode(signature.to_bytes()))
            .header("X-Timestamp", timestamp.to_string())
            .body(Body::from(body))
            .unwrap()
    }
}

struct Fixture {
    app: Router,
    db: sqlx::PgPool,
    owner: Wallet,
    plan: Uuid,
    storage: std::path::PathBuf,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

impl Fixture {
    async fn new() -> Option<Self> {
        let Ok(url) = std::env::var("WATCHDOG_TEST_DATABASE_URL") else {
            eprintln!("skipping: WATCHDOG_TEST_DATABASE_URL is not set");
            return None;
        };
        let guard = env_lock().lock().await;
        let db = sqlx::PgPool::connect(&url)
            .await
            .expect("test database is unreachable");
        DbManager::run_migrations(&db).await.expect("migrations");
        let storage = std::env::temp_dir().join(format!("plan-documents-{}", Uuid::new_v4()));
        std::env::set_var("PLAN_DOCUMENT_STORAGE_DIR", &storage);

        let owner = Wallet::new();
        let plan = insert_plan(&db, &owner.address()).await;
        Some(Self {
            app: app(db.clone()),
            db,
            owner,
            plan,
            storage,
            _guard: guard,
        })
    }

    fn uri(&self, suffix: &str) -> String {
        format!("/api/plans/{}/documents{suffix}", self.plan)
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, Value) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn create(&self, title: &str, shared_with: &[String]) -> String {
        let (status, body) = self
            .send(self.owner.request(
                "POST",
                &self.uri(""),
                Some(document(title, "registration", shared_with)),
            ))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["data"]["id"].as_str().unwrap().to_string()
    }

    async fn finish(self) {
        sqlx::query("DELETE FROM plans WHERE id = $1")
            .bind(self.plan)
            .execute(&self.db)
            .await
            .unwrap();
        std::fs::remove_dir_all(&self.storage).ok();
    }
}

async fn insert_plan(db: &sqlx::PgPool, owner: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO plans (owner_address, token_address, amount, grace_period, last_ping) \
         VALUES ($1, 'USDC', 1000, 3600, 0) RETURNING id",
    )
    .bind(owner)
    .fetch_one(db)
    .await
    .expect("plan insert")
}

fn app(db: sqlx::PgPool) -> Router {
    create_router(Arc::new(AppState {
        anchor: Arc::new(inheritx_backend::stellar_anchor::AnchorRegistry::new(
            "http://localhost:8081".to_string(),
        )),
        db_pool: db,
        read_pool: None,
        lending: None,
        kyc_webhook_secret: None,
        kyc_max_resubmit_attempts: 3,
        apy_config: inheritx_backend::yield_calculator::ApyConfig::default(),
        plan_cache: PlanCache::disabled(),
        plan_statistics_cache_ttl_secs: 60,
        apy_cache: dashmap::DashMap::new(),
        kyc_tx: tokio::sync::broadcast::channel(16).0,
        status_tx: tokio::sync::broadcast::channel(16).0,
        announcement_tx: tokio::sync::broadcast::channel(16).0,
        stellar_submit: inheritx_backend::stellar_submit::StellarSubmitClient::new(
            "https://horizon-testnet.stellar.org".to_string(),
        ),
    }))
}

fn file(name: &str, bytes: &[u8]) -> Value {
    json!({
        "filename": name,
        "content_base64": base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

fn document(title: &str, category: &str, shared_with: &[String]) -> Value {
    let mut body = file("deed.pdf", PDF);
    body["title"] = json!(title);
    body["category"] = json!(category);
    body["shared_with"] = json!(shared_with);
    body
}

#[tokio::test]
async fn owner_uploads_versions_and_downloads_the_exact_bytes() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let id = fx.create("Title deed", &[]).await;

    // Close to the size limit, proving the route accepts more than axum's 2 MB default.
    let mut large = PDF.to_vec();
    large.resize(10 * 1024 * 1024, 7);
    let (status, body) = fx
        .send(fx.owner.request(
            "POST",
            &fx.uri(&format!("/{id}/versions")),
            Some(file("deed-v2.pdf", &large)),
        ))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = fx.send(fx.owner.request("GET", &fx.uri(""), None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["can_manage"], true);
    let listed = &body["data"]["documents"][0];
    assert_eq!(listed["category"], "registration");
    assert_eq!(listed["access"], "owner_only");
    assert_eq!(listed["versions"][0]["version"], 2);
    assert_eq!(listed["versions"][1]["version"], 1);
    assert_eq!(listed["versions"][0]["status"], "available");

    let response = fx
        .app
        .clone()
        .oneshot(
            fx.owner
                .request("GET", &fx.uri(&format!("/{id}/versions/1/download")), None),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=\"deed.pdf\""
    );
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&bytes[..], PDF);
    fx.finish().await;
}

#[tokio::test]
async fn wallets_only_reach_documents_shared_with_them() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let viewer = Wallet::new();
    let stranger = Wallet::new();
    // Being a beneficiary or guardian must not grant access by itself.
    sqlx::query(
        "INSERT INTO beneficiaries (plan_id, wallet_address, allocation_bps) VALUES ($1, $2, 10000)",
    )
    .bind(fx.plan)
    .bind(stranger.address())
    .execute(&fx.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO emergency_guardians (plan_id, wallet_address) VALUES ($1, $2)")
        .bind(fx.plan)
        .bind(stranger.address())
        .execute(&fx.db)
        .await
        .unwrap();

    let shared = fx.create("Shared", &[viewer.address()]).await;
    let private = fx.create("Private", &[]).await;
    let download = |id: &str| fx.uri(&format!("/{id}/versions/1/download"));

    let (status, body) = fx.send(viewer.request("GET", &fx.uri(""), None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["can_manage"], false);
    let documents = body["data"]["documents"].as_array().unwrap();
    assert_eq!(documents.len(), 1);
    assert_eq!(documents[0]["id"], shared);
    assert_eq!(documents[0]["shared_with"], json!([]));

    let (status, _) = fx
        .send(viewer.request("GET", &download(&shared), None))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = fx
        .send(viewer.request("GET", &download(&private), None))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    for uri in [fx.uri(""), download(&shared), download(&private)] {
        let (status, _) = fx.send(stranger.request("GET", &uri, None)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        let anonymous = Request::builder().uri(&uri).body(Body::empty()).unwrap();
        assert_eq!(fx.send(anonymous).await.0, StatusCode::UNAUTHORIZED);
    }

    // Owning another plan does not open this one's documents through its URL.
    let other_plan = insert_plan(&fx.db, &stranger.address()).await;
    let (status, _) = fx
        .send(stranger.request(
            "GET",
            &format!("/api/plans/{other_plan}/documents/{private}/versions/1/download"),
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = fx
        .send(stranger.request(
            "PUT",
            &format!("/api/plans/{other_plan}/documents/{private}/access"),
            Some(json!({ "shared_with": [stranger.address()] })),
        ))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    sqlx::query("DELETE FROM plans WHERE id = $1")
        .bind(other_plan)
        .execute(&fx.db)
        .await
        .unwrap();
    fx.finish().await;
}

#[tokio::test]
async fn only_the_owner_uploads_and_changes_access() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let viewer = Wallet::new();
    let id = fx.create("Shared", &[viewer.address()]).await;
    let access = fx.uri(&format!("/{id}/access"));

    for (method, uri, body) in [
        ("POST", fx.uri(""), document("Mine", "registration", &[])),
        (
            "POST",
            fx.uri(&format!("/{id}/versions")),
            file("x.pdf", PDF),
        ),
        ("PUT", access.clone(), json!({ "shared_with": [] })),
    ] {
        let (status, _) = fx.send(viewer.request(method, &uri, Some(body))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
    }

    // Revoking takes effect on the next download.
    let (status, body) = fx
        .send(
            fx.owner
                .request("PUT", &access, Some(json!({ "shared_with": [] }))),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["access"], "owner_only");
    let (status, _) = fx
        .send(viewer.request("GET", &fx.uri(&format!("/{id}/versions/1/download")), None))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    fx.finish().await;
}

#[tokio::test]
async fn invalid_uploads_are_rejected_without_leaving_a_document() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let mut disguised = document("Bad", "registration", &[]);
    disguised["content_base64"] = file("", b"MZ not a pdf")["content_base64"].clone();
    for (body, expected) in [
        (disguised, StatusCode::UNSUPPORTED_MEDIA_TYPE),
        (document("Bad", "nonsense", &[]), StatusCode::BAD_REQUEST),
        (document("  ", "registration", &[]), StatusCode::BAD_REQUEST),
        (
            document("Bad", "registration", &["nope".to_string()]),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, _) = fx
            .send(fx.owner.request("POST", &fx.uri(""), Some(body)))
            .await;
        assert_eq!(status, expected);
    }
    let (_, body) = fx.send(fx.owner.request("GET", &fx.uri(""), None)).await;
    assert_eq!(body["data"]["documents"], json!([]));
    fx.finish().await;
}

#[tokio::test]
async fn storage_failures_are_visible_to_the_owner_and_hidden_from_viewers() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let viewer = Wallet::new();
    // A regular file in place of the directory makes the write fail.
    std::fs::write(&fx.storage, b"").unwrap();
    let (status, _) = fx
        .send(fx.owner.request(
            "POST",
            &fx.uri(""),
            Some(document("Deed", "registration", &[viewer.address()])),
        ))
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    std::fs::remove_file(&fx.storage).unwrap();

    let (_, body) = fx.send(fx.owner.request("GET", &fx.uri(""), None)).await;
    let document = &body["data"]["documents"][0];
    assert_eq!(document["versions"][0]["status"], "failed");
    let id = document["id"].as_str().unwrap();
    let (status, _) = fx.send(viewer.request("GET", &fx.uri(""), None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = fx
        .send(viewer.request("GET", &fx.uri(&format!("/{id}/versions/1/download")), None))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    fx.finish().await;
}
