//! Database-backed coverage for the business succession plan schema.

use inheritx_backend::{succession_plans::SuccessionPlanRepository, DbManager};
use uuid::Uuid;

async fn pool() -> Option<sqlx::PgPool> {
    let url = std::env::var("WATCHDOG_TEST_DATABASE_URL").ok()?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .ok()?;
    DbManager::run_migrations(&pool).await.ok()?;
    Some(pool)
}

async fn insert_business(pool: &sqlx::PgPool) -> Uuid {
    sqlx::query_scalar("INSERT INTO businesses (name) VALUES ('Succession Test Co') RETURNING id")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn insert_asset(pool: &sqlx::PgPool, business: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO business_assets
         (business_id, registered_by, name, category, ledger_type)
         VALUES ($1, 'GTEST', 'Factory', 'Real estate', 'off_chain')
         RETURNING id",
    )
    .bind(business)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn schema_supports_multiple_plans_and_repository_crud() {
    let Some(pool) = pool().await else {
        eprintln!("skipping: WATCHDOG_TEST_DATABASE_URL is not set");
        return;
    };
    let business = insert_business(&pool).await;
    let config = serde_json::json!({
        "triggerSettings": {"conditions": ["inactivity"]},
        "assets": [],
        "successors": []
    });

    let first = SuccessionPlanRepository::create(&pool, "GOWNER", business, config.clone())
        .await
        .unwrap();
    let second = SuccessionPlanRepository::create(&pool, "GOWNER", business, config)
        .await
        .unwrap();

    assert_ne!(first.id, second.id);
    assert_eq!(first.business_id, business);
    assert_eq!(
        SuccessionPlanRepository::list_by_business(&pool, business)
            .await
            .unwrap()
            .len(),
        2
    );

    let active = SuccessionPlanRepository::set_status(&pool, first.id, "active")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active.status, "active");
    assert!(active.activated_at.is_some());
    assert_eq!(active.version, 2);
}

#[tokio::test]
async fn status_onchain_uniqueness_and_asset_integrity_are_enforced() {
    let Some(pool) = pool().await else {
        eprintln!("skipping: WATCHDOG_TEST_DATABASE_URL is not set");
        return;
    };
    let business = insert_business(&pool).await;
    let asset = insert_asset(&pool, business).await;

    let first: Uuid = sqlx::query_scalar(
        "INSERT INTO business_succession_plans
         (owner_wallet, owner_account, business_id, configuration, onchain_plan_id)
         VALUES ('GONE', 'GONE', $1, '{}'::jsonb, 44)
         RETURNING id",
    )
    .bind(business)
    .fetch_one(&pool)
    .await
    .unwrap();

    let duplicate = sqlx::query(
        "INSERT INTO business_succession_plans
         (owner_wallet, owner_account, business_id, configuration, onchain_plan_id)
         VALUES ('GTWO', 'GTWO', $1, '{}'::jsonb, 44)",
    )
    .bind(business)
    .execute(&pool)
    .await;
    assert!(
        duplicate.is_err(),
        "on-chain plan identifiers must be unique"
    );

    let invalid_status =
        sqlx::query("UPDATE business_succession_plans SET status = 'unknown-status' WHERE id = $1")
            .bind(first)
            .execute(&pool)
            .await;
    assert!(
        invalid_status.is_err(),
        "unsupported plan statuses must fail"
    );

    sqlx::query("INSERT INTO business_succession_plan_assets (plan_id, asset_id) VALUES ($1, $2)")
        .bind(first)
        .bind(asset)
        .execute(&pool)
        .await
        .unwrap();

    let missing_asset = sqlx::query(
        "INSERT INTO business_succession_plan_assets (plan_id, asset_id)
         VALUES ($1, $2)",
    )
    .bind(first)
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await;
    assert!(
        missing_asset.is_err(),
        "missing assets must fail referential integrity"
    );

    let successor = SuccessionPlanRepository::add_successor(
        &pool,
        first,
        inheritx_backend::succession_plans::SuccessionSuccessorInput {
            name: "A successor".into(),
            email: Some("successor@example.test".into()),
            wallet_address: Some("GSUCCESSOR".into()),
            relationship: Some("child".into()),
            allocation_bps: 10000,
        },
    )
    .await
    .unwrap();
    assert_eq!(successor.plan_id, first);

    let approval = SuccessionPlanRepository::request_approval(&pool, first, "GAPPROVER")
        .await
        .unwrap();
    let approved =
        SuccessionPlanRepository::decide_approval(&pool, approval.id, "approved", Some("verified"))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(approved.status, "approved");
    assert!(approved.decided_at.is_some());
}

#[test]
fn migration_pair_is_present_and_down_is_reversible() {
    let up = include_str!("../migrations/20261224000000_enhance_business_succession_plans.up.sql");
    let down =
        include_str!("../migrations/20261224000000_enhance_business_succession_plans.down.sql");
    assert!(up.contains("CREATE UNIQUE INDEX"));
    assert!(up.contains("ON DELETE CASCADE"));
    assert!(down.contains("DROP TABLE IF EXISTS business_succession_approvals"));
    assert!(down.contains("DROP COLUMN IF EXISTS owner_account"));

    let allocation_up = include_str!(
        "../migrations/20261225000000_add_succession_allocations_and_trigger_version.up.sql"
    );
    let allocation_down = include_str!(
        "../migrations/20261225000000_add_succession_allocations_and_trigger_version.down.sql"
    );
    assert!(allocation_up.contains("business_succession_allocations"));
    assert!(allocation_up.contains("trigger_config_version"));
    assert!(allocation_down.contains("DROP TABLE IF EXISTS business_succession_allocations"));
}
