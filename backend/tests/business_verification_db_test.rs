//! Database-backed coverage for business ownership verification, the gate it
//! puts on succession plans, and server-side allocation and condition rules.
//!
//! Set `WATCHDOG_TEST_DATABASE_URL` to a throwaway PostgreSQL database to run
//! these; without it they skip, matching the other DB suites in this crate.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use inheritx_backend::business_verification::{is_ownership_verified, require_verified_ownership};
use inheritx_backend::{create_router, AppState, DbManager, PlanCache};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const JWT_SECRET: &str = "business-verification-test-secret";
const REQUIRED: [&str; 3] = [
    "registration_certificate",
    "ownership_evidence",
    "authorization_document",
];

struct Fixture {
    app: axum::Router,
    pool: sqlx::PgPool,
    owner: SigningKey,
    business: Uuid,
}

enum As<'a> {
    Wallet(&'a SigningKey),
    /// JWT with the given subject and role.
    Token(&'a str, &'a str),
}

const ADMIN: As = As::Token("5b0c9a52-6f0e-4f43-9d9c-0f7f6f2f8f11", "admin");

fn wallet(key: &SigningKey) -> String {
    stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes()).to_string()
}

fn new_key() -> SigningKey {
    SigningKey::generate(&mut rand::thread_rng())
}

impl Fixture {
    async fn new() -> Option<Self> {
        let Ok(url) = std::env::var("WATCHDOG_TEST_DATABASE_URL") else {
            eprintln!("skipping: WATCHDOG_TEST_DATABASE_URL is not set");
            return None;
        };
        std::env::set_var("JWT_SECRET", JWT_SECRET);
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
        let business = sqlx::query_scalar(
            "INSERT INTO businesses (name, registration_number, country) \
             VALUES ('Harbour Holdings', 'HH-1', 'Nigeria') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let fixture = Self {
            app,
            pool,
            owner: new_key(),
            business,
        };
        fixture.add_member(&fixture.owner, "owner").await;
        Some(fixture)
    }

