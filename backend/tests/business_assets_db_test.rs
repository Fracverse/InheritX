//! Database-backed coverage for the business asset detail endpoints.
//!
//! Set `WATCHDOG_TEST_DATABASE_URL` to a throwaway PostgreSQL database to run
//! these; without it they skip, matching the other DB suites in this crate.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use ed25519_dalek::{Signer, SigningKey};
use inheritx_backend::{create_router, AppState, DbManager, PlanCache};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
};
use tower::ServiceExt;
use uuid::Uuid;

async fn pool() -> Option<sqlx::PgPool> {
    let url = std::env::var("WATCHDOG_TEST_DATABASE_URL").ok()?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .expect("WATCHDOG_TEST_DATABASE_URL is set but unreachable");
    DbManager::run_migrations(&pool)
        .await
        .expect("migrations must apply to the test database");
    Some(pool)
}

/// A wallet that signs requests the way the asset page does: SEP-53 over the
/// canonical payload of an empty body.
struct Wallet(SigningKey);

impl Wallet {
    fn new() -> Self {
        Self(SigningKey::generate(&mut rand::thread_rng()))
    }

    fn address(&self) -> String {
        stellar_strkey::ed25519::PublicKey(self.0.verifying_key().to_bytes()).to_string()
    }
}

/// Signatures are single-use, so every request needs its own timestamp.
fn next_timestamp() -> i64 {
    static OFFSET: AtomicI64 = AtomicI64::new(0);
    chrono::Utc::now().timestamp() - 200 + OFFSET.fetch_add(1, Ordering::Relaxed)
}

fn app(pool: sqlx::PgPool) -> axum::Router {
    let state = Arc::new(AppState {
        anchor: Arc::new(inheritx_backend::stellar_anchor::AnchorRegistry::new(
            "http://localhost:8081".to_string(),
        )),
        db_pool: pool,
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
        read_pool: None,
        lending: None,
    });
    create_router(state)
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    wallet: Option<&Wallet>,
) -> axum::response::Response {
    send_body(app, method, uri, wallet, None).await
}

async fn send_body(
    app: &axum::Router,
    method: &str,
    uri: &str,
    wallet: Option<&Wallet>,
    body: Option<Value>,
) -> axum::response::Response {
    let body = body.map(|value| value.to_string()).unwrap_or_default();
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("User-Agent", "InheritX-Test/1.0")
        .header("Content-Type", "application/json");
    if let Some(Wallet(key)) = wallet {
        let timestamp = next_timestamp();
        let hash =
            Sha256::digest(format!("Stellar Signed Message:\n{timestamp}.{body}").as_bytes());
        builder = builder
            .header("X-Public-Key", hex::encode(key.verifying_key().to_bytes()))
            .header("X-Timestamp", timestamp.to_string())
            .header("X-Signature", hex::encode(key.sign(&hash).to_bytes()));
    }
    app.clone()
        .oneshot(builder.body(Body::from(body)).unwrap())
        .await
        .unwrap()
}

async fn body_json(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
}

async fn insert_plan(pool: &sqlx::PgPool, owner: &str, status: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO plans (owner_address, token_address, amount, grace_period, last_ping, status) \
         VALUES ($1, 'USDC', 1000, 3600, $2, $3) RETURNING id",
    )
    .bind(owner)
    .bind(chrono::Utc::now().timestamp())
    .bind(status)
    .fetch_one(pool)
    .await
    .expect("plan insert")
}

/// Creates a business and one wallet per `(role, status)` pair.
async fn insert_business(pool: &sqlx::PgPool, members: &[(&str, &str)]) -> (Uuid, Vec<Wallet>) {
    let business = sqlx::query_scalar(
        "INSERT INTO businesses (name) VALUES ('Harbour Holdings') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .expect("business insert");
    let mut wallets = Vec::new();
    for (role, status) in members {
        let wallet = Wallet::new();
        sqlx::query(
            "INSERT INTO business_collaborators (business_id, name, wallet_address, role, status) \
             VALUES ($1, 'Member', $2, $3, $4)",
        )
        .bind(business)
        .bind(wallet.address())
        .bind(role)
        .bind(status)
        .execute(pool)
        .await
        .expect("collaborator insert");
        wallets.push(wallet);
    }
    (business, wallets)
}

async fn insert_asset(pool: &sqlx::PgPool, business: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO business_assets (business_id, registered_by, name, category, \
                                      estimated_value, currency, ledger_type, \
                                      transfer_restrictions) \
         VALUES ($1, 'GREGISTRANT', 'Harbour Warehouse', 'Real estate', 90071992547409931.25, \
                 'USD', 'off_chain', ARRAY['Board approval required']) RETURNING id",
    )
    .bind(business)
    .fetch_one(pool)
    .await
    .expect("asset insert")
}

