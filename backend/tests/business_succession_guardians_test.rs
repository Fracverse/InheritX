use chrono::Utc;
use ed25519_dalek::SigningKey;
use inheritx_backend::business_succession::domain::{ApprovalDecision, BusinessProfileStatus};
use inheritx_backend::business_succession::profiles::{
    BusinessProfileRepository, CreateBusinessProfileInput,
};
use inheritx_backend::business_succession::services::{
    ApprovalService, GuardianInput, GuardianService, ProofOfLifeService, ServiceError,
};
use inheritx_backend::DbManager;
use sqlx::PgPool;
use uuid::Uuid;

async fn database() -> Option<PgPool> {
    let url = std::env::var("WATCHDOG_TEST_DATABASE_URL").ok()?;
    let pool = PgPool::connect(&url)
        .await
        .expect("WATCHDOG_TEST_DATABASE_URL is set but unreachable");
    DbManager::run_migrations(&pool)
        .await
        .expect("migrations must apply cleanly");
    Some(pool)
}

fn wallet() -> String {
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    stellar_strkey::ed25519::PublicKey(key.verifying_key().to_bytes()).to_string()
}

async fn business_and_plan(pool: &PgPool, owner: &str) -> (Uuid, Uuid) {
    let business = BusinessProfileRepository::new(pool.clone())
        .create_with_owner(
            &CreateBusinessProfileInput {
                owner_account: owner.to_string(),
                name: "Guardian workflow test".to_string(),
                description: String::new(),
                industry: String::new(),
                registration_number: format!("GUARDIAN-{}", Uuid::new_v4()),
                jurisdiction: "US-DE".to_string(),
                country: "US".to_string(),
                address: String::new(),
                website: String::new(),
                logo_url: String::new(),
                status: Some(BusinessProfileStatus::Draft),
            },
            "Owner",
        )
        .await
        .expect("create test business");
    let plan_id = sqlx::query_scalar(
        "INSERT INTO business_succession_plans
            (owner_wallet, business_id, configuration, status, required_approvals)
         VALUES ($1, $2, '{}'::jsonb, 'submitted', 2)
         RETURNING id",
    )
    .bind(owner)
    .bind(business.id)
    .fetch_one(pool)
    .await
    .expect("create test succession plan");
    (business.id, plan_id)
}

