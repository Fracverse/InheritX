//! Succession execution progress, from trigger evaluation to asset transfer.
//!
//! `GET /api/plans/{id}/execution-status` derives every stage from persisted
//! state so clients never have to infer progress themselves. Two rules matter:
//!
//! * A transfer is `confirmed` only when its payout is `completed` *and* has a
//!   transaction reference *and* a confirmation time. The plan-level `PAID_OUT`
//!   status is not evidence: it is written while payouts are still processing.
//! * The route is public, like the other plan reads, so raw failure text is
//!   never returned. It is mapped to an explanation the reader can act on.

use crate::api::{guardian_unlock_threshold, AppState};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageState {
    Pending,
    InProgress,
    Completed,
    Failed,
    /// The stage did not apply to this execution.
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Pending,
    Processing,
    /// Marked complete by the payout processor, but without proof of settlement.
    AwaitingConfirmation,
    Confirmed,
    Failed,
}

/// Who has to act before a failed step can proceed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryMode {
    /// The backend will try again by itself.
    Automatic,
    /// The owner or guardians can submit the trigger again.
    Manual,
    /// Nothing the reader can do will retry it; an operator must step in.
    Support,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    pub code: &'static str,
    pub explanation: &'static str,
    pub action: &'static str,
    pub retry: RetryMode,
}

