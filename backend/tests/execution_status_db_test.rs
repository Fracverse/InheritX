//! Database-backed coverage for GET /api/plans/{id}/execution-status.
//!
//! Set `WATCHDOG_TEST_DATABASE_URL` to a throwaway PostgreSQL database to run
//! these; without it they skip, matching the other database-backed suites.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use chrono::Utc;
use inheritx_backend::{create_router, AppState, PlanCache};
use serde_json::Value;
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

async fn database() -> Option<PgPool> {
    let url = std::env::var("WATCHDOG_TEST_DATABASE_URL").ok()?;
    let pool = PgPool::connect(&url)
        .await
        .expect("WATCHDOG_TEST_DATABASE_URL is set but unreachable");
    inheritx_backend::DbManager::run_migrations(&pool)
        .await
        .expect("migrations must apply cleanly");
    Some(pool)
}

fn app(db: PgPool) -> axum::Router {
    create_router(Arc::new(AppState {
        anchor: Arc::new(inheritx_backend::stellar_anchor::AnchorRegistry::new(
            "http://localhost:8081".to_string(),
        )),
        db_pool: db,
        read_pool: None,
        lending: None,
        kyc_tx: tokio::sync::broadcast::channel(16).0,
        status_tx: tokio::sync::broadcast::channel(16).0,
        announcement_tx: tokio::sync::broadcast::channel(16).0,
        kyc_webhook_secret: None,
        kyc_max_resubmit_attempts: 3,
        apy_config: inheritx_backend::yield_calculator::ApyConfig::default(),
        plan_cache: PlanCache::disabled(),
        plan_statistics_cache_ttl_secs: 60,
        apy_cache: dashmap::DashMap::new(),
        stellar_submit: inheritx_backend::stellar_submit::StellarSubmitClient::new(
            "https://horizon-testnet.stellar.org".to_string(),
        ),
    }))
}

async fn fetch(db: &PgPool, plan_id: Uuid) -> (StatusCode, Value) {
    let response = app(db.clone())
        .oneshot(
            Request::builder()
                .uri(format!("/api/plans/{plan_id}/execution-status"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn reports_transfers_as_complete_only_once_confirmed() {
    let Some(db) = database().await else {
        return;
    };

    let plan_id: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO plans (owner_address, token_address, amount, grace_period,
                           grace_period_seconds, last_ping, is_active, status, trigger_tx_hash)
        VALUES ('EXECUTION_STATUS_OWNER', 'TOKEN', 1000, 60, 60, $1, false, 'PAID_OUT', 'trigger-hash')
        RETURNING id
        "#,
    )
    .bind(Utc::now().timestamp())
    .fetch_one(&db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO payouts (plan_id, beneficiary_address, amount, payout_type, status)
         VALUES ($1, 'GBENEFICIARY', 1000, 'crypto', 'completed')",
    )
    .bind(plan_id)
    .execute(&db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO emergency_requests
            (plan_id, requester_address, requester_name, approvals_count, threshold_required)
         VALUES ($1, 'GREQUESTER', 'Requester', 1, 3)",
    )
    .bind(plan_id)
    .execute(&db)
    .await
    .unwrap();

    let (status, before) = fetch(&db, plan_id).await;
    sqlx::query(
        "UPDATE payouts SET transaction_reference = 'payout-hash', confirmed_at = NOW()
         WHERE plan_id = $1",
    )
    .bind(plan_id)
    .execute(&db)
    .await
    .unwrap();
    let (_, after) = fetch(&db, plan_id).await;

    sqlx::query("DELETE FROM payouts WHERE plan_id = $1")
        .bind(plan_id)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM plans WHERE id = $1")
        .bind(plan_id)
        .execute(&db)
        .await
        .unwrap();

    assert_eq!(status, StatusCode::OK);
    assert_eq!(before["data"]["overall"], "in_progress");
    assert_eq!(
        before["data"]["transfers"][0]["state"],
        "awaiting_confirmation"
    );
    assert_eq!(before["data"]["transaction"]["hash"], "trigger-hash");
    assert_eq!(
        before["data"]["approvals"]["emergency_requests"][0]["outstanding"],
        2
    );

    assert_eq!(after["data"]["overall"], "completed");
    assert_eq!(after["data"]["transfers"][0]["state"], "confirmed");
    assert_eq!(
        after["data"]["transfers"][0]["transaction_reference"],
        "payout-hash"
    );
}

#[tokio::test]
async fn unknown_plan_is_not_found() {
    let Some(db) = database().await else {
        return;
    };
    let (status, body) = fetch(&db, Uuid::new_v4()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Plan not found");
}