#[tokio::test]
async fn guardian_approval_deadline_and_proof_of_life_flow_are_enforced() {
    let Some(pool) = database().await else {
        eprintln!("skipping: WATCHDOG_TEST_DATABASE_URL is not set");
        return;
    };

    let owner = wallet();
    let (business_id, plan_id) = business_and_plan(&pool, &owner).await;
    let core_plan_id = sqlx::query_scalar(
        "INSERT INTO plans (
            owner_address, token_address, amount, grace_period, grace_period_seconds,
            last_ping, is_active, status, onchain_plan_id
         ) VALUES ($1, 'TOKEN', 1000, 60, 60, $2, TRUE, 'ACTIVE', $3)
         RETURNING id",
    )
    .bind(&owner)
    .bind(Utc::now().timestamp())
    .bind((Uuid::new_v4().as_u128() & i64::MAX as u128) as i64)
    .fetch_one(&pool)
    .await
    .expect("create core plan");

    let proof_of_life = ProofOfLifeService::new(pool.clone());
    proof_of_life
        .link_core_plan(business_id, plan_id, core_plan_id, &owner)
        .await
        .expect("link core plan");

    let guardians = GuardianService::new(pool.clone());
    let first_guardian = wallet();
    let second_guardian = wallet();
    let input = |wallet_address: String| GuardianInput {
        wallet_address,
        name: "Guardian".to_string(),
        email: "guardian@example.test".to_string(),
        phone: None,
        responsibility: "Confirm succession decision".to_string(),
    };
    guardians
        .add(business_id, plan_id, &owner, &input(first_guardian.clone()))
        .await
        .expect("add first guardian");
    guardians
        .add(
            business_id,
            plan_id,
            &owner,
            &input(second_guardian.clone()),
        )
        .await
        .expect("add second guardian");
    assert!(matches!(
        guardians
            .add(business_id, plan_id, &owner, &input(first_guardian.clone()))
            .await,
        Err(ServiceError::Conflict(_))
    ));

    let approvals = ApprovalService::new(pool.clone());
    let request = approvals
        .create_request(business_id, plan_id, &owner, 3_600)
        .await
        .expect("create approval request");
    let unassigned_decision = approvals
        .record_decision(
            business_id,
            plan_id,
            &owner,
            ApprovalDecision::Approved,
            None,
        )
        .await;
    assert!(
        matches!(&unassigned_decision, Err(ServiceError::Conflict(_))),
        "unassigned guardian decision returned {unassigned_decision:?}"
    );
    let (first_decision, first_quorum) = approvals
        .record_decision(
            business_id,
            plan_id,
            &first_guardian,
            ApprovalDecision::Approved,
            None,
        )
        .await
        .expect("record first guardian decision");
    assert!(first_decision.decided_at.is_some());
    assert_eq!(first_quorum.approved, 1);
    let (duplicate, _) = approvals
        .record_decision(
            business_id,
            plan_id,
            &first_guardian,
            ApprovalDecision::Approved,
            None,
        )
        .await
        .expect("same decision is idempotent");
    assert_eq!(duplicate.id, first_decision.id);
    assert!(matches!(
        approvals
            .record_decision(
                business_id,
                plan_id,
                &first_guardian,
                ApprovalDecision::Rejected,
                None
            )
            .await,
        Err(ServiceError::Conflict(_))
    ));
    let (_, quorum) = approvals
        .record_decision(
            business_id,
            plan_id,
            &second_guardian,
            ApprovalDecision::Approved,
            Some("Confirmed"),
        )
        .await
        .expect("record second guardian decision");
    assert!(quorum.is_satisfied());
    let request_status: String = sqlx::query_scalar(
        "SELECT status FROM business_succession_approval_requests WHERE id = $1",
    )
    .bind(request.id)
    .fetch_one(&pool)
    .await
    .expect("read approval request");
    assert_eq!(request_status, "approved");

    sqlx::query(
        "UPDATE business_succession_plans
         SET status = 'active', activated_at = NOW(), activation_tx_hash = $2,
             activation_contract_id = 'test-contract', configuration_hash = 'test-hash'
         WHERE id = $1",
    )
    .bind(plan_id)
    .bind(format!("{:064x}", Uuid::new_v4().as_u128()))
    .execute(&pool)
    .await
    .expect("mark business plan active after its activation proof");
    proof_of_life
        .record_check_in(business_id, plan_id, &owner)
        .await
        .expect("record check-in");
    sqlx::query("UPDATE plans SET status = 'TRIGGER_FAILED' WHERE id = $1")
        .bind(core_plan_id)
        .execute(&pool)
        .await
        .expect("simulate recoverable trigger failure");
    let recovery = proof_of_life
        .record_check_in(business_id, plan_id, &owner)
        .await
        .expect("recover plan");
    assert_eq!(recovery["event_type"], "recovered");

    let records = proof_of_life
        .list_check_ins(business_id, plan_id)
        .await
        .expect("read check-in history");
    assert!(!records.iter().any(|event| event.event_type == "missed"));
    assert!(records.iter().any(|event| event.event_type == "recovered"));

    sqlx::query("UPDATE business_succession_plans SET status = 'pending_approval' WHERE id = $1")
        .bind(plan_id)
        .execute(&pool)
        .await
        .expect("prepare a follow-up approval request");
    let expired_request = approvals
        .create_request(business_id, plan_id, &owner, 3_600)
        .await
        .expect("create a follow-up request");
    sqlx::query(
        "UPDATE business_succession_approval_requests
         SET expires_at = NOW() - INTERVAL '1 second' WHERE id = $1",
    )
    .bind(expired_request.id)
    .execute(&pool)
    .await
    .expect("expire approval request");
    assert!(matches!(
        approvals
            .record_decision(
                business_id,
                plan_id,
                &first_guardian,
                ApprovalDecision::Approved,
                None
            )
            .await,
        Err(ServiceError::Conflict(_))
    ));
    let expired_status: String = sqlx::query_scalar(
        "SELECT status FROM business_succession_approval_requests WHERE id = $1",
    )
    .bind(expired_request.id)
    .fetch_one(&pool)
    .await
    .expect("read expired request");
    assert_eq!(expired_status, "expired");

    sqlx::query("DELETE FROM businesses WHERE id = $1")
        .bind(business_id)
        .execute(&pool)
        .await
        .expect("clean test business");
    sqlx::query("DELETE FROM plans WHERE id = $1")
        .bind(core_plan_id)
        .execute(&pool)
        .await
        .expect("clean core plan");
}
