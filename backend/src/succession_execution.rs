//! Succession execution orchestration (BE-BS-21).
//!
//! The inheritance contract splits execution in two. The backend can submit the
//! *trigger*; each *transfer* is a claim that only the beneficiary can sign
//! (`claimer.require_auth()` plus their claim code). So this service submits
//! the trigger and then tracks every allocation by reading contract state. It
//! never moves assets itself, and never reports a transfer the chain has not.
//!
//! Every call starts by reading the chain, so calling it again is always safe.

use crate::api::{guardian_unlock_threshold, AppState};
use crate::stellar_submit::{StellarSubmitClient, StellarSubmitError, TransactionLookup};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use stellar_xdr::{ScAddress, ScMap, ScVal};
use uuid::Uuid;

const MAX_ATTEMPTS: i32 = 3;
const BACKOFF: Duration = Duration::from_millis(500);
/// Longer than a full retry cycle, shorter than the watchdog's 15 minute
/// stale-claim window.
const LEASE_SECS: f64 = 600.0;
/// Submitted transactions are valid for 300s; after this an unseen one can no
/// longer be included, so submitting again is safe.
const RESUBMIT_AFTER_SECS: i64 = 360;
const BASIS_POINTS: u64 = 10_000;

#[derive(Debug, thiserror::Error)]
pub enum ExecutionError {
    #[error("Plan not found")]
    PlanNotFound,
    #[error("This plan has not been executed")]
    NotStarted,
    #[error("Plan is not eligible for execution: {0}")]
    NotEligible(&'static str),
    #[error("An execution is already in progress for this plan")]
    InProgress,
    #[error("On-chain execution is not configured")]
    NotConfigured,
    #[error("Contract state could not be read")]
    Chain(#[from] StellarSubmitError),
    #[error("Database error")]
    Database(#[from] sqlx::Error),
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ExecutionAsset {
    pub kind: String,
    pub asset: String,
    pub recipient: String,
    pub allocation_bps: Option<i32>,
    pub status: String,
    pub failure_reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Execution {
    pub plan_id: Uuid,
    pub status: String,
    pub tx_hash: Option<String>,
    pub attempts: i32,
    pub last_error: Option<String>,
    pub confirmed_at: Option<DateTime<Utc>>,
    pub assets: Vec<ExecutionAsset>,
}

#[derive(Debug, sqlx::FromRow)]
struct PlanRow {
    status: String,
    is_active: bool,
    is_paused: bool,
    onchain_plan_id: Option<i64>,
    deadline_passed: bool,
    in_flight_elsewhere: bool,
}

#[derive(Debug, sqlx::FromRow)]
struct Record {
    status: String,
    tx_hash: Option<String>,
    attempts: i32,
    last_error: Option<String>,
    submitted_at: Option<DateTime<Utc>>,
    confirmed_at: Option<DateTime<Utc>>,
}

/// Which contract entry point the collected approvals allow.
#[derive(Debug)]
enum TriggerPath {
    Inactivity,
    Guardians(Vec<String>),
}

async fn load_plan<'e>(
    db: impl sqlx::PgExecutor<'e>,
    plan_id: Uuid,
    for_update: bool,
) -> Result<PlanRow, ExecutionError> {
    let lock = if for_update { "FOR UPDATE" } else { "" };
    sqlx::query_as::<_, PlanRow>(&format!(
        "SELECT COALESCE(status, 'ACTIVE') AS status, \
                COALESCE(is_active, true) AS is_active, is_paused, onchain_plan_id, \
                COALESCE(last_ping IS NOT NULL AND inactivity_deadline_at <= NOW(), false) \
                    AS deadline_passed, \
                COALESCE(status = 'TRIGGERING' AND trigger_started_at \
                    > NOW() - make_interval(secs => 900), false) AS in_flight_elsewhere \
         FROM plans WHERE id = $1 {lock}"
    ))
    .bind(plan_id)
    .fetch_optional(db)
    .await?
    .ok_or(ExecutionError::PlanNotFound)
}

async fn load_record(db: &PgPool, plan_id: Uuid) -> Result<Option<Record>, sqlx::Error> {
    sqlx::query_as(
        "SELECT status, tx_hash, attempts, last_error, submitted_at, confirmed_at \
         FROM succession_executions WHERE plan_id = $1",
    )
    .bind(plan_id)
    .fetch_optional(db)
    .await
}

/// The stored execution, without touching the chain.
pub async fn get(db: &PgPool, plan_id: Uuid) -> Result<Execution, ExecutionError> {
    let record = load_record(db, plan_id)
        .await?
        .ok_or(ExecutionError::NotStarted)?;
    let assets = sqlx::query_as(
        "SELECT kind, asset, recipient, allocation_bps, status, failure_reason \
         FROM succession_execution_assets WHERE plan_id = $1 \
         ORDER BY kind, asset, recipient",
    )
    .bind(plan_id)
    .fetch_all(db)
    .await?;
    Ok(Execution {
        plan_id,
        status: record.status,
        tx_hash: record.tx_hash,
        attempts: record.attempts,
        last_error: record.last_error,
        confirmed_at: record.confirmed_at,
        assets,
    })
}

fn client_and_id<'a>(
    client: &'a StellarSubmitClient,
    plan: &PlanRow,
) -> Result<(&'a StellarSubmitClient, u64), ExecutionError> {
    if !client.soroban_enabled() {
        return Err(ExecutionError::NotConfigured);
    }
    let id = plan
        .onchain_plan_id
        .and_then(|id| u64::try_from(id).ok())
        .ok_or(ExecutionError::NotEligible("plan has no on-chain id"))?;
    Ok((client, id))
}

async fn is_triggered(client: &StellarSubmitClient, id: u64) -> Result<bool, StellarSubmitError> {
    let info = client
        .simulate_contract("get_inheritance_trigger", vec![ScVal::U64(id)])
        .await?;
    Ok(field(&info, "triggered_at").is_some())
}

/// Trigger conditions and approvals. Guardian approvals are only required to
/// execute before the inactivity deadline.
async fn check_conditions(
    db: &PgPool,
    plan_id: Uuid,
    plan: &PlanRow,
) -> Result<TriggerPath, ExecutionError> {
    let reject = |why| Err(ExecutionError::NotEligible(why));
    if !plan.is_active {
        return reject("plan is not active");
    }
    if plan.is_paused {
        return reject("plan is paused");
    }
    if !matches!(
        plan.status.as_str(),
        "ACTIVE" | "TRIGGERING" | "TRIGGER_FAILED" | "TRIGGERED"
    ) {
        return reject("plan status does not allow execution");
    }
    if plan.deadline_passed {
        return Ok(TriggerPath::Inactivity);
    }
    let signers: Vec<String> = sqlx::query_scalar(
        "SELECT guardian_address FROM guardian_signatures WHERE plan_id = $1 \
         ORDER BY created_at, guardian_address",
    )
    .bind(plan_id)
    .fetch_all(db)
    .await?;
    if signers.len() < guardian_unlock_threshold() as usize {
        return reject("inactivity deadline has not passed and guardian approvals are missing");
    }
    Ok(TriggerPath::Guardians(signers))
}

/// The approved allocations, as the contract holds them.
struct OnChainPlan {
    token: String,
    /// `(allocation_bps, is_claimed)` in contract order.
    beneficiaries: Vec<(u32, bool)>,
}

async fn read_onchain_plan(
    client: &StellarSubmitClient,
    id: u64,
) -> Result<OnChainPlan, ExecutionError> {
    let value = client
        .simulate_contract("get_plan_details", vec![ScVal::U64(id)])
        .await?;
    parse_plan(&value).ok_or(ExecutionError::NotEligible(
        "the contract holds no readable allocations for this plan",
    ))
}

fn field<'a>(value: &'a ScVal, name: &str) -> Option<&'a ScVal> {
    let ScVal::Map(Some(ScMap(entries))) = value else {
        return None;
    };
    entries
        .iter()
        .find(|e| matches!(&e.key, ScVal::Symbol(s) if s.0.as_slice() == name.as_bytes()))
        .map(|e| &e.val)
}

fn address_string(value: &ScVal) -> Option<String> {
    match value {
        ScVal::Address(ScAddress::Contract(id)) => {
            Some(stellar_strkey::Contract(id.0 .0).to_string())
        }
        _ => None,
    }
}

fn parse_plan(value: &ScVal) -> Option<OnChainPlan> {
    let ScVal::Vec(Some(list)) = field(value, "beneficiaries")? else {
        return None;
    };
    let beneficiaries = list
        .iter()
        .map(
            |b| match (field(b, "allocation_bp")?, field(b, "is_claimed")?) {
                (ScVal::U32(bps), ScVal::Bool(claimed)) => Some((*bps, *claimed)),
                _ => None,
            },
        )
        .collect::<Option<Vec<_>>>()?;
    Some(OnChainPlan {
        token: address_string(field(value, "token")?)?,
        beneficiaries,
    })
}

fn require_full_allocation(plan: &OnChainPlan) -> Result<(), ExecutionError> {
    let total: u64 = plan.beneficiaries.iter().map(|b| u64::from(b.0)).sum();
    if total != BASIS_POINTS {
        return Err(ExecutionError::NotEligible(
            "approved allocations do not add up to 100%",
        ));
    }
    Ok(())
}

/// Executes a plan, or returns the existing execution brought up to date.
pub async fn execute(
    db: &PgPool,
    client: &StellarSubmitClient,
    plan_id: Uuid,
) -> Result<Execution, ExecutionError> {
    let plan = load_plan(db, plan_id, false).await?;
    let (client, id) = client_and_id(client, &plan)?;

    // Someone else (watchdog, guardians, an earlier attempt) may have done it.
    // If the chain cannot be read, nothing is submitted.
    if is_triggered(client, id).await? {
        return reconcile_triggered(db, client, plan_id, id).await;
    }

    let path = check_conditions(db, plan_id, &plan).await?;
    require_full_allocation(&read_onchain_plan(client, id).await?)?;

    // A transaction we sent earlier may still land.
    if let Some(record) = load_record(db, plan_id).await? {
        if let (true, Some(hash)) = (record.status == "SUBMITTED", &record.tx_hash) {
            let expired = record
                .submitted_at
                .is_none_or(|at| (Utc::now() - at).num_seconds() > RESUBMIT_AFTER_SECS);
            match client.lookup_transaction(hash).await? {
                TransactionLookup::Failed(_) => {}
                TransactionLookup::NotFound { .. } if expired => {}
                _ => return get(db, plan_id).await,
            }
        }
    }

    claim(db, plan_id).await?;
    submit(db, client, plan_id, id, &path).await?;
    get(db, plan_id).await
}

/// Takes the exclusive right to submit for this plan.
async fn claim(db: &PgPool, plan_id: Uuid) -> Result<(), ExecutionError> {
    let mut tx = db.begin().await?;
    let plan = load_plan(&mut *tx, plan_id, true).await?;
    let ours: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM succession_executions \
         WHERE plan_id = $1 AND status IN ('SUBMITTING', 'SUBMITTED'))",
    )
    .bind(plan_id)
    .fetch_one(&mut *tx)
    .await?;
    // The watchdog and the guardian unlock mark their claim on the plan row.
    if plan.in_flight_elsewhere && !ours {
        return Err(ExecutionError::InProgress);
    }
    let claimed = sqlx::query(
        "INSERT INTO succession_executions AS e (plan_id, status, lease_until) \
         VALUES ($1, 'SUBMITTING', NOW() + make_interval(secs => $2)) \
         ON CONFLICT (plan_id) DO UPDATE \
         SET status = 'SUBMITTING', lease_until = EXCLUDED.lease_until, updated_at = NOW() \
         WHERE e.lease_until IS NULL OR e.lease_until < NOW()",
    )
    .bind(plan_id)
    .bind(LEASE_SECS)
    .execute(&mut *tx)
    .await?;
    if claimed.rows_affected() == 0 {
        return Err(ExecutionError::InProgress);
    }
    sqlx::query("UPDATE plans SET status = 'TRIGGERING', trigger_started_at = NOW() WHERE id = $1")
        .bind(plan_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Submits the trigger with bounded retries, then records what the chain says.
async fn submit(
    db: &PgPool,
    client: &StellarSubmitClient,
    plan_id: Uuid,
    id: u64,
    path: &TriggerPath,
) -> Result<(), ExecutionError> {
    let mut attempts = 0;
    let mut hash = None;
    let mut error = None;
    let mut unknown = false;

    while attempts < MAX_ATTEMPTS {
        // A lost response does not mean a lost transaction: look before resending.
        if attempts > 0 {
            tokio::time::sleep(BACKOFF * (1 << (attempts - 1))).await;
            match is_triggered(client, id).await {
                Ok(false) => {}
                Ok(true) => break,
                Err(e) => {
                    error = Some(e.to_string());
                    unknown = true;
                    break;
                }
            }
        }
        attempts += 1;
        let result = match path {
            TriggerPath::Inactivity => client.trigger_inheritance(id).await,
            TriggerPath::Guardians(signers) => client.guardian_emergency_trigger(id, signers).await,
        };
        match result {
            Ok(outcome) => {
                hash = Some(outcome.tx_hash);
                error = None;
                break;
            }
            Err(e) => {
                error = Some(e.to_string());
                match e {
                    // Still pending: resending now could double-submit.
                    StellarSubmitError::Timeout { hash: sent } => {
                        hash = Some(sent);
                        unknown = true;
                        break;
                    }
                    StellarSubmitError::Network(_) | StellarSubmitError::Rpc(_) => {}
                    StellarSubmitError::TransactionFailed { hash: sent, .. } => {
                        hash = Some(sent);
                        break;
                    }
                    _ => break,
                }
            }
        }
    }

    // Only contract state decides whether the trigger happened.
    let confirmed = is_triggered(client, id).await;
    let status = match confirmed {
        Ok(true) => "AWAITING_CLAIMS",
        // Accepted or possibly pending, but not visible yet.
        Ok(false) if unknown || error.is_none() => "SUBMITTED",
        Ok(false) => "TRIGGER_FAILED",
        Err(_) => "SUBMITTED",
    };
    if status == "AWAITING_CLAIMS" {
        error = None;
    }

    sqlx::query(
        "UPDATE succession_executions SET status = $2, tx_hash = COALESCE($3, tx_hash), \
         attempts = attempts + $4, last_error = $5, lease_until = NULL, \
         submitted_at = NOW(), updated_at = NOW() WHERE plan_id = $1",
    )
    .bind(plan_id)
    .bind(status)
    .bind(&hash)
    .bind(attempts)
    .bind(&error)
    .execute(db)
    .await?;
    sqlx::query(
        "UPDATE plans SET trigger_attempts = trigger_attempts + $2, last_trigger_error = $3, \
         status = CASE WHEN $4 = 'TRIGGER_FAILED' THEN 'TRIGGER_FAILED' ELSE status END \
         WHERE id = $1",
    )
    .bind(plan_id)
    .bind(attempts)
    .bind(&error)
    .bind(status)
    .execute(db)
    .await?;

    if status == "AWAITING_CLAIMS" {
        reconcile_triggered(db, client, plan_id, id).await?;
    }
    Ok(())
}

/// Brings an existing execution in line with the contract. Never submits.
pub async fn reconcile(
    db: &PgPool,
    client: &StellarSubmitClient,
    plan_id: Uuid,
) -> Result<Execution, ExecutionError> {
    let plan = load_plan(db, plan_id, false).await?;
    load_record(db, plan_id)
        .await?
        .ok_or(ExecutionError::NotStarted)?;
    let (client, id) = client_and_id(client, &plan)?;
    if is_triggered(client, id).await? {
        reconcile_triggered(db, client, plan_id, id).await
    } else {
        get(db, plan_id).await
    }
}

async fn upsert_contract_asset<'e>(
    db: impl sqlx::PgExecutor<'e>,
    plan_id: Uuid,
    asset: &str,
    recipient: &str,
    allocation_bps: Option<i32>,
    completed: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO succession_execution_assets \
         (plan_id, kind, asset, recipient, allocation_bps, status) \
         VALUES ($1, 'contract', $2, $3, $4, $5) \
         ON CONFLICT (plan_id, kind, asset, recipient) \
         DO UPDATE SET status = EXCLUDED.status, updated_at = NOW()",
    )
    .bind(plan_id)
    .bind(asset)
    .bind(recipient)
    .bind(allocation_bps)
    .bind(if completed { "COMPLETED" } else { "PENDING" })
    .execute(db)
    .await?;
    Ok(())
}