async fn insert_document(pool: &sqlx::PgPool, asset: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO business_asset_documents (asset_id, document_type, filename, content_type, content) \
         VALUES ($1, 'deed', 'deed \"final\".pdf', 'application/pdf', 'deed bytes') RETURNING id",
    )
    .bind(asset)
    .fetch_one(pool)
    .await
    .expect("document insert")
}

async fn link(pool: &sqlx::PgPool, asset: Uuid, plan: Uuid) {
    sqlx::query("INSERT INTO business_asset_plans (asset_id, plan_id) VALUES ($1, $2)")
        .bind(asset)
        .bind(plan)
        .execute(pool)
        .await
        .expect("link insert");
}

macro_rules! require_pool {
    () => {
        match pool().await {
            Some(pool) => pool,
            None => {
                eprintln!("skipping: WATCHDOG_TEST_DATABASE_URL is not set");
                return;
            }
        }
    };
}

#[tokio::test]
async fn details_and_documents_are_limited_to_active_collaborators() {
    let pool = require_pool!();
    let (business, members) = insert_business(
        &pool,
        &[
            ("owner", "active"),
            ("editor", "active"),
            ("viewer", "active"),
            ("editor", "pending"),
            ("admin", "revoked"),
        ],
    )
    .await;
    let (_, other_owner) = insert_business(&pool, &[("owner", "active")]).await;
    let asset = insert_asset(&pool, business).await;
    let document = insert_document(&pool, asset).await;
    let other_asset = insert_asset(&pool, business).await;
    let app = app(pool.clone());
    let details = format!("/api/business-assets/{asset}");
    let download = format!("{details}/documents/{document}/download");

    for (method, uri) in [("GET", &details), ("GET", &download), ("DELETE", &details)] {
        let response = send(&app, method, uri, None).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        // Pending, revoked, and another business's owner.
        for outsider in [&members[3], &members[4], &other_owner[0]] {
            let response = send(&app, method, uri, Some(outsider)).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }

    for (member, can_remove) in [(0, true), (1, true), (2, false)] {
        let response = send(&app, "GET", &details, Some(&members[member])).await;
        assert_eq!(response.status(), StatusCode::OK);
        let data = body_json(response).await["data"].clone();
        assert_eq!(data["name"], "Harbour Warehouse");
        assert_eq!(data["business_name"], "Harbour Holdings");
        assert_eq!(data["ledger_type"], "off_chain");
        assert_eq!(data["contract_address"], Value::Null);
        assert_eq!(data["verification_status"], "unverified");
        // Beyond f64's exact range: must survive untouched.
        assert_eq!(data["estimated_value"], "90071992547409931.25");
        assert_eq!(data["transfer_restrictions"][0], "Board approval required");
        assert_eq!(data["documents"][0]["size_bytes"], 10);
        assert_eq!(data["can_remove"], can_remove);
    }

    let viewer = Some(&members[2]);
    let response = send(&app, "GET", &download, viewer).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename=\"deed _final_.pdf\""
    );
    let response = send(&app, "DELETE", &details, viewer).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // A document cannot be read through a different asset.
    let uri = format!("/api/business-assets/{other_asset}/documents/{document}/download");
    let response = send(&app, "GET", &uri, viewer).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn removal_is_blocked_until_every_plan_is_finished() {
    let pool = require_pool!();
    let (business, members) = insert_business(&pool, &[("owner", "active")]).await;
    let owner = Some(&members[0]);
    let address = members[0].address();
    let asset = insert_asset(&pool, business).await;
    let finished = insert_plan(&pool, &address, "PAID_OUT").await;
    let running = insert_plan(&pool, &address, "ACTIVE").await;
    link(&pool, asset, finished).await;
    link(&pool, asset, running).await;
    let app = app(pool.clone());
    let uri = format!("/api/business-assets/{asset}");

    // Triggered/claimable plans are mid-execution, so they block as well.
    for status in ["ACTIVE", "TRIGGERING", "TRIGGERED", "CLAIMABLE"] {
        sqlx::query("UPDATE plans SET status = $1 WHERE id = $2")
            .bind(status)
            .bind(running)
            .execute(&pool)
            .await
            .unwrap();
        let response = send(&app, "DELETE", &uri, owner).await;
        assert_eq!(response.status(), StatusCode::CONFLICT, "{status}");
        let response = send(&app, "GET", &uri, owner).await;
        assert_eq!(body_json(response).await["data"]["can_remove"], false);
    }

    sqlx::query("UPDATE plans SET status = 'DEACTIVATED' WHERE id = $1")
        .bind(running)
        .execute(&pool)
        .await
        .unwrap();
    let response = send(&app, "DELETE", &uri, owner).await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = send(&app, "GET", &uri, owner).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let audited: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_logs WHERE action = 'business_asset_removed' AND entity_id = $1",
    )
    .bind(asset.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audited, 1);
}

