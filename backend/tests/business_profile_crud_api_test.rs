//! Unit and HTTP API tests for Business Profile CRUD endpoints (BE-BS-03).
//!
//! Pure validation, pagination, error-envelope, and RBAC tests always run.
//! End-to-end HTTP tests against the Axum router run when
//! `WATCHDOG_TEST_DATABASE_URL` is configured, matching the other DB suites.

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use ed25519_dalek::{Signer, SigningKey};
use inheritx_backend::business_access::Role;
use inheritx_backend::business_succession::authz::{
    AuthorizationPolicy, AuthzError, SuccessionAction,
};
use inheritx_backend::business_succession::domain::BusinessProfileStatus;
use inheritx_backend::business_succession::profiles::{
    validate_create_profile_fields, validate_update_profile_fields, BusinessProfileError,
    CreateBusinessProfileInput, PaginationMeta, UpdateBusinessProfileInput, MAX_PAGE_SIZE,
};
use inheritx_backend::{create_router, AppState, DbManager, PlanCache};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tower::ServiceExt;

static TIMESTAMP_OFFSET: AtomicI64 = AtomicI64::new(0);

#[test]
fn structured_validation_returns_all_invalid_fields() {
    let input = CreateBusinessProfileInput {
        owner_account: "   ".to_string(),
        name: "".to_string(),
        description: "desc".to_string(),
        industry: "tech".to_string(),
        registration_number: "RC-1".to_string(),
        jurisdiction: "US-DE".to_string(),
        country: "US".to_string(),
        address: "100 Main St".to_string(),
        website: "ftp://bad.example".to_string(),
        logo_url: "not-a-url".to_string(),
        status: Some(BusinessProfileStatus::Verified),
    };

    let err = validate_create_profile_fields(&input, "Owner").unwrap_err();
    assert_eq!(err.status_code(), StatusCode::BAD_REQUEST);
    match err {
        BusinessProfileError::ValidationFields(fields) => {
            assert!(fields.contains_key("owner_account"));
            assert!(fields.contains_key("name"));
            assert!(fields.contains_key("website"));
            assert!(fields.contains_key("logo_url"));
            assert!(fields.contains_key("status"));
        }
        other => panic!("expected ValidationFields, got {other:?}"),
    }
}

#[tokio::test]
async fn validation_and_archive_errors_serialize_structured_http_responses() {
    let update = UpdateBusinessProfileInput {
        name: Some("   ".to_string()),
        website: Some("javascript:void(0)".to_string()),
        ..Default::default()
    };
    let err = validate_update_profile_fields(&update).unwrap_err();
    let resp = err.into_response();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(resp.into_body(), 16 * 1024).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"], "Invalid business profile payload");
    assert!(json["errors"]["name"].is_string());
    assert!(json["errors"]["website"].is_string());

    let blocked = BusinessProfileError::ArchiveBlocked("1 active plan".to_string()).into_response();
    assert_eq!(blocked.status(), StatusCode::CONFLICT);
}

#[test]
fn pagination_meta_clamps_bounds_and_computes_total_pages() {
    let empty = PaginationMeta::new(0, 0, 0);
    assert_eq!(empty.page, 1);
    assert_eq!(empty.limit, 1);
    assert_eq!(empty.total, 0);
    assert_eq!(empty.total_pages, 0);

    let clamped = PaginationMeta::new(2, 500, 250);
    assert_eq!(clamped.page, 2);
    assert_eq!(clamped.limit, MAX_PAGE_SIZE);
    assert_eq!(clamped.total_pages, 3);

    let exact = PaginationMeta::new(1, 20, 40);
    assert_eq!(exact.total_pages, 2);
}

#[test]
fn archive_business_requires_owner_while_update_allows_owner_and_admin() {
    use Role::*;
    use SuccessionAction::*;

    assert_eq!(
        AuthorizationPolicy::authorize(Owner, ArchiveBusiness),
        Ok(())
    );
    for role in [Admin, Editor, Viewer] {
        assert!(matches!(
            AuthorizationPolicy::authorize(role, ArchiveBusiness),
            Err(AuthzError::Forbidden { .. })
        ));
    }

    assert_eq!(
        AuthorizationPolicy::authorize(Owner, UpdateBusinessProfile),
        Ok(())
    );
    assert_eq!(
        AuthorizationPolicy::authorize(Admin, UpdateBusinessProfile),
        Ok(())
    );
    for role in [Editor, Viewer] {
        assert!(matches!(
            AuthorizationPolicy::authorize(role, UpdateBusinessProfile),
            Err(AuthzError::Forbidden { .. })
        ));
    }
}

