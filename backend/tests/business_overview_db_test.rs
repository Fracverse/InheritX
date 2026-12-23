//! Database-backed coverage for business profiles, their documents and the
//! Business Succession dashboard (issues #1300, #1301 and #1302).
//!
//! Set `WATCHDOG_TEST_DATABASE_URL` to a throwaway PostgreSQL database to run
//! these; without it they skip, matching the other DB suites in this crate.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use ed25519_dalek::{Signer, SigningKey};
use inheritx_backend::{create_router, AppState, DbManager, PlanCache};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

/// ed25519 is deterministic and each signature is single-use, so every request
/// needs its own timestamp.
static TIMESTAMP_OFFSET: AtomicI64 = AtomicI64::new(0);

const PDF: &[u8] = b"%PDF-1.7 certificate";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nlogo";

struct Harness {
    app: axum::Router,
    pool: sqlx::PgPool,
}

async fn harness() -> Option<Harness> {
    let Ok(url) = std::env::var("WATCHDOG_TEST_DATABASE_URL") else {
        eprintln!("skipping: WATCHDOG_TEST_DATABASE_URL is not set");
        return None;
    };
    std::env::set_var(
        "KYC_STORAGE_DIR",
        std::env::temp_dir().join("inheritx-business-overview-test"),
    );
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .expect("WATCHDOG_TEST_DATABASE_URL is set but unreachable");
    DbManager::run_migrations(&pool)
        .await
        .expect("migrations must apply to the test database");

    let app = create_router(Arc::new(AppState {
        anchor: Arc::new(inheritx_backend::stellar_anchor::AnchorRegistry::new(
            "http://localhost:8081".to_string(),
        )),
        db_pool: pool.clone(),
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
    }));
    Some(Harness { app, pool })
}

fn new_key() -> SigningKey {
    SigningKey::generate(&mut rand::thread_rng())
}

fn wallet(key: &SigningKey) -> String {
    stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes()).to_string()
}

fn complete_profile() -> Value {
    json!({
        "name": "Northwind Foods",
        "owner_name": "Olive",
        "industry": "Food production",
        "registration_number": "NF-100",
        "country": "NG",
        "address": "1 Marina Road, Lagos",
        "website": "https://example.test",
        "status": "pending",
    })
}