#[tokio::test]
async fn schema_keeps_on_chain_and_off_chain_assets_distinct() {
    let pool = require_pool!();
    let (business, _) = insert_business(&pool, &[]).await;
    for (ledger, network, contract) in [
        ("on_chain", None, None),
        ("off_chain", Some("stellar"), Some("CCONTRACT")),
    ] {
        let result = sqlx::query(
            "INSERT INTO business_assets (business_id, registered_by, name, category, ledger_type, network, contract_address) \
             VALUES ($1, 'G', 'x', 'y', $2, $3, $4)",
        )
        .bind(business)
        .bind(ledger)
        .bind(network)
        .bind(contract)
        .execute(&pool)
        .await;
        assert!(result.is_err(), "{ledger} row must be rejected");
    }
}

fn asset_input() -> Value {
    json!({
        "name": "Harbour shares", "category": "company_shares", "description": "Class A",
        "quantity": "250.5", "identifier": "CERT-001",
        "estimated_value": "1000.50", "currency": "USD", "ledger_type": "off_chain"
    })
}

fn plan_input(business: Uuid, assets: &[Value]) -> Value {
    json!({
        "businessId": business, "assets": assets, "condition": "owner_death", "guardianCount": 1,
        "successors": [{
            "name": "Ada", "email": "ada@example.test", "wallet": "",
            "relationship": "Partner", "allocation": 100
        }]
    })
}