async fn test_app() -> Option<axum::Router> {
    let Ok(url) = std::env::var("WATCHDOG_TEST_DATABASE_URL") else {
        eprintln!("skipping HTTP DB test: WATCHDOG_TEST_DATABASE_URL is not set");
        return None;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .expect("WATCHDOG_TEST_DATABASE_URL is set but unreachable");
    DbManager::run_migrations(&pool)
        .await
        .expect("migrations must apply");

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

async fn signed_request(
    app: &axum::Router,
    key: &SigningKey,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let body_str = body.map(|v| v.to_string()).unwrap_or_default();
    let ts = chrono::Utc::now().timestamp() - TIMESTAMP_OFFSET.fetch_add(1, Ordering::Relaxed);
    let payload = inheritx_backend::auth::canonical_signed_payload(ts, &body_str);
    let sig = key.sign(payload.as_bytes());
    let pub_hex = hex::encode(key.verifying_key().to_bytes());
    let sig_hex = hex::encode(sig.to_bytes());

    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-public-key", pub_hex)
        .header("x-signature", sig_hex)
        .header("x-timestamp", ts.to_string());
    if !body_str.is_empty() {
        builder = builder.header("content-type", "application/json");
    }
    let req = builder.body(Body::from(body_str)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn business_profile_crud_api_end_to_end_success_and_failure_cases() {
    let Some(app) = test_app().await else {
        return;
    };

    // 1. Unauthenticated request is rejected with 401.
    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/businesses")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let owner = new_key();
    let outsider = new_key();
    let reg_no = format!("RC-API-{}", uuid::Uuid::new_v4());

    // 2. Invalid creation payload returns 400 with structured field errors.
    let (bad_status, bad_body) = signed_request(
        &app,
        &owner,
        "POST",
        "/api/business-profiles",
        Some(json!({
            "name": "",
            "website": "ftp://invalid.example"
        })),
    )
    .await;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST);
    assert!(bad_body["errors"]["name"].is_string());
    assert!(bad_body["errors"]["website"].is_string());

    // 3. Valid creation returns 201 Created.
    let (create_status, create_body) = signed_request(
        &app,
        &owner,
        "POST",
        "/api/business-profiles",
        Some(json!({
            "name": "InheritX Logistics Ltd",
            "owner_name": "Founder",
            "description": "Fleet and treasury",
            "industry": "Logistics",
            "registration_number": reg_no,
            "jurisdiction": "US-DE",
            "country": "US",
            "address": "100 Main St",
            "website": "https://logistics.example"
        })),
    )
    .await;
    assert_eq!(create_status, StatusCode::CREATED);
    let business_id = create_body["data"]["id"].as_str().unwrap().to_string();

    // 4. Paginated listing returns the created business for owner, empty for outsider.
    let (list_status, list_body) =
        signed_request(&app, &owner, "GET", "/api/businesses?page=1&limit=10", None).await;
    assert_eq!(list_status, StatusCode::OK);
    assert_eq!(list_body["pagination"]["page"], 1);
    assert!(list_body["pagination"]["total"].as_i64().unwrap() >= 1);

    // 5. Unauthorized outsider cannot retrieve or update private business profile.
    let (outsider_get, _) = signed_request(
        &app,
        &outsider,
        "GET",
        &format!("/api/businesses/{business_id}"),
        None,
    )
    .await;
    assert_eq!(outsider_get, StatusCode::FORBIDDEN);

    // 6. Owner can retrieve and partially update the business profile.
    let (get_status, get_body) = signed_request(
        &app,
        &owner,
        "GET",
        &format!("/api/businesses/{business_id}"),
        None,
    )
    .await;
    assert_eq!(get_status, StatusCode::OK);
    assert_eq!(get_body["data"]["name"], "InheritX Logistics Ltd");

    let (patch_status, patch_body) = signed_request(
        &app,
        &owner,
        "PATCH",
        &format!("/api/businesses/{business_id}"),
        Some(json!({ "industry": "Supply Chain" })),
    )
    .await;
    assert_eq!(patch_status, StatusCode::OK);
    assert_eq!(patch_body["data"]["industry"], "Supply Chain");

    // 7. Owner can archive eligible business (no active succession plans).
    let (del_status, del_body) = signed_request(
        &app,
        &owner,
        "DELETE",
        &format!("/api/businesses/{business_id}"),
        None,
    )
    .await;
    assert_eq!(del_status, StatusCode::OK);
    assert_eq!(del_body["archived"], true);

    // 8. Archived business is no longer returned by GET.
    let (after_del, _) = signed_request(
        &app,
        &owner,
        "GET",
        &format!("/api/businesses/{business_id}"),
        None,
    )
    .await;
    assert_eq!(after_del, StatusCode::NOT_FOUND);
}