    async fn add_member(&self, key: &SigningKey, role: &str) {
        sqlx::query(
            "INSERT INTO business_collaborators (business_id, name, wallet_address, role, status) \
             VALUES ($1, 'Member', $2, $3, 'active')",
        )
        .bind(self.business)
        .bind(wallet(key))
        .bind(role)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn raw(
        &self,
        caller: As<'_>,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> axum::response::Response {
        static OFFSET: AtomicI64 = AtomicI64::new(0);
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("User-Agent", "InheritX-Test/1.0")
            .header("Content-Type", "application/json");
        request = match caller {
            As::Wallet(key) => {
                let timestamp =
                    chrono::Utc::now().timestamp() - OFFSET.fetch_add(1, Ordering::Relaxed) % 250;
                let signature = key.sign(format!("{timestamp}.{body}").as_bytes());
                request
                    .header("X-Public-Key", hex::encode(key.verifying_key().to_bytes()))
                    .header("X-Signature", hex::encode(signature.to_bytes()))
                    .header("X-Timestamp", timestamp.to_string())
            }
            As::Token(sub, role) => {
                let claims = inheritx_backend::auth::Claims {
                    sub: sub.to_string(),
                    role: role.to_string(),
                    exp: (chrono::Utc::now().timestamp() + 3_600) as usize,
                };
                let token = jsonwebtoken::encode(
                    &jsonwebtoken::Header::default(),
                    &claims,
                    &jsonwebtoken::EncodingKey::from_secret(JWT_SECRET.as_bytes()),
                )
                .unwrap();
                request.header("Authorization", format!("Bearer {token}"))
            }
        };
        let request = request.body(Body::from(body)).unwrap();
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn send(
        &self,
        caller: As<'_>,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let response = self.raw(caller, method, uri, body).await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn uri(&self, suffix: &str) -> String {
        format!("/api/businesses/{}{suffix}", self.business)
    }

    fn admin_uri(&self, suffix: &str) -> String {
        format!(
            "/api/admin/business-verifications/{}{suffix}",
            self.business
        )
    }

    async fn view(&self) -> Value {
        let (status, body) = self
            .send(
                As::Wallet(&self.owner),
                "GET",
                &self.uri("/verification"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["data"].clone()
    }

    async fn upload(&self, caller: &SigningKey, kind: &str, content: &[u8]) -> (StatusCode, Value) {
        self.send(
            As::Wallet(caller),
            "POST",
            &self.uri("/verification/documents"),
            Some(json!({
                "document_type": kind,
                "filename": format!("{kind}.pdf"),
                "content_type": "application/pdf",
                "content_base64": base64::engine::general_purpose::STANDARD.encode(content),
            })),
        )
        .await
    }

    async fn submit(&self, caller: &SigningKey, message: &str) -> (StatusCode, Value) {
        self.send(
            As::Wallet(caller),
            "POST",
            &self.uri("/verification/submit"),
            Some(json!({ "message": message })),
        )
        .await
    }

    async fn review(&self, reviewer: As<'_>, body: Value) -> (StatusCode, Value) {
        self.send(reviewer, "POST", &self.admin_uri("/review"), Some(body))
            .await
    }

    async fn submit_evidence(&self) {
        for kind in REQUIRED {
            let (status, body) = self.upload(&self.owner, kind, b"%PDF-1.7 evidence").await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
        }
        let (status, body) = self.submit(&self.owner, "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn verify(&self) {
        self.submit_evidence().await;
        let (status, body) = self.review(ADMIN, json!({ "decision": "approve" })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn add_asset(&self) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO business_assets (business_id, registered_by, name, category, ledger_type) \
             VALUES ($1, 'GREGISTRANT', 'Warehouse', 'property', 'off_chain') RETURNING id",
        )
        .bind(self.business)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn submit_plan(&self, plan: Value) -> (StatusCode, Value) {
        self.send(
            As::Wallet(&self.owner),
            "POST",
            &self.uri("/succession-plans"),
            Some(plan),
        )
        .await
    }
}

fn plan(asset: Uuid) -> Value {
    json!({
        "assets": [asset],
        "successors": [
            {"id": "s1", "name": "Ari", "email": "ari@example.test", "relationship": "Partner", "allocation": 60},
            {"id": "s2", "name": "Bola", "email": "bola@example.test", "relationship": "Child", "allocation": 40}
        ],
        "assetAllocations": {asset.to_string(): {"mode": "percentage", "amounts": {"s1": 75, "s2": 25}}},
        "condition": "inactivity",
        "inactivityDays": 180,
        "gracePeriodDays": 30,
        "guardianCount": 2
    })
}

#[tokio::test]
async fn evidence_is_submitted_reviewed_answered_and_approved() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let view = f.view().await;
    assert_eq!(view["status"], "not_submitted");
    assert_eq!(view["missing_documents"], json!(REQUIRED));
    assert_eq!(view["requirements"].as_array().unwrap().len(), 4);
    assert_eq!(view["can_submit_evidence"], true);

    let (status, body) = f
        .upload(&f.owner, "registration_certificate", b"%PDF-1.7 one")
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["data"]["missing_documents"],
        json!(["ownership_evidence", "authorization_document"])
    );
    // Missing documents block submission.
    assert_eq!(
        f.submit(&f.owner, "").await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    f.submit_evidence().await;
    assert_eq!(f.view().await["status"], "submitted");
    // Evidence is frozen while it is being reviewed.
    assert_eq!(
        f.upload(&f.owner, "ownership_evidence", b"%PDF-1.7 swap")
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(f.submit(&f.owner, "again").await.0, StatusCode::CONFLICT);

    let (status, queue) = f
        .send(ADMIN, "GET", "/api/admin/business-verifications", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    assert!(queue["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["business_id"] == json!(f.business)));

    // Feedback is mandatory unless approving.
    for decision in ["reject", "request_documents"] {
        assert_eq!(
            f.review(ADMIN, json!({ "decision": decision, "feedback": " " }))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    let (status, body) = f
        .review(
            ADMIN,
            json!({
                "decision": "request_documents",
                "feedback": "The share register is out of date.",
                "requested_documents": ["ownership_evidence"]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let view = f.view().await;
    assert_eq!(view["status"], "more_information_required");
    assert_eq!(view["feedback"], "The share register is out of date.");
    assert_eq!(view["missing_documents"], json!(["ownership_evidence"]));
    // The old upload does not answer the request, and neither does a message.
    assert_eq!(
        f.submit(&f.owner, "It is fine").await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    f.upload(&f.owner, "ownership_evidence", b"%PDF-1.7 new register")
        .await;
    let (status, body) = f.submit(&f.owner, "Updated register attached").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["status"], "submitted");
    assert_eq!(body["data"]["feedback"], Value::Null);

    assert!(!is_ownership_verified(&f.pool, f.business).await.unwrap());
    let (status, body) = f.review(ADMIN, json!({ "decision": "approve" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(is_ownership_verified(&f.pool, f.business).await.unwrap());
    assert!(require_verified_ownership(&f.pool, f.business)
        .await
        .is_ok());

    let view = f.view().await;
    assert_eq!(view["status"], "approved");
    let actions: Vec<_> = view["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        ["approved", "submitted", "documents_requested", "submitted"]
    );
    let audited: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_logs \
         WHERE entity_type = 'business_verification' AND entity_id = $1",
    )
    .bind(f.business.to_string())
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(audited, 2);
}

#[tokio::test]
async fn a_rejection_needs_an_answer_before_resubmitting() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.submit_evidence().await;
    let (status, _) = f
        .review(
            ADMIN,
            json!({ "decision": "reject", "feedback": "Certificate is illegible" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(f.view().await["status"], "rejected");
    assert_eq!(
        f.submit(&f.owner, "").await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        f.submit(&f.owner, "Please look at page 2").await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn owners_cannot_review_and_outsiders_cannot_see_evidence() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let (editor, viewer, outsider) = (new_key(), new_key(), new_key());
    f.add_member(&editor, "editor").await;
    f.add_member(&viewer, "viewer").await;
    f.submit_evidence().await;
    let approve = json!({ "decision": "approve" });

    // A wallet signature, a non-admin token, and an admin token that belongs to
    // the owner's own wallet are all refused.
    let owner_address = wallet(&f.owner);
    assert_eq!(
        f.review(As::Wallet(&f.owner), approve.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.review(As::Token("someone", "user"), approve.clone())
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let own_key = hex::encode(f.owner.verifying_key().to_bytes());
    for subject in [owner_address.as_str(), own_key.as_str()] {
        assert_eq!(
            f.review(As::Token(subject, "admin"), approve.clone())
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(f.view().await["status"], "submitted");

    let (status, body) = f
        .send(As::Wallet(&viewer), "GET", &f.uri("/verification"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["can_submit_evidence"], false);
    let document = body["data"]["documents"][0]["id"].as_str().unwrap();
    assert_eq!(
        f.send(As::Wallet(&outsider), "GET", &f.uri("/verification"), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let download = format!("/verification/documents/{document}/download");
    assert_eq!(
        f.raw(As::Wallet(&outsider), "GET", &f.uri(&download), None)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.raw(
            As::Wallet(&outsider),
            "GET",
            &f.admin_uri(&format!("/documents/{document}/download")),
            None
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    for (caller, uri) in [
        (As::Wallet(&f.owner), f.uri(&download)),
        (
            ADMIN,
            f.admin_uri(&format!("/documents/{document}/download")),
        ),
    ] {
        let response = f.raw(caller, "GET", &uri, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"%PDF-1.7 evidence");
    }

    f.review(
        ADMIN,
        json!({ "decision": "request_documents", "feedback": "More please" }),
    )
    .await;
    // Only the owner may supply evidence or submit it.
    for member in [&editor, &viewer] {
        assert_eq!(
            f.upload(member, "ownership_evidence", b"%PDF-1.7 x")
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(f.submit(member, "hi").await.0, StatusCode::FORBIDDEN);
    }
    assert_eq!(
        f.upload(&outsider, "ownership_evidence", b"%PDF-1.7 x")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn invalid_uploads_are_refused() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    for (kind, content, expected) in [
        ("selfie", &b"%PDF-1.7"[..], StatusCode::BAD_REQUEST),
        (
            "ownership_evidence",
            &b"MZ not a pdf"[..],
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            "ownership_evidence",
            &b""[..],
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        assert_eq!(f.upload(&f.owner, kind, content).await.0, expected);
    }
    assert_eq!(f.view().await["documents"], json!([]));
}

#[tokio::test]
async fn plans_are_blocked_until_ownership_is_approved_but_drafts_are_not() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let asset = f.add_asset().await;
    let blocked = |result: (StatusCode, Value)| {
        assert_eq!(result.0, StatusCode::FORBIDDEN, "{}", result.1);
        assert!(result.1["error"]
            .as_str()
            .unwrap()
            .contains("must be verified"));
    };
    blocked(f.submit_plan(plan(asset)).await);
    let (status, _) = f
        .send(
            As::Wallet(&f.owner),
            "PUT",
            &f.uri("/succession-draft"),
            Some(plan(asset)),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    f.submit_evidence().await;
    blocked(f.submit_plan(plan(asset)).await);

    let (status, body) = f.review(ADMIN, json!({ "decision": "approve" })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = f.submit_plan(plan(asset)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "submitted");

    // Renaming the business invalidates the approval for later plans.
    sqlx::query("UPDATE businesses SET name = 'Someone Else Ltd' WHERE id = $1")
        .bind(f.business)
        .execute(&f.pool)
        .await
        .unwrap();
    blocked(f.submit_plan(plan(asset)).await);
    let view = f.view().await;
    assert_eq!(view["status"], "more_information_required");
    assert_eq!(view["can_submit_evidence"], true);
    assert_eq!(f.submit(&f.owner, "").await.0, StatusCode::OK);
}

#[tokio::test]
async fn submitted_allocations_and_conditions_are_validated_by_the_server() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.verify().await;
    let asset = f.add_asset().await;
    let change = |key: &str, value: Value| {
        let mut plan = plan(asset);
        plan[key] = value;
        plan
    };
    let amounts = |mode: &str, amounts: Value| {
        change(
            "assetAllocations",
            json!({asset.to_string(): {"mode": mode, "amounts": amounts}}),
        )
    };
    for (bad, expected) in [
        (
            amounts("percentage", json!({"s1": 75, "s2": 20})),
            "Warehouse: percentages must total 100%",
        ),
        (amounts("quantity", json!({"s1": 1})), "not held in units"),
        (
            amounts("percentage", json!({"nobody": 100})),
            "not a successor",
        ),
        (change("assets", json!([])), "at least one asset"),
        (change("assets", json!([asset, asset])), "repeated"),
        (
            change("assets", json!([Uuid::new_v4()])),
            "no longer belongs",
        ),
        (change("condition", json!("owner_death")), "supported"),
        (change("gracePeriodDays", json!(1)), "grace period"),
        (
            change("scheduledDate", json!("2099-01-01")),
            "scheduled condition",
        ),
    ] {
        let (status, body) = f.submit_plan(bad).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{expected}");
        assert!(
            body["error"].as_str().unwrap().contains(expected),
            "{expected}: {body}"
        );
    }
    let stored: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM business_succession_plans WHERE business_id = $1")
            .bind(f.business)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(stored, 0);
}

#[tokio::test]
async fn allocations_can_be_edited_only_while_submitted() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    f.verify().await;
    let asset = f.add_asset().await;
    let (status, created) = f.submit_plan(plan(asset)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    let uri = f.uri(&format!("/succession-plans/{id}/allocations"));
    let update = |s1: i64, s2: i64| {
        json!({
            "defaultAllocations": {"s1": 50, "s2": 50},
            "assetAllocations": {asset.to_string(): {"mode": "percentage", "amounts": {"s1": s1, "s2": s2}}}
        })
    };

    let (status, body) = f.send(As::Wallet(&f.owner), "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["can_edit"], true);
    assert_eq!(body["data"]["assets"][0]["name"], "Warehouse");

    let editor = new_key();
    f.add_member(&editor, "editor").await;
    assert_eq!(
        f.send(As::Wallet(&editor), "PUT", &uri, Some(update(10, 90)))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.send(As::Wallet(&f.owner), "PUT", &uri, Some(update(10, 80)))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (status, body) = f
        .send(As::Wallet(&f.owner), "PUT", &uri, Some(update(10, 90)))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored: Value =
        sqlx::query_scalar("SELECT configuration FROM business_succession_plans WHERE id = $1")
            .bind(Uuid::parse_str(id).unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        stored["assetAllocations"][asset.to_string()]["amounts"],
        json!({"s1": 10, "s2": 90})
    );
    assert_eq!(stored["successors"][1]["allocation"], 50);
    assert_eq!(stored["condition"], "inactivity");

    sqlx::query("UPDATE business_succession_plans SET status = 'cancelled' WHERE id = $1")
        .bind(Uuid::parse_str(id).unwrap())
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.send(As::Wallet(&f.owner), "PUT", &uri, Some(update(20, 80)))
            .await
            .0,
        StatusCode::CONFLICT
    );
}