#[tokio::test]
async fn registered_assets_are_listed_with_details_documents_and_eligibility() {
    let pool = require_pool!();
    let (business, members) =
        insert_business(&pool, &[("owner", "active"), ("viewer", "active")]).await;
    let (_, outsider) = insert_business(&pool, &[("owner", "active")]).await;
    let app = app(pool.clone());
    let uri = format!("/api/businesses/{business}/assets");

    for (wallet, status) in [
        (&members[1], StatusCode::FORBIDDEN),
        (&outsider[0], StatusCode::NOT_FOUND),
        (&members[0], StatusCode::CREATED),
    ] {
        let response = send_body(&app, "POST", &uri, Some(wallet), Some(asset_input())).await;
        assert_eq!(response.status(), status);
    }
    let mut missing = asset_input();
    missing["identifier"] = json!("");
    let response = send_body(&app, "POST", &uri, Some(&members[0]), Some(missing)).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let list = body_json(send(&app, "GET", &uri, Some(&members[0])).await).await;
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
    let asset = &list["data"][0];
    assert_eq!(asset["business_id"], json!(business));
    assert_eq!(asset["quantity"], "250.5000000");
    assert_eq!(asset["identifier"], "CERT-001");
    assert_eq!(asset["can_remove"], true);
    assert_eq!(asset["eligible_for_plan"], true);
    assert_eq!(asset["documents"], json!([]));

    let details = format!("/api/business-assets/{}", asset["id"].as_str().unwrap());
    let document = json!({
        "document_type": "supporting_evidence", "filename": "deed.pdf",
        "content_type": "application/pdf", "content_base64": "JVBERi0="
    });
    let upload = format!("{details}/documents");
    let response = send_body(
        &app,
        "POST",
        &upload,
        Some(&members[1]),
        Some(document.clone()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = send_body(&app, "POST", &upload, Some(&members[0]), Some(document)).await;
    assert_eq!(response.status(), StatusCode::CREATED);

    let mut edited = asset_input();
    edited["quantity"] = Value::Null;
    edited["ownership_share_bps"] = json!(2500);
    let response = send_body(&app, "PUT", &details, Some(&members[0]), Some(edited)).await;
    assert_eq!(response.status(), StatusCode::OK);

    // A viewer sees the same assets but cannot archive them.
    let list = body_json(send(&app, "GET", &uri, Some(&members[1])).await).await;
    let asset = &list["data"][0];
    assert_eq!(asset["quantity"], Value::Null);
    assert_eq!(asset["ownership_share_bps"], 2500);
    assert_eq!(asset["documents"][0]["filename"], "deed.pdf");
    assert_eq!(asset["can_remove"], false);
    assert_eq!(asset["eligible_for_plan"], true);
}

#[tokio::test]
async fn submitted_succession_plans_hold_their_assets_until_cancelled() {
    let pool = require_pool!();
    let (business, members) = insert_business(&pool, &[("owner", "active")]).await;
    let owner = Some(&members[0]);
    let asset = insert_asset(&pool, business).await;
    let app = app(pool.clone());
    let submit = format!("/api/businesses/{business}/succession-plans");
    let details = format!("/api/business-assets/{asset}");

    // The id is matched whatever its letter case.
    let upper = json!(asset.to_string().to_uppercase());
    let response = send_body(
        &app,
        "POST",
        &submit,
        owner,
        Some(plan_input(business, &[upper])),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let plan = body_json(response).await["id"].clone();

    let data = body_json(send(&app, "GET", &details, owner).await).await["data"].clone();
    assert_eq!(data["plans"][0]["id"], plan);
    assert_eq!(data["plans"][0]["kind"], "business_succession");
    assert_eq!(data["eligible_for_plan"], false);
    assert!(data["ineligibility_reason"]
        .as_str()
        .unwrap()
        .contains("another plan"));

    let response = send(&app, "DELETE", &details, owner).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let response = send_body(&app, "PUT", &details, owner, Some(asset_input())).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let again = Some(plan_input(business, &[json!(asset)]));
    let response = send_body(&app, "POST", &submit, owner, again.clone()).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = body_json(response).await;
    assert_eq!(body["ineligible_assets"][0]["id"], json!(asset));
    assert_eq!(body["ineligible_assets"][0]["name"], "Harbour Warehouse");

    sqlx::query("UPDATE business_succession_plans SET status = 'cancelled' WHERE business_id = $1")
        .bind(business)
        .execute(&pool)
        .await
        .unwrap();
    let response = send_body(&app, "POST", &submit, owner, again).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn submitting_a_plan_stores_its_successors_ready_to_invite() {
    let pool = require_pool!();
    let (business, members) = insert_business(&pool, &[("owner", "active")]).await;
    let owner = Some(&members[0]);
    let asset = insert_asset(&pool, business).await;
    let app = app(pool.clone());
    let submit = format!("/api/businesses/{business}/succession-plans");
    let wallet = stellar_strkey::ed25519::PublicKey([9; 32]).to_string();
    let mut plan = plan_input(business, &[json!(asset)]);
    plan["successors"] = json!([
        {"name": " Ada ", "email": "Ada@example.test", "wallet": wallet.as_str(), "relationship": "Partner", "allocation": 60},
        {"name": "Grace", "email": "grace@example.test", "wallet": "", "relationship": "Child", "allocation": 40}
    ]);

    // A refused submission leaves nothing behind.
    let mut invalid = plan.clone();
    invalid["successors"][1]["relationship"] = json!("x".repeat(101));
    let response = send_body(&app, "POST", &submit, owner, Some(invalid)).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let plans: i64 =
        sqlx::query_scalar("SELECT count(*) FROM business_succession_plans WHERE business_id = $1")
            .bind(business)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(plans, 0);

    let response = send_body(&app, "POST", &submit, owner, Some(plan)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let id = body_json(response).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let details = format!("/api/business-succession-plans/{id}");
    let stored = body_json(send(&app, "GET", &details, owner).await).await;
    assert_eq!(stored["status"], "submitted");
    assert_eq!(stored["configuration"]["assets"], json!([asset]));
    let uri = format!("{submit}/{id}/successors");
    let rows = body_json(send(&app, "GET", &uri, owner).await).await;
    let mut rows = rows.as_array().unwrap().clone();
    rows.sort_by_key(|row| row["email"].to_string());
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["name"], "Ada");
    assert_eq!(rows[0]["email"], "ada@example.test");
    assert_eq!(rows[0]["wallet_address"], json!(wallet));
    assert_eq!(rows[0]["allocation"], 60);
    assert_eq!(rows[0]["status"], "pending");
    assert_eq!(rows[1]["wallet_address"], Value::Null);
    assert_eq!(rows[1]["relationship"], "Child");

    // They can be removed again before activation.
    let successor = format!("{uri}/{}", rows[1]["id"].as_str().unwrap());
    let response = send(&app, "DELETE", &successor, owner).await;
    assert!(response.status().is_success());
    let rows = body_json(send(&app, "GET", &uri, owner).await).await;
    assert_eq!(rows.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn plans_reject_foreign_archived_and_rejected_assets() {
    let pool = require_pool!();
    let (business, members) = insert_business(&pool, &[("owner", "active")]).await;
    let (other, _) = insert_business(&pool, &[("owner", "active")]).await;
    let good = insert_asset(&pool, business).await;
    let foreign = insert_asset(&pool, other).await;
    let archived = insert_asset(&pool, business).await;
    let rejected = insert_asset(&pool, business).await;
    sqlx::query("UPDATE business_assets SET removed_at = NOW() WHERE id = $1")
        .bind(archived)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE business_assets SET verification_status = 'rejected' WHERE id = $1")
        .bind(rejected)
        .execute(&pool)
        .await
        .unwrap();
    let app = app(pool.clone());
    let submit = format!("/api/businesses/{business}/succession-plans");

    for bad in [foreign, archived, rejected] {
        let input = plan_input(business, &[json!(good), json!(bad)]);
        let response = send_body(&app, "POST", &submit, Some(&members[0]), Some(input)).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = body_json(response).await;
        assert_eq!(body["ineligible_assets"].as_array().unwrap().len(), 1);
        assert_eq!(body["ineligible_assets"][0]["id"], json!(bad));
    }
    let stored: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM business_succession_plans WHERE business_id = $1")
            .bind(business)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, 0);
}

#[tokio::test]
async fn simultaneous_submissions_cannot_share_an_asset() {
    let pool = require_pool!();
    let (business, members) = insert_business(&pool, &[("owner", "active")]).await;
    let asset = insert_asset(&pool, business).await;
    let app = app(pool.clone());
    let submit = format!("/api/businesses/{business}/succession-plans");
    let request = || {
        send_body(
            &app,
            "POST",
            &submit,
            Some(&members[0]),
            Some(plan_input(business, &[json!(asset)])),
        )
    };
    let (a, b, c) = tokio::join!(request(), request(), request());
    let accepted = [a, b, c]
        .iter()
        .filter(|response| response.status() == StatusCode::OK)
        .count();
    assert_eq!(accepted, 1);
}

#[tokio::test]
async fn drafts_can_be_saved_resumed_and_deleted_by_the_owner_only() {
    let pool = require_pool!();
    let (business, members) =
        insert_business(&pool, &[("owner", "active"), ("editor", "active")]).await;
    let owner = Some(&members[0]);
    let app = app(pool.clone());
    let uri = format!("/api/businesses/{business}/succession-draft");

    let response = send(&app, "GET", &uri, owner).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    for name in ["Ada", "Grace"] {
        let draft = json!({"businessId": business, "successors": [{"name": name}]});
        let response = send_body(&app, "PUT", &uri, owner, Some(draft.clone())).await;
        assert_eq!(response.status(), StatusCode::OK);
        let saved = body_json(send(&app, "GET", &uri, owner).await).await;
        assert_eq!(saved, draft);
    }
    let response = send(&app, "GET", &uri, Some(&members[1])).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = send(&app, "DELETE", &uri, owner).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let response = send(&app, "GET", &uri, owner).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}