fn with(mut base: Value, changes: Value) -> Value {
    for (key, value) in changes.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

impl Harness {
    async fn raw(
        &self,
        key: Option<&SigningKey>,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Vec<u8>) {
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("User-Agent", "InheritX-Test/1.0")
            .header("Content-Type", "application/json");
        if let Some(key) = key {
            let timestamp =
                chrono::Utc::now().timestamp() - TIMESTAMP_OFFSET.fetch_add(1, Ordering::Relaxed);
            let signature = key.sign(format!("{timestamp}.{body}").as_bytes());
            request = request
                .header("X-Public-Key", hex::encode(key.verifying_key().to_bytes()))
                .header("X-Signature", hex::encode(signature.to_bytes()))
                .header("X-Timestamp", timestamp.to_string());
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, bytes.to_vec())
    }

    async fn send(
        &self,
        key: &SigningKey,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (status, bytes) = self.raw(Some(key), method, uri, body).await;
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn create(&self, owner: &SigningKey, profile: Value) -> String {
        let (status, state) = self
            .send(owner, "POST", "/api/businesses", Some(profile))
            .await;
        assert_eq!(status, StatusCode::OK, "{state}");
        state["businesses"].as_array().unwrap().last().unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn update(
        &self,
        key: &SigningKey,
        business: &str,
        profile: Value,
    ) -> (StatusCode, Value) {
        self.send(
            key,
            "PUT",
            &format!("/api/businesses/{business}"),
            Some(profile),
        )
        .await
    }

    async fn profile(&self, key: &SigningKey, business: &str) -> Value {
        let (status, body) = self
            .send(key, "GET", &format!("/api/businesses/{business}"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn dashboard(&self, key: &SigningKey) -> Value {
        let (status, body) = self
            .send(key, "GET", "/api/business-succession/dashboard", None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn add_member(
        &self,
        owner: &SigningKey,
        business: &str,
        member: &SigningKey,
        role: &str,
    ) {
        let (status, body) = self
            .send(
                owner,
                "POST",
                &format!("/api/businesses/{business}/collaborators"),
                Some(json!({ "name": role, "wallet_address": wallet(member), "role": role })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = self
            .send(
                member,
                "POST",
                &format!("/api/businesses/{business}/invitation/accept"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn upload(
        &self,
        key: &SigningKey,
        kind: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> (StatusCode, Value) {
        self.send(
            key,
            "POST",
            "/api/business-documents/upload",
            Some(json!({
                "kind": kind,
                "filename": "certificate",
                "content_type": content_type,
                "content_base64": STANDARD.encode(bytes),
            })),
        )
        .await
    }

    async fn uploaded(
        &self,
        key: &SigningKey,
        kind: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> String {
        let (status, body) = self.upload(key, kind, content_type, bytes).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["document_id"].as_str().unwrap().to_string()
    }

    async fn document(&self, key: Option<&SigningKey>, id: &str) -> StatusCode {
        self.raw(key, "GET", &format!("/api/kyc/documents/{id}"), None)
            .await
            .0
    }

    async fn insert_asset(&self, business: &str, owner: &SigningKey, name: &str) -> String {
        sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO business_assets (business_id, registered_by, name, category, ledger_type)
             VALUES ($1::uuid, $2, $3, 'Equipment', 'off_chain') RETURNING id",
        )
        .bind(business)
        .bind(wallet(owner))
        .bind(name)
        .fetch_one(&self.pool)
        .await
        .unwrap()
        .to_string()
    }

    async fn insert_succession_plan(
        &self,
        business: &str,
        owner: &SigningKey,
        status: &str,
        email: &str,
        assets: &[&str],
    ) {
        sqlx::query(
            "INSERT INTO business_succession_plans (owner_wallet, business_id, configuration, status)
             VALUES ($1, $2::uuid, $3, $4)",
        )
        .bind(wallet(owner))
        .bind(business)
        .bind(json!({
            "assets": assets,
            "successors": [{ "name": "S", "email": email, "allocation": 100 }],
            "condition": "owner_death",
            "guardianCount": 2,
        }))
        .bind(status)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn insert_inheritance_plan(&self, owner: &SigningKey, status: &str) -> String {
        sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO plans (owner_address, token_address, amount, grace_period, last_ping, status)
             VALUES ($1, 'USDC', 100, 30, 0, $2) RETURNING id",
        )
        .bind(wallet(owner))
        .bind(status)
        .fetch_one(&self.pool)
        .await
        .unwrap()
        .to_string()
    }
}

// ── Profile form (#1301) ──────────────────────────────────────────────────────

#[tokio::test]
async fn a_draft_needs_only_a_name_and_a_submission_needs_everything() {
    let Some(h) = harness().await else { return };
    let owner = new_key();
    let id = h.create(&owner, json!({ "name": "Northwind" })).await;
    let profile = h.profile(&owner, &id).await;
    assert_eq!(profile["status"], "draft");
    assert_eq!(profile["owner_name"], "");

    let (status, body) = h
        .update(
            &owner,
            &id,
            json!({ "name": "Northwind", "status": "pending", "website": "javascript:alert(1)" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let fields: Vec<&String> = body["errors"].as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "address",
            "country",
            "industry",
            "registration_number",
            "website"
        ]
    );

    let (status, body) = h.update(&owner, &id, complete_profile()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let submitted = h.profile(&owner, &id).await;
    assert_eq!(submitted["status"], "pending");
    assert_eq!(submitted["owner_name"], "Olive");
    assert_eq!(submitted["created_at"], profile["created_at"]);
    assert_ne!(submitted["updated_at"], profile["updated_at"]);
}

#[tokio::test]
async fn a_verified_profile_cannot_return_to_draft() {
    let Some(h) = harness().await else { return };
    let owner = new_key();
    let id = h.create(&owner, complete_profile()).await;
    sqlx::query("UPDATE businesses SET status = 'verified' WHERE id = $1::uuid")
        .bind(&id)
        .execute(&h.pool)
        .await
        .unwrap();
    let draft = with(complete_profile(), json!({ "status": "draft" }));
    assert_eq!(h.update(&owner, &id, draft).await.0, StatusCode::CONFLICT);
    // Changed details have to be verified again.
    assert_eq!(
        h.update(&owner, &id, complete_profile()).await.0,
        StatusCode::OK
    );
    assert_eq!(h.profile(&owner, &id).await["status"], "pending");
}

#[tokio::test]
async fn uploads_are_checked_and_registration_documents_stay_private() {
    let Some(h) = harness().await else { return };
    let (owner, viewer, stranger) = (new_key(), new_key(), new_key());

    for (kind, content_type, bytes) in [
        ("registration", "text/html", PDF),
        ("registration", "application/pdf", PNG),
        ("logo", "application/pdf", PDF),
    ] {
        let (status, body) = h.upload(&owner, kind, content_type, bytes).await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{body}");
    }

    let document = h
        .uploaded(&owner, "registration", "application/pdf", PDF)
        .await;
    let logo = h.uploaded(&owner, "logo", "image/png", PNG).await;
    let id = h
        .create(
            &owner,
            with(
                complete_profile(),
                json!({ "registration_documents": [document], "logo_document_id": logo }),
            ),
        )
        .await;
    h.add_member(&owner, &id, &viewer, "viewer").await;

    let profile = h.profile(&viewer, &id).await;
    assert_eq!(profile["logo_document_id"], logo.as_str());
    assert_eq!(profile["documents"][0]["id"], document.as_str());
    assert_eq!(profile["documents"][0]["content_type"], "application/pdf");

    assert_eq!(h.document(Some(&owner), &document).await, StatusCode::OK);
    assert_eq!(h.document(Some(&viewer), &document).await, StatusCode::OK);
    assert_eq!(
        h.document(Some(&stranger), &document).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(h.document(None, &document).await, StatusCode::UNAUTHORIZED);
    // The logo is shown by an <img>, which cannot sign a request.
    assert_eq!(h.document(None, &logo).await, StatusCode::OK);

    // Someone else's files cannot be attached, nor a file of the wrong kind.
    for changes in [
        json!({ "registration_documents": [document] }),
        json!({ "logo_document_id": logo }),
    ] {
        let (status, _) = h
            .send(
                &stranger,
                "POST",
                "/api/businesses",
                Some(with(complete_profile(), changes)),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let swapped = with(complete_profile(), json!({ "logo_document_id": document }));
    assert_eq!(
        h.update(&owner, &id, swapped).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn an_editor_can_save_a_profile_holding_the_owners_files_and_plans() {
    let Some(h) = harness().await else { return };
    let (owner, editor, viewer) = (new_key(), new_key(), new_key());
    let document = h
        .uploaded(&owner, "registration", "application/pdf", PDF)
        .await;
    let plan = h.insert_inheritance_plan(&owner, "ACTIVE").await;
    let profile = with(
        complete_profile(),
        json!({ "registration_documents": [document], "plan_ids": [plan, plan] }),
    );
    let id = h.create(&owner, profile.clone()).await;
    h.add_member(&owner, &id, &editor, "editor").await;
    h.add_member(&owner, &id, &viewer, "viewer").await;
    let linked_at = || async {
        sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
            "SELECT linked_at FROM business_plan_links WHERE business_id = $1::uuid",
        )
        .bind(&id)
        .fetch_one(&h.pool)
        .await
        .unwrap()
    };
    let before = linked_at().await;

    let edited = with(
        profile.clone(),
        json!({ "name": "Renamed", "owner_name": "Mallory" }),
    );
    let (status, body) = h.update(&editor, &id, edited).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let saved = h.profile(&editor, &id).await;
    assert_eq!(saved["name"], "Renamed");
    assert_eq!(saved["owner_name"], "Olive");
    assert_eq!(saved["plans"][0]["id"], plan.as_str());
    assert_eq!(saved["documents"][0]["id"], document.as_str());
    assert_eq!(linked_at().await, before);

    assert_eq!(
        h.update(&viewer, &id, profile.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    // An editor cannot link a plan of the owner that is not linked yet.
    let other = h.insert_inheritance_plan(&owner, "ACTIVE").await;
    let sneaky = with(profile, json!({ "plan_ids": [plan, other] }));
    assert_eq!(
        h.update(&editor, &id, sneaky).await.0,
        StatusCode::FORBIDDEN
    );
}

// ── Profile page (#1302) ──────────────────────────────────────────────────────

#[tokio::test]
async fn only_active_members_can_read_a_profile() {
    let Some(h) = harness().await else { return };
    let (owner, invited, stranger) = (new_key(), new_key(), new_key());
    let id = h.create(&owner, complete_profile()).await;
    let uri = format!("/api/businesses/{id}");
    h.send(
        &owner,
        "POST",
        &format!("{uri}/collaborators"),
        Some(json!({ "name": "I", "wallet_address": wallet(&invited), "role": "viewer" })),
    )
    .await;

    for outsider in [&invited, &stranger] {
        assert_eq!(
            h.send(outsider, "GET", &uri, None).await.0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        h.raw(None, "GET", &uri, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(h.profile(&owner, &id).await["can_edit"], true);
}

// ── Dashboard (#1300) ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_new_wallet_has_an_empty_dashboard() {
    let Some(h) = harness().await else { return };
    let body = h.dashboard(&new_key()).await;
    assert_eq!(body["metrics"]["businesses"], 0);
    assert_eq!(body["metrics"]["plans"]["total"], 0);
    for list in ["businesses", "plans", "pending_actions", "recent_activity"] {
        assert_eq!(body[list], json!([]), "{list}");
    }
}

#[tokio::test]
async fn the_dashboard_counts_only_what_the_caller_may_access() {
    let Some(h) = harness().await else { return };
    let (owner, viewer, stranger) = (new_key(), new_key(), new_key());
    let first = h.create(&owner, complete_profile()).await;
    let second = h.create(&owner, json!({ "name": "Second" })).await;
    h.add_member(&owner, &first, &viewer, "viewer").await;
    // Someone else's data must never be counted.
    let foreign = h.create(&stranger, complete_profile()).await;
    h.insert_asset(&foreign, &stranger, "Foreign").await;
    h.insert_succession_plan(&foreign, &stranger, "active", "f@example.com", &[])
        .await;

    let van = h.insert_asset(&first, &owner, "Van").await;
    h.insert_asset(&first, &owner, "Oven").await;
    let sold = h.insert_asset(&second, &owner, "Sold").await;
    sqlx::query("UPDATE business_assets SET removed_at = NOW() WHERE id = $1::uuid")
        .bind(&sold)
        .execute(&h.pool)
        .await
        .unwrap();
    h.insert_succession_plan(&first, &owner, "submitted", "ada@example.com", &[&van])
        .await;
    h.insert_succession_plan(&first, &owner, "active", "ADA@example.com", &[&van, &sold])
        .await;
    h.insert_succession_plan(&first, &owner, "cancelled", "gone@example.com", &[])
        .await;
    let paid = h.insert_inheritance_plan(&owner, "PAID_OUT").await;
    for (id, profile) in [
        (&first, complete_profile()),
        (&second, json!({ "name": "Second" })),
    ] {
        let linked = with(profile, json!({ "plan_ids": [paid] }));
        assert_eq!(h.update(&owner, id, linked).await.0, StatusCode::OK);
    }
    let (status, _) = h
        .send(
            &owner,
            "PUT",
            &format!("/api/businesses/{second}/succession-draft"),
            Some(json!({ "businessId": second, "assets": [], "successors": [] })),
        )
        .await;
    assert!(status.is_success(), "{status}");

    let body = h.dashboard(&owner).await;
    assert_eq!(
        body["metrics"],
        json!({
            "businesses": 2,
            // The paid-out plan is linked to both businesses but is one plan.
            "plans": { "total": 5, "draft": 1, "pending": 1, "active": 1, "completed": 1, "cancelled": 1 },
            "successors": 1,
            "assets": 2,
            "selected_assets": 1,
        })
    );
    let kinds: Vec<&str> = body["pending_actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|action| action["kind"].as_str().unwrap())
        .collect();
    for kind in [
        "complete_profile",
        "finish_plan_draft",
        "plan_awaiting_review",
    ] {
        assert!(kinds.contains(&kind), "{kind} in {kinds:?}");
    }
    assert_eq!(body["recent_activity"].as_array().unwrap().len(), 10);

    let body = h.dashboard(&viewer).await;
    assert_eq!(body["metrics"]["businesses"], 1);
    assert_eq!(body["metrics"]["plans"]["draft"], 0);
    assert_eq!(body["metrics"]["plans"]["total"], 4);
    let text = body.to_string();
    assert!(!text.contains("Second"));
    // Access changes are for owners and admins.
    assert!(!text.contains("invited"), "{text}");
}

#[tokio::test]
async fn revoked_members_lose_the_dashboard_and_profile() {
    let Some(h) = harness().await else { return };
    let (owner, viewer) = (new_key(), new_key());
    let id = h.create(&owner, complete_profile()).await;
    h.add_member(&owner, &id, &viewer, "viewer").await;
    assert_eq!(h.dashboard(&viewer).await["metrics"]["businesses"], 1);

    sqlx::query("UPDATE business_collaborators SET status = 'revoked' WHERE wallet_address = $1")
        .bind(wallet(&viewer))
        .execute(&h.pool)
        .await
        .unwrap();
    assert_eq!(h.dashboard(&viewer).await["metrics"]["businesses"], 0);
    let (status, _) = h
        .send(&viewer, "GET", &format!("/api/businesses/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
