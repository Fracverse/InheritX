//! Database-backed coverage for business collaborator access management.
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
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tower::ServiceExt;

/// ed25519 is deterministic and each signature is single-use, so every request
/// needs its own timestamp.
static TIMESTAMP_OFFSET: AtomicI64 = AtomicI64::new(0);

async fn app() -> Option<axum::Router> {
    let Ok(url) = std::env::var("WATCHDOG_TEST_DATABASE_URL") else {
        eprintln!("skipping: WATCHDOG_TEST_DATABASE_URL is not set");
        return None;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .expect("WATCHDOG_TEST_DATABASE_URL is set but unreachable");
    DbManager::run_migrations(&pool)
        .await
        .expect("migrations must apply to the test database");

    Some(create_router(Arc::new(AppState {
        anchor: Arc::new(inheritx_backend::stellar_anchor::AnchorRegistry::new(
            "http://localhost:8081".to_string(),
        )),
        db_pool: pool,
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
    })))
}

fn new_key() -> SigningKey {
    SigningKey::generate(&mut rand::thread_rng())
}

fn wallet(key: &SigningKey) -> String {
    stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes()).to_string()
}

async fn send(
    app: &axum::Router,
    key: &SigningKey,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let timestamp =
        chrono::Utc::now().timestamp() - TIMESTAMP_OFFSET.fetch_add(1, Ordering::Relaxed);
    let signature = key.sign(format!("{timestamp}.{body}").as_bytes());
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("User-Agent", "InheritX-Test/1.0")
        .header("Content-Type", "application/json")
        .header("X-Public-Key", hex::encode(key.verifying_key().to_bytes()))
        .header("X-Signature", hex::encode(signature.to_bytes()))
        .header("X-Timestamp", timestamp.to_string())
        .body(Body::from(body))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Creates a business and returns its id.
async fn create_business(app: &axum::Router, owner: &SigningKey) -> String {
    let (status, state) = send(
        app,
        owner,
        "POST",
        "/api/businesses",
        Some(json!({ "name": "Acme", "owner_name": "Olive" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{state}");
    state["businesses"][0]["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn business_profile_can_be_created_and_edited_as_a_draft() {
    let Some(app) = app().await else { return };
    let owner = new_key();
    let (status, state) = send(
        &app,
        &owner,
        "POST",
        "/api/businesses",
        Some(json!({
            "name": "Northwind Foods",
            "owner_name": "Olive",
            "description": "Family food business",
            "industry": "Food production",
            "registration_number": "NF-100",
            "country": "Nigeria",
            "address": "Lagos",
            "website": "https://example.test",
            "status": "draft"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{state}");
    let id = state["businesses"][0]["id"].as_str().unwrap();
    assert_eq!(state["businesses"][0]["industry"], "Food production");
    assert_eq!(state["businesses"][0]["status"], "draft");

    let (status, updated) = send(
        &app,
        &owner,
        "PUT",
        &format!("/api/businesses/{id}"),
        Some(json!({
            "name": "Northwind Foods Ltd",
            "owner_name": "Olive",
            "description": "Updated profile",
            "industry": "Food production",
            "registration_number": "NF-100",
            "country": "Nigeria",
            "address": "Lagos",
            "website": "https://example.test",
            "status": "draft"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["businesses"][0]["name"], "Northwind Foods Ltd");
    assert_eq!(updated["businesses"][0]["description"], "Updated profile");
}

async fn invite(
    app: &axum::Router,
    by: &SigningKey,
    business: &str,
    invitee: &SigningKey,
    role: &str,
) -> (StatusCode, Value) {
    send(
        app,
        by,
        "POST",
        &format!("/api/businesses/{business}/collaborators"),
        Some(json!({ "name": role, "wallet_address": wallet(invitee), "role": role })),
    )
    .await
}

async fn accept(app: &axum::Router, by: &SigningKey, business: &str) -> (StatusCode, Value) {
    send(
        app,
        by,
        "POST",
        &format!("/api/businesses/{business}/invitation/accept"),
        None,
    )
    .await
}

/// Invites `invitee` as the owner, accepts, and returns the collaborator id.
async fn add_member(
    app: &axum::Router,
    owner: &SigningKey,
    business: &str,
    invitee: &SigningKey,
    role: &str,
) -> String {
    let (status, state) = invite(app, owner, business, invitee, role).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(accept(app, invitee, business).await.0, StatusCode::OK);
    collaborator_id(&state, invitee)
}

fn collaborator_id(state: &Value, key: &SigningKey) -> String {
    let address = wallet(key);
    state["businesses"][0]["collaborators"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["wallet_address"] == address.as_str())
        .expect("collaborator listed")["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn set_role(
    app: &axum::Router,
    by: &SigningKey,
    business: &str,
    collaborator: &str,
    role: &str,
) -> (StatusCode, Value) {
    send(
        app,
        by,
        "PUT",
        &format!("/api/businesses/{business}/collaborators/{collaborator}/role"),
        Some(json!({ "role": role })),
    )
    .await
}

async fn revoke(
    app: &axum::Router,
    by: &SigningKey,
    business: &str,
    collaborator: &str,
) -> (StatusCode, Value) {
    send(
        app,
        by,
        "DELETE",
        &format!("/api/businesses/{business}/collaborators/{collaborator}"),
        None,
    )
    .await
}

#[tokio::test]
async fn unauthenticated_requests_are_rejected() {
    let Some(app) = app().await else { return };
    let request = Request::builder()
        .uri("/api/business-access")
        .header("User-Agent", "InheritX-Test/1.0")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn access_lifecycle_is_applied_and_recorded() {
    let Some(app) = app().await else { return };
    let (owner, member) = (new_key(), new_key());
    let business = create_business(&app, &owner).await;

    let (status, state) = invite(&app, &owner, &business, &member, "viewer").await;
    assert_eq!(status, StatusCode::OK, "{state}");
    let id = collaborator_id(&state, &member);
    assert_eq!(state["permissions"].as_array().unwrap().len(), 4);

    // A pending invitee sees the invitation but not the business.
    let (_, state) = send(&app, &member, "GET", "/api/business-access", None).await;
    assert_eq!(state["businesses"], json!([]));
    assert_eq!(state["invitations"][0]["role"], "viewer");

    assert_eq!(
        invite(&app, &owner, &business, &member, "viewer").await.0,
        StatusCode::CONFLICT
    );

    let (status, state) = accept(&app, &member, &business).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["businesses"][0]["your_role"], "viewer");
    assert_eq!(
        accept(&app, &member, &business).await.0,
        StatusCode::NOT_FOUND
    );

    assert_eq!(
        set_role(&app, &owner, &business, &id, "admin").await.0,
        StatusCode::OK
    );
    // Setting the same role again is a no-op and must not add history.
    assert_eq!(
        set_role(&app, &owner, &business, &id, "admin").await.0,
        StatusCode::OK
    );

    let (status, state) = revoke(&app, &owner, &business, &id).await;
    assert_eq!(status, StatusCode::OK);
    let view = &state["businesses"][0];
    assert_eq!(view["collaborators"].as_array().unwrap().len(), 1);
    let actions: Vec<_> = view["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "access_revoked",
            "role_changed",
            "invitation_accepted",
            "invited",
            "business_created"
        ]
    );
    assert_eq!(view["history"][1]["previous_role"], "viewer");
    assert_eq!(view["history"][1]["new_role"], "admin");
    assert_eq!(view["history"][0]["actor_wallet"], wallet(&owner));

    // Revocation is immediate, and the wallet can be invited again.
    let (_, state) = send(&app, &member, "GET", "/api/business-access", None).await;
    assert_eq!(state["businesses"], json!([]));
    assert_eq!(
        invite(&app, &member, &business, &new_key(), "viewer")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        invite(&app, &owner, &business, &member, "viewer").await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn only_authorized_administrators_can_manage_access() {
    let Some(app) = app().await else { return };
    let (owner, admin, editor, viewer, outsider) =
        (new_key(), new_key(), new_key(), new_key(), new_key());
    let business = create_business(&app, &owner).await;
    add_member(&app, &owner, &business, &admin, "admin").await;
    let editor_id = add_member(&app, &owner, &business, &editor, "editor").await;
    let viewer_id = add_member(&app, &owner, &business, &viewer, "viewer").await;

    // A pending administrator has no authority until they accept.
    let pending_admin = new_key();
    invite(&app, &owner, &business, &pending_admin, "admin").await;

    for (key, expected) in [
        (&editor, StatusCode::FORBIDDEN),
        (&viewer, StatusCode::FORBIDDEN),
        (&outsider, StatusCode::NOT_FOUND),
        (&pending_admin, StatusCode::NOT_FOUND),
    ] {
        assert_eq!(
            invite(&app, key, &business, &new_key(), "viewer").await.0,
            expected
        );
        assert_eq!(
            set_role(&app, key, &business, &viewer_id, "editor").await.0,
            expected
        );
        assert_eq!(revoke(&app, key, &business, &editor_id).await.0, expected);

        let (_, state) = send(&app, key, "GET", "/api/business-access", None).await;
        for view in state["businesses"].as_array().unwrap() {
            assert_eq!(view["collaborators"], json!([]));
            assert_eq!(view["history"], json!([]));
        }
    }

    // An authorized administrator can manage editors and viewers.
    assert_eq!(
        set_role(&app, &admin, &business, &viewer_id, "editor")
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        revoke(&app, &admin, &business, &editor_id).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn administrators_cannot_escalate_or_touch_peers_and_owner() {
    let Some(app) = app().await else { return };
    let (owner, admin, peer, viewer) = (new_key(), new_key(), new_key(), new_key());
    let business = create_business(&app, &owner).await;
    let admin_id = add_member(&app, &owner, &business, &admin, "admin").await;
    let peer_id = add_member(&app, &owner, &business, &peer, "admin").await;
    let viewer_id = add_member(&app, &owner, &business, &viewer, "viewer").await;
    let (_, state) = send(&app, &admin, "GET", "/api/business-access", None).await;
    let owner_id = collaborator_id(&state, &owner);

    let denied = StatusCode::FORBIDDEN;
    for role in ["admin", "owner"] {
        let (status, _) = invite(&app, &admin, &business, &new_key(), role).await;
        assert_eq!(status, denied);
        let (status, _) = set_role(&app, &admin, &business, &viewer_id, role).await;
        assert_eq!(status, denied);
    }
    for id in [&owner_id, &peer_id, &admin_id] {
        assert_eq!(
            set_role(&app, &admin, &business, id, "viewer").await.0,
            denied
        );
        assert_eq!(revoke(&app, &admin, &business, id).await.0, denied);
    }

    // Not even the owner can remove or duplicate the owner.
    assert_eq!(revoke(&app, &owner, &business, &owner_id).await.0, denied);
    assert_eq!(
        set_role(&app, &owner, &business, &viewer_id, "owner")
            .await
            .0,
        denied
    );
}

#[tokio::test]
async fn managing_one_business_grants_nothing_in_another() {
    let Some(app) = app().await else { return };
    let (owner_a, owner_b, member) = (new_key(), new_key(), new_key());
    let business_a = create_business(&app, &owner_a).await;
    let business_b = create_business(&app, &owner_b).await;
    let member_id = add_member(&app, &owner_a, &business_a, &member, "viewer").await;

    let missing = StatusCode::NOT_FOUND;
    assert_eq!(
        revoke(&app, &owner_b, &business_a, &member_id).await.0,
        missing
    );
    // Reaching the collaborator through a business the caller does own.
    assert_eq!(
        revoke(&app, &owner_b, &business_b, &member_id).await.0,
        missing
    );
}