async fn reconcile_triggered(
    db: &PgPool,
    client: &StellarSubmitClient,
    plan_id: Uuid,
    id: u64,
) -> Result<Execution, ExecutionError> {
    // Read everything from the chain before writing anything.
    let onchain = read_onchain_plan(client, id).await?;

    // Extra ("basket") tokens. The contract exposes only the remaining balance
    // per token, not who has claimed, so each token is tracked as one item.
    let tokens = client
        .simulate_contract("get_basket_tokens", vec![ScVal::U64(id)])
        .await?;
    let tracked: Vec<String> = sqlx::query_scalar(
        "SELECT asset FROM succession_execution_assets \
         WHERE plan_id = $1 AND kind = 'contract' AND recipient = '*'",
    )
    .bind(plan_id)
    .fetch_all(db)
    .await?;
    let mut basket = Vec::new();
    if let ScVal::Vec(Some(tokens)) = &tokens {
        for token in tokens.iter() {
            let Some(asset) = address_string(token) else {
                continue;
            };
            let balance = client
                .simulate_contract("get_basket_balance", vec![ScVal::U64(id), token.clone()])
                .await?;
            let empty = matches!(balance, ScVal::U64(0));
            // A token that was never funded is not a transfer.
            if !empty || tracked.contains(&asset) {
                basket.push((asset, empty));
            }
        }
    }

    let mut tx = db.begin().await?;
    // Also covers triggers this service did not submit.
    sqlx::query(
        "INSERT INTO succession_executions (plan_id, status, confirmed_at) \
         VALUES ($1, 'AWAITING_CLAIMS', NOW()) \
         ON CONFLICT (plan_id) DO UPDATE SET \
         confirmed_at = COALESCE(succession_executions.confirmed_at, NOW()), \
         last_error = NULL, lease_until = NULL, updated_at = NOW()",
    )
    .bind(plan_id)
    .execute(&mut *tx)
    .await?;

    for (index, (bps, claimed)) in onchain.beneficiaries.iter().enumerate() {
        upsert_contract_asset(
            &mut *tx,
            plan_id,
            &onchain.token,
            &format!("beneficiary:{index}"),
            i32::try_from(*bps).ok(),
            *claimed,
        )
        .await?;
    }
    for (asset, empty) in &basket {
        upsert_contract_asset(&mut *tx, plan_id, asset, "*", None, *empty).await?;
    }

    // Off-chain payout legs. `completed` needs proof, as in execution_status.
    sqlx::query(
        "INSERT INTO succession_execution_assets \
         (plan_id, kind, asset, recipient, status, failure_reason) \
         SELECT p.plan_id, 'payout', pl.token_address, p.id::text, \
           CASE WHEN p.status::text = 'failed' THEN 'FAILED' \
                WHEN p.status::text = 'completed' AND p.confirmed_at IS NOT NULL \
                     AND NULLIF(TRIM(p.transaction_reference), '') IS NOT NULL THEN 'COMPLETED' \
                ELSE 'PENDING' END, \
           CASE WHEN p.status::text = 'failed' THEN p.failure_reason END \
         FROM payouts p JOIN plans pl ON pl.id = p.plan_id WHERE p.plan_id = $1 \
         ON CONFLICT (plan_id, kind, asset, recipient) DO UPDATE SET \
           status = EXCLUDED.status, failure_reason = EXCLUDED.failure_reason, updated_at = NOW()",
    )
    .bind(plan_id)
    .execute(&mut *tx)
    .await?;

    // Failures win; completion needs every on-chain item and every fiat leg.
    sqlx::query(
        "UPDATE succession_executions SET status = ( \
           SELECT CASE \
             WHEN COUNT(*) FILTER (WHERE a.status = 'FAILED') > 0 THEN 'PARTIALLY_FAILED' \
             WHEN COUNT(*) FILTER (WHERE a.kind = 'contract') > 0 \
              AND COUNT(*) FILTER (WHERE a.status <> 'COMPLETED' AND (a.kind = 'contract' OR \
                    EXISTS(SELECT 1 FROM payouts p WHERE p.id::text = a.recipient \
                           AND p.payout_type::text = 'fiat'))) = 0 THEN 'COMPLETED' \
             ELSE 'AWAITING_CLAIMS' END \
           FROM succession_execution_assets a WHERE a.plan_id = $1) \
         WHERE plan_id = $1",
    )
    .bind(plan_id)
    .execute(&mut *tx)
    .await?;

    // Never move a plan backwards from CLAIMABLE / PAID_OUT.
    let promoted: Option<String> = sqlx::query_scalar(
        "UPDATE plans SET status = 'TRIGGERED', last_trigger_error = NULL, \
         trigger_tx_hash = COALESCE(trigger_tx_hash, \
             (SELECT tx_hash FROM succession_executions WHERE plan_id = $1)) \
         WHERE id = $1 AND COALESCE(status, 'ACTIVE') IN ('ACTIVE', 'TRIGGERING', 'TRIGGER_FAILED') \
         RETURNING owner_address",
    )
    .bind(plan_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;

    if promoted.is_some() {
        let payload = json!({ "plan_id": plan_id, "onchain_plan_id": id });
        if let Err(e) =
            crate::WebhookDispatcherService::enqueue_event(db, "plan.triggered", &payload).await
        {
            tracing::warn!(plan_id = %plan_id, "Failed to enqueue plan.triggered: {e:?}");
        }
    }
    get(db, plan_id).await
}

async fn invalidate_cache(state: &AppState, plan_id: Uuid) {
    let row: Result<Option<(String, Vec<String>)>, _> = sqlx::query_as(
        "SELECT owner_address, ARRAY(SELECT wallet_address FROM beneficiaries WHERE plan_id = $1) \
         FROM plans WHERE id = $1",
    )
    .bind(plan_id)
    .fetch_optional(&state.db_pool)
    .await;
    if let Ok(Some((owner, beneficiaries))) = row {
        if let Err(e) = state
            .plan_cache
            .invalidate_queries(&owner, &beneficiaries)
            .await
        {
            tracing::warn!(plan_id = %plan_id, error = %e, "Failed to invalidate plan cache");
        }
    }
}

fn respond(result: Result<Execution, ExecutionError>) -> Response {
    let error = match result {
        Ok(execution) => return Json(json!({ "status": "ok", "data": execution })).into_response(),
        Err(error) => error,
    };
    let code = match &error {
        ExecutionError::PlanNotFound | ExecutionError::NotStarted => StatusCode::NOT_FOUND,
        ExecutionError::NotEligible(_) | ExecutionError::InProgress => StatusCode::CONFLICT,
        ExecutionError::NotConfigured => StatusCode::SERVICE_UNAVAILABLE,
        ExecutionError::Chain(e) => {
            tracing::error!(error = %e, "Succession execution: chain read failed");
            StatusCode::BAD_GATEWAY
        }
        ExecutionError::Database(e) => {
            tracing::error!(error = %e, "Succession execution: database error");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    (code, Json(json!({ "error": error.to_string() }))).into_response()
}

/// POST /api/admin/plans/{id}/execution
pub async fn start_execution(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<Uuid>,
) -> Response {
    // Detached so a dropped connection cannot abandon a submission midway.
    let task = tokio::spawn(async move {
        let result = execute(&state.db_pool, &state.stellar_submit, plan_id).await;
        invalidate_cache(&state, plan_id).await;
        result
    });
    match task.await {
        Ok(result) => respond(result),
        Err(e) => {
            tracing::error!(error = %e, "Succession execution task failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// GET /api/admin/plans/{id}/execution
pub async fn get_execution(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<Uuid>,
) -> Response {
    respond(get(&state.db_pool, plan_id).await)
}

/// POST /api/admin/plans/{id}/execution/reconcile
pub async fn reconcile_execution(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<Uuid>,
) -> Response {
    let result = reconcile(&state.db_pool, &state.stellar_submit, plan_id).await;
    invalidate_cache(&state, plan_id).await;
    respond(result)
}