#[derive(Debug, Serialize)]
pub struct Stage {
    pub id: &'static str,
    pub label: &'static str,
    pub state: StageState,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct GracePeriod {
    pub duration_seconds: i64,
    /// Absent once the inactivity timer no longer describes this execution.
    pub ends_at: Option<DateTime<Utc>>,
    pub remaining_seconds: i64,
}

#[derive(Debug, Serialize)]
pub struct GuardianApprovals {
    pub collected: i64,
    pub required: i64,
    pub outstanding: i64,
}

#[derive(Debug, Serialize)]
pub struct EmergencyApproval {
    pub request_id: Uuid,
    pub collected: i32,
    pub required: i32,
    pub outstanding: i32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct Approvals {
    pub guardians: GuardianApprovals,
    pub emergency_requests: Vec<EmergencyApproval>,
}

#[derive(Debug, Serialize)]
pub struct EligibleAsset {
    pub token_address: String,
    pub amount: String,
    pub accrued_yield: String,
    /// Portion still lent out, which must be recalled before it can move.
    pub outstanding_loaned: String,
    pub eligible: bool,
}

#[derive(Debug, Serialize)]
pub struct ExecutionTransaction {
    pub hash: Option<String>,
    pub confirmed: bool,
    pub attempts: i32,
    pub started_at: Option<DateTime<Utc>>,
    pub failure: Option<Failure>,
}

#[derive(Debug, Serialize)]
pub struct Transfer {
    pub id: Uuid,
    pub beneficiary_address: String,
    pub amount: String,
    pub payout_type: String,
    pub state: TransferState,
    pub transaction_reference: Option<String>,
    pub created_at: DateTime<Utc>,
    pub confirmed_at: Option<DateTime<Utc>>,
    pub failure: Option<Failure>,
}

#[derive(Debug, Serialize)]
pub struct ExecutionStatus {
    pub plan_id: Uuid,
    pub plan_status: String,
    pub overall: &'static str,
    pub stages: Vec<Stage>,
    pub grace_period: GracePeriod,
    pub approvals: Approvals,
    pub assets: Vec<EligibleAsset>,
    pub transaction: ExecutionTransaction,
    pub transfers: Vec<Transfer>,
    pub generated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct PlanState {
    id: Uuid,
    token_address: String,
    amount: Decimal,
    accrued_yield: Decimal,
    grace_period_seconds: i64,
    last_ping: i64,
    is_active: bool,
    is_paused: bool,
    status: String,
    trigger_tx_hash: Option<String>,
    trigger_attempts: i32,
    trigger_started_at: Option<DateTime<Utc>>,
    last_trigger_error: Option<String>,
    outstanding_loaned: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct EmergencyRow {
    id: Uuid,
    approvals_count: i32,
    threshold_required: i32,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct TransferRow {
    id: Uuid,
    beneficiary_address: String,
    amount: String,
    payout_type: String,
    status: String,
    transaction_reference: Option<String>,
    confirmed_at: Option<DateTime<Utc>>,
    failure_reason: Option<String>,
    created_at: DateTime<Utc>,
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// Pulls the transaction hash out of a recorded trigger error, so a submission
/// that timed out or failed on-chain can still be looked up.
fn hash_in(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .find(|word| word.len() == 64 && word.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_string)
}

fn trigger_failure(reason: &str, retry: RetryMode) -> Failure {
    let text = reason.to_lowercase();
    let (code, explanation, action) = if text.contains("timed out") {
        (
            "confirmation_timeout",
            "The network did not confirm the transaction in time. It may still have gone through.",
            "Check the transaction reference on the explorer before anyone submits it again.",
        )
    } else if text.contains("onchain_plan_id")
        || text.contains("not configured")
        || text.contains("must be configured")
        || text.contains("invalid soroban configuration")
    {
        (
            "not_configured",
            "This plan is not connected to the on-chain contract, so it cannot be executed.",
            "Contact support with the plan ID so the on-chain setup can be corrected.",
        )
    } else if text.contains("inherit/trigger event") || text.contains("triggered plan") {
        (
            "unverified",
            "The transaction was accepted, but the contract did not confirm that this plan was triggered.",
            "Contact support with the transaction reference. Do not submit it again.",
        )
    } else if text.contains("failed to reach") || text.contains("rpc returned an error") {
        (
            "network_error",
            "The Stellar network could not be reached, so nothing was executed.",
            "No funds have moved. The trigger can be submitted again once the network recovers.",
        )
    } else {
        (
            "rejected",
            "The Stellar network or the inheritance contract rejected the execution.",
            "No transfer was confirmed. Contact support with the plan ID to find out why.",
        )
    };

    // An uncertain or permanently broken trigger must not be blindly repeated.
    let retry = match code {
        "network_error" => retry,
        _ if retry == RetryMode::Automatic => retry,
        _ => RetryMode::Support,
    };

    Failure {
        code,
        explanation,
        action,
        retry,
    }
}

fn transfer_failure(reason: Option<&str>) -> Failure {
    let text = reason.unwrap_or_default().to_lowercase();
    let (code, explanation, action) = if text.contains("trustline") || text.contains("op_no_trust")
    {
        (
            "missing_trustline",
            "The beneficiary's wallet is not set up to receive this asset.",
            "Add a trustline for the asset in the beneficiary's wallet, then ask support to retry.",
        )
    } else if text.contains("kyc") {
        (
            "kyc_required",
            "The beneficiary's identity verification is missing or was not approved.",
            "Complete identity verification for the beneficiary, then ask support to retry.",
        )
    } else if text.contains("limit") {
        (
            "limit_exceeded",
            "The transfer is over the beneficiary's daily payout limit.",
            "Wait 24 hours for the limit to reset, then ask support to retry.",
        )
    } else if text.contains("bank") || text.contains("account number") {
        (
            "invalid_bank_details",
            "The payout provider did not accept the beneficiary's bank details.",
            "Check the bank name and account number, then send the corrections to support.",
        )
    } else if text.contains("timeout") || text.contains("timed out") {
        (
            "confirmation_timeout",
            "The transfer was not confirmed in time. It may still have gone through.",
            "Check the beneficiary's balance and any transaction reference before asking for a retry.",
        )
    } else {
        (
            "transfer_failed",
            "The transfer did not go through, and its funds are not confirmed as delivered.",
            "Contact support with the transfer ID so it can be investigated and retried.",
        )
    };

    Failure {
        code,
        explanation,
        action,
        retry: RetryMode::Support,
    }
}

fn build_transfer(row: TransferRow) -> Transfer {
    let transaction_reference = non_empty(row.transaction_reference);
    let state = match row.status.as_str() {
        "failed" => TransferState::Failed,
        "completed" if transaction_reference.is_some() && row.confirmed_at.is_some() => {
            TransferState::Confirmed
        }
        "completed" => TransferState::AwaitingConfirmation,
        "processing" => TransferState::Processing,
        _ => TransferState::Pending,
    };

    Transfer {
        id: row.id,
        beneficiary_address: row.beneficiary_address,
        amount: row.amount,
        payout_type: row.payout_type,
        state,
        transaction_reference,
        created_at: row.created_at,
        confirmed_at: row
            .confirmed_at
            .filter(|_| state == TransferState::Confirmed),
        failure: (state == TransferState::Failed)
            .then(|| transfer_failure(row.failure_reason.as_deref())),
    }
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

fn build_status(
    plan: PlanState,
    signatures: i64,
    threshold: i64,
    emergency: Vec<EmergencyRow>,
    payouts: Vec<TransferRow>,
    now: DateTime<Utc>,
) -> ExecutionStatus {
    let status = plan.status.as_str();
    let paid_out = status == "PAID_OUT";
    let triggered = paid_out || matches!(status, "TRIGGERED" | "CLAIMABLE");
    let submitted = triggered || matches!(status, "TRIGGERING" | "TRIGGER_FAILED");
    let cancelled = !paid_out && (!plan.is_active || status == "DEACTIVATED");

    // Paying out and cancelling both overwrite `last_ping`, so the deadline
    // derived from it is meaningless afterwards.
    let deadline = (!paid_out && !cancelled)
        .then(|| plan.last_ping.saturating_add(plan.grace_period_seconds))
        .and_then(|secs| DateTime::from_timestamp(secs, 0));
    let elapsed = deadline.is_some_and(|d| d <= now);
    let remaining_seconds = deadline.map_or(0, |d| (d - now).num_seconds().max(0));

    let (trigger_state, trigger_detail) = if cancelled {
        (StageState::Skipped, "The plan was cancelled.")
    } else if submitted {
        (StageState::Completed, "The trigger condition was met.")
    } else if plan.is_paused {
        (
            StageState::Pending,
            "An administrator has paused this plan.",
        )
    } else if elapsed {
        (
            StageState::InProgress,
            "The inactivity deadline has passed and the plan is waiting to be triggered.",
        )
    } else {
        (
            StageState::InProgress,
            "Monitoring the owner's activity. No trigger condition has been met.",
        )
    };

    let (grace_state, grace_detail) = if cancelled {
        (StageState::Skipped, "The plan was cancelled.")
    } else if paid_out || elapsed {
        (StageState::Completed, "The grace period has ended.")
    } else if submitted {
        (
            StageState::Skipped,
            "The plan was triggered before the grace period ended.",
        )
    } else {
        (
            StageState::InProgress,
            "The owner can still confirm activity and reset the timer.",
        )
    };

    let outstanding = (threshold - signatures).max(0);
    let emergency_requests: Vec<EmergencyApproval> = emergency
        .into_iter()
        .map(|r| EmergencyApproval {
            request_id: r.id,
            collected: r.approvals_count,
            required: r.threshold_required,
            outstanding: (r.threshold_required - r.approvals_count).max(0),
            created_at: r.created_at,
        })
        .collect();
    let (approval_state, approval_detail) = if outstanding == 0 {
        (
            StageState::Completed,
            "All required guardian approvals were collected.".to_string(),
        )
    } else if submitted || cancelled {
        (
            StageState::Skipped,
            "Guardian approvals were not needed.".to_string(),
        )
    } else {
        (
            if signatures > 0 {
                StageState::InProgress
            } else {
                StageState::Pending
            },
            format!(
                "{} outstanding. Approvals are only needed to unlock the plan before the grace period ends.",
                plural(outstanding as usize, "guardian approval")
            ),
        )
    };

    let trigger_error = non_empty(plan.last_trigger_error);
    let trigger_failed =
        !cancelled && (status == "TRIGGER_FAILED" || (!submitted && trigger_error.is_some()));
    let failure = trigger_failed.then(|| {
        let retry = if status == "TRIGGER_FAILED" {
            RetryMode::Support
        } else if elapsed {
            // The watchdog picks up expired ACTIVE plans on its next sweep.
            RetryMode::Automatic
        } else {
            RetryMode::Manual
        };
        trigger_failure(trigger_error.as_deref().unwrap_or_default(), retry)
    });
    let confirmed_hash = non_empty(plan.trigger_tx_hash).filter(|_| triggered);
    let execution_confirmed = confirmed_hash.is_some();
    let hash = confirmed_hash.or_else(|| {
        trigger_failed
            .then(|| trigger_error.as_deref().and_then(hash_in))
            .flatten()
    });

    let (execution_state, execution_detail) = if cancelled {
        (StageState::Skipped, "The plan was cancelled.")
    } else if trigger_failed {
        (
            StageState::Failed,
            "The execution transaction did not succeed.",
        )
    } else if execution_confirmed {
        (
            StageState::Completed,
            "The execution transaction was confirmed on-chain.",
        )
    } else if triggered {
        (
            StageState::InProgress,
            "The plan is triggered, but no on-chain transaction has been recorded for it.",
        )
    } else if status == "TRIGGERING" {
        (
            StageState::InProgress,
            "The execution transaction has been submitted and is awaiting confirmation.",
        )
    } else {
        (
            StageState::Pending,
            "No execution transaction has been submitted.",
        )
    };

    let transfers: Vec<Transfer> = payouts.into_iter().map(build_transfer).collect();
    let count = |state| transfers.iter().filter(|t| t.state == state).count();
    let confirmed = count(TransferState::Confirmed);
    let failed = count(TransferState::Failed);
    let (transfer_state, transfer_detail) = if transfers.is_empty() {
        if cancelled {
            (StageState::Skipped, "The plan was cancelled.".to_string())
        } else {
            (
                StageState::Pending,
                "No transfers have been created.".to_string(),
            )
        }
    } else if failed > 0 {
        (
            StageState::Failed,
            format!(
                "{} failed; {confirmed} of {} confirmed.",
                plural(failed, "transfer"),
                transfers.len()
            ),
        )
    } else if confirmed == transfers.len() {
        (
            StageState::Completed,
            format!("{} confirmed.", plural(confirmed, "transfer")),
        )
    } else {
        (
            StageState::InProgress,
            format!(
                "{confirmed} of {} confirmed.",
                plural(transfers.len(), "transfer")
            ),
        )
    };

    let overall = if execution_state == StageState::Failed || transfer_state == StageState::Failed {
        "failed"
    } else if transfer_state == StageState::Completed {
        "completed"
    } else if cancelled {
        "cancelled"
    } else if submitted {
        "in_progress"
    } else {
        "monitoring"
    };

    ExecutionStatus {
        plan_id: plan.id,
        overall,
        stages: vec![
            Stage {
                id: "trigger_evaluation",
                label: "Trigger evaluation",
                state: trigger_state,
                detail: trigger_detail.to_string(),
            },
            Stage {
                id: "grace_period",
                label: "Grace period",
                state: grace_state,
                detail: grace_detail.to_string(),
            },
            Stage {
                id: "approvals",
                label: "Approvals",
                state: approval_state,
                detail: approval_detail,
            },
            Stage {
                id: "execution",
                label: "Execution transaction",
                state: execution_state,
                detail: execution_detail.to_string(),
            },
            Stage {
                id: "transfers",
                label: "Asset transfers",
                state: transfer_state,
                detail: transfer_detail,
            },
        ],
        grace_period: GracePeriod {
            duration_seconds: plan.grace_period_seconds,
            ends_at: deadline,
            remaining_seconds,
        },
        approvals: Approvals {
            guardians: GuardianApprovals {
                collected: signatures,
                required: threshold,
                outstanding,
            },
            emergency_requests,
        },
        assets: vec![EligibleAsset {
            token_address: plan.token_address,
            amount: plan.amount.normalize().to_string(),
            accrued_yield: plan.accrued_yield.normalize().to_string(),
            outstanding_loaned: plan.outstanding_loaned.to_string(),
            eligible: triggered && !cancelled,
        }],
        transaction: ExecutionTransaction {
            hash,
            confirmed: execution_confirmed,
            attempts: plan.trigger_attempts,
            started_at: plan.trigger_started_at,
            failure,
        },
        transfers,
        generated_at: now,
        plan_status: plan.status,
    }
}

async fn load_status(
    db: &sqlx::PgPool,
    plan_id: Uuid,
) -> Result<Option<ExecutionStatus>, sqlx::Error> {
    // One snapshot, so a payout landing between queries cannot produce a
    // response whose stages contradict each other.
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;

    let plan = sqlx::query_as::<_, PlanState>(
        r#"
        SELECT p.id, p.token_address, p.amount, p.accrued_yield, p.grace_period_seconds,
               p.last_ping, p.is_active, p.is_paused, p.status, p.trigger_tx_hash,
               p.trigger_attempts, p.trigger_started_at, p.last_trigger_error,
               COALESCE(l.outstanding_loaned, 0) AS outstanding_loaned
        FROM plans p
        LEFT JOIN plan_loan_lifecycle l ON l.plan_id = p.id
        WHERE p.id = $1
        "#,
    )
    .bind(plan_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(plan) = plan else {
        return Ok(None);
    };

    let signatures: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM guardian_signatures WHERE plan_id = $1")
            .bind(plan_id)
            .fetch_one(&mut *tx)
            .await?;

    let emergency = sqlx::query_as::<_, EmergencyRow>(
        r#"
        SELECT id, approvals_count, threshold_required, created_at
        FROM emergency_requests
        WHERE plan_id = $1 AND status = 'PENDING'
        ORDER BY created_at ASC, id ASC
        "#,
    )
    .bind(plan_id)
    .fetch_all(&mut *tx)
    .await?;

    let payouts = sqlx::query_as::<_, TransferRow>(
        r#"
        SELECT id, beneficiary_address, amount::text AS amount,
               payout_type::text AS payout_type, status::text AS status,
               transaction_reference, confirmed_at, failure_reason, created_at
        FROM payouts
        WHERE plan_id = $1
        ORDER BY created_at ASC, id ASC
        "#,
    )
    .bind(plan_id)
    .fetch_all(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(Some(build_status(
        plan,
        signatures,
        i64::from(guardian_unlock_threshold()),
        emergency,
        payouts,
        Utc::now(),
    )))
}

/// GET /api/plans/{id}/execution-status
pub async fn get_execution_status(
    State(state): State<Arc<AppState>>,
    Path(plan_id): Path<Uuid>,
) -> Response {
    match load_status(&state.db_pool, plan_id).await {
        Ok(Some(status)) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": status })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Plan not found" })),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(plan_id = %plan_id, error = %e, "Failed to load execution status");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Failed to load execution status" })),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "aaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbccccccccccccccccdddddddddddddddd";

    fn plan(status: &str) -> PlanState {
        PlanState {
            id: Uuid::nil(),
            token_address: "TOKEN".into(),
            amount: Decimal::from(1000),
            accrued_yield: Decimal::ZERO,
            grace_period_seconds: 60,
            last_ping: Utc::now().timestamp() - 120,
            is_active: true,
            is_paused: false,
            status: status.into(),
            trigger_tx_hash: None,
            trigger_attempts: 0,
            trigger_started_at: None,
            last_trigger_error: None,
            outstanding_loaned: 0,
        }
    }

    fn payout(status: &str) -> TransferRow {
        TransferRow {
            id: Uuid::nil(),
            beneficiary_address: "GBENEFICIARY".into(),
            amount: "1000".into(),
            payout_type: "crypto".into(),
            status: status.into(),
            transaction_reference: None,
            confirmed_at: None,
            failure_reason: None,
            created_at: Utc::now(),
        }
    }

    fn confirmed_payout() -> TransferRow {
        TransferRow {
            transaction_reference: Some(HASH.into()),
            confirmed_at: Some(Utc::now()),
            ..payout("completed")
        }
    }

    fn build(plan: PlanState, payouts: Vec<TransferRow>) -> ExecutionStatus {
        build_status(plan, 0, 2, Vec::new(), payouts, Utc::now())
    }

    fn state(status: &ExecutionStatus, id: &str) -> StageState {
        status.stages.iter().find(|s| s.id == id).unwrap().state
    }

    #[test]
    fn active_plan_is_monitoring_until_the_deadline() {
        let status = build(
            PlanState {
                last_ping: Utc::now().timestamp(),
                ..plan("ACTIVE")
            },
            vec![],
        );
        assert_eq!(status.overall, "monitoring");
        assert_eq!(state(&status, "grace_period"), StageState::InProgress);
        assert_eq!(state(&status, "approvals"), StageState::Pending);
        assert_eq!(state(&status, "execution"), StageState::Pending);
        assert!(status.grace_period.remaining_seconds > 0);
        assert!(!status.assets[0].eligible);
    }

    #[test]
    fn paid_out_plan_is_not_complete_while_transfers_are_unconfirmed() {
        for status_text in ["pending", "processing", "completed"] {
            let status = build(
                PlanState {
                    is_active: false,
                    ..plan("PAID_OUT")
                },
                vec![confirmed_payout(), payout(status_text)],
            );
            assert_eq!(status.overall, "in_progress", "{status_text}");
            assert_eq!(state(&status, "transfers"), StageState::InProgress);
        }
    }

    #[test]
    fn completed_payout_needs_both_reference_and_confirmation_time() {
        let mut no_time = confirmed_payout();
        no_time.confirmed_at = None;
        let mut blank_reference = confirmed_payout();
        blank_reference.transaction_reference = Some("  ".into());

        for row in [no_time, blank_reference] {
            assert_eq!(
                build_transfer(row).state,
                TransferState::AwaitingConfirmation
            );
        }
        assert_eq!(
            build_transfer(confirmed_payout()).state,
            TransferState::Confirmed
        );
    }

    #[test]
    fn all_confirmed_transfers_complete_the_execution() {
        let status = build(plan("CLAIMABLE"), vec![confirmed_payout()]);
        assert_eq!(status.overall, "completed");
    }

    #[test]
    fn payout_reset_of_last_ping_does_not_restart_the_grace_period() {
        let status = build(
            PlanState {
                last_ping: Utc::now().timestamp(),
                is_active: false,
                ..plan("PAID_OUT")
            },
            vec![],
        );
        assert_eq!(state(&status, "grace_period"), StageState::Completed);
        assert_eq!(status.grace_period.ends_at, None);
    }

    #[test]
    fn triggered_without_a_hash_is_not_confirmed_execution() {
        let status = build(plan("TRIGGERED"), vec![]);
        assert_eq!(state(&status, "execution"), StageState::InProgress);
        assert!(!status.transaction.confirmed);
    }

    #[test]
    fn failed_transfer_explains_what_to_do_without_leaking_the_raw_reason() {
        let status = build(
            plan("CLAIMABLE"),
            vec![TransferRow {
                failure_reason: Some("op_no_trust at internal-host:8000".into()),
                ..payout("failed")
            }],
        );
        assert_eq!(status.overall, "failed");
        assert_eq!(
            status.transfers[0].failure.as_ref().unwrap().code,
            "missing_trustline"
        );
        assert!(!serde_json::to_string(&status)
            .unwrap()
            .contains("internal-host"));
    }

    #[test]
    fn trigger_failure_retry_depends_on_who_can_retry_it() {
        let with_error = |status: &str, last_ping: i64| {
            build(
                PlanState {
                    last_ping,
                    last_trigger_error: Some("failed to reach the Stellar network: x".into()),
                    ..plan(status)
                },
                vec![],
            )
            .transaction
            .failure
            .unwrap()
            .retry
        };
        let now = Utc::now().timestamp();
        assert_eq!(with_error("ACTIVE", now - 120), RetryMode::Automatic);
        assert_eq!(with_error("ACTIVE", now), RetryMode::Manual);
        assert_eq!(with_error("TRIGGER_FAILED", now - 120), RetryMode::Support);
    }

    #[test]
    fn timed_out_trigger_keeps_its_reference_but_is_unconfirmed() {
        let status = build(
            PlanState {
                last_trigger_error: Some(format!(
                    "timed out waiting for transaction {HASH} to be included in a ledger"
                )),
                ..plan("TRIGGER_FAILED")
            },
            vec![],
        );
        assert_eq!(status.transaction.hash.as_deref(), Some(HASH));
        assert!(!status.transaction.confirmed);
        assert_eq!(state(&status, "execution"), StageState::Failed);
    }

    #[test]
    fn cancelled_plan_skips_every_stage() {
        let status = build(
            PlanState {
                is_active: false,
                ..plan("DEACTIVATED")
            },
            vec![],
        );
        assert_eq!(status.overall, "cancelled");
        assert!(status.stages.iter().all(|s| s.state == StageState::Skipped));
    }
}
