//! Service layer boundaries for Business Succession.
//!
//! Each service owns a single bounded context and coordinates PostgreSQL state
//! with transactional outbox events and the Soroban boundary:
//!
//! - [`BusinessProfileService`]: multi-business profile lookup and overview aggregation.
//! - [`AssetCoordinationService`]: asset counts and plan eligibility checks (delegating CRUD to `crate::business_assets`).
//! - [`SuccessorService`]: normalized successor storage and 10,000-bps invariant enforcement.
//! - [`SuccessionPlanService`]: multi-plan queries and validated lifecycle state transitions.
//! - [`ApprovalService`]: multi-party approval decisions and quorum calculation.
//! - [`ExecutionTrackingService`]: idempotent Soroban transaction ledger coordination.
//! - [`BusinessSuccessionService`]: top-level facade composed by Axum route handlers.

use crate::business_succession::domain::{
    validate_successor_allocations, ApprovalDecision, ApprovalQuorum, ApprovalRecord, ApproverRole,
    BusinessSuccessionOverview, BusinessSuccessionPlan, DomainError, PlanWithTransitions,
    SuccessionPlanStatus, SuccessorAllocation, SuccessorRecord,
};
use crate::business_succession::events::{record_event_in_tx, DomainEvent, DomainEventType};
use crate::business_succession::soroban::{
    derive_idempotency_key, SorobanOperation, StellarSorobanAdapter, SuccessionTransactionRecord,
    TxLifecycleStatus,
};
use crate::stellar_submit::StellarSubmitClient;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("{0}")]
    Domain(#[from] DomainError),
    #[error("resource not found: {0}")]
    NotFound(&'static str),
    #[error("precondition failed: {0}")]
    Conflict(String),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

impl ServiceError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::Domain(DomainError::InvalidTransition { .. }) => StatusCode::CONFLICT,
            Self::Domain(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Database(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for ServiceError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let message = match &self {
            Self::Database(_) => "An internal database error occurred".to_string(),
            other => other.to_string(),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

// ── Business Profile Service ─────────────────────────────────────────────────

#[derive(Clone)]
pub struct BusinessProfileService {
    pool: PgPool,
}

impl BusinessProfileService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn repository(&self) -> crate::business_succession::profiles::BusinessProfileRepository {
        crate::business_succession::profiles::BusinessProfileRepository::new(self.pool.clone())
    }

    pub async fn fetch_summary(&self, business_id: Uuid) -> Result<(String, String), ServiceError> {
        let row = sqlx::query_as::<_, (String, String)>(
            "SELECT name, status FROM businesses WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(business_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(ServiceError::NotFound("business not found"))?;
        Ok(row)
    }
}

// ── Asset Coordination Service ───────────────────────────────────────────────

#[derive(Clone)]
pub struct AssetCoordinationService {
    pool: PgPool,
}

impl AssetCoordinationService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn count_active_assets(&self, business_id: Uuid) -> Result<i64, ServiceError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM business_assets WHERE business_id = $1 AND removed_at IS NULL",
        )
        .bind(business_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }
}

// ── Successor Service ────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct SuccessorService {
    pool: PgPool,
}

impl SuccessorService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn list_for_plan(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
    ) -> Result<Vec<SuccessorRecord>, ServiceError> {
        let rows = sqlx::query_as::<_, SuccessorRecord>(
            "SELECT id, business_id, plan_id, name, email, wallet_address,
                    allocation_bps, kyc_status, created_at, updated_at
             FROM business_succession_successors
             WHERE business_id = $1 AND plan_id = $2
             ORDER BY allocation_bps DESC, email ASC",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn replace_for_plan(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        successors: &[SuccessorAllocation],
    ) -> Result<Vec<SuccessorRecord>, ServiceError> {
        validate_successor_allocations(successors)?;

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "DELETE FROM business_succession_successors WHERE business_id = $1 AND plan_id = $2",
        )
        .bind(business_id)
        .bind(plan_id)
        .execute(&mut *tx)
        .await?;

        let mut inserted = Vec::with_capacity(successors.len());
        for item in successors {
            let row = sqlx::query_as::<_, SuccessorRecord>(
                "INSERT INTO business_succession_successors
                    (business_id, plan_id, name, email, wallet_address, allocation_bps)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 RETURNING id, business_id, plan_id, name, email, wallet_address,
                           allocation_bps, kyc_status, created_at, updated_at",
            )
            .bind(business_id)
            .bind(plan_id)
            .bind(item.name.trim())
            .bind(item.email.trim().to_ascii_lowercase())
            .bind(item.wallet_address.as_deref())
            .bind(item.allocation_bps as i32)
            .fetch_one(&mut *tx)
            .await?;
            inserted.push(row);
        }

        tx.commit().await?;
        Ok(inserted)
    }
}

// ── Approval Service ─────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct ApprovalService {
    pool: PgPool,
}

impl ApprovalService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn list_for_plan(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
    ) -> Result<Vec<ApprovalRecord>, ServiceError> {
        let rows = sqlx::query_as::<_, ApprovalRecord>(
            "SELECT id, business_id, plan_id, approver_wallet, approver_role,
                    decision, reason, signature_digest, decided_at, created_at
             FROM business_succession_approvals
             WHERE business_id = $1 AND plan_id = $2
             ORDER BY created_at ASC",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn count_pending_for_business(&self, business_id: Uuid) -> Result<i64, ServiceError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM business_succession_approvals
             WHERE business_id = $1 AND decision = 'pending'",
        )
        .bind(business_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }

    pub async fn evaluate_quorum(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        required: u32,
    ) -> Result<ApprovalQuorum, ServiceError> {
        let decisions = sqlx::query_scalar::<_, ApprovalDecision>(
            "SELECT decision FROM business_succession_approvals
             WHERE business_id = $1 AND plan_id = $2",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(ApprovalQuorum::new(required, &decisions)?)
    }

    pub async fn record_decision(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        approver_wallet: &str,
        approver_role: ApproverRole,
        decision: ApprovalDecision,
        reason: Option<&str>,
    ) -> Result<(ApprovalRecord, ApprovalQuorum), ServiceError> {
        let mut tx = self.pool.begin().await?;

        let required: i32 = sqlx::query_scalar(
            "SELECT required_approvals FROM business_succession_plans
             WHERE id = $1 AND business_id = $2",
        )
        .bind(plan_id)
        .bind(business_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound("business succession plan not found"))?;

        let record = sqlx::query_as::<_, ApprovalRecord>(
            "INSERT INTO business_succession_approvals
                (business_id, plan_id, approver_wallet, approver_role, decision, reason, decided_at)
             VALUES ($1, $2, $3, $4, $5, $6, NOW())
             ON CONFLICT (plan_id, approver_wallet) DO UPDATE
                SET approver_role = EXCLUDED.approver_role,
                    decision = EXCLUDED.decision,
                    reason = EXCLUDED.reason,
                    decided_at = NOW()
             RETURNING id, business_id, plan_id, approver_wallet, approver_role,
                       decision, reason, signature_digest, decided_at, created_at",
        )
        .bind(business_id)
        .bind(plan_id)
        .bind(approver_wallet)
        .bind(approver_role)
        .bind(decision)
        .bind(reason)
        .fetch_one(&mut *tx)
        .await?;

        let event = DomainEvent::new(
            business_id,
            "business_succession_plan",
            plan_id,
            DomainEventType::ApprovalRecorded,
            approver_wallet,
            json!({
                "approval_id": record.id,
                "approver_role": approver_role.as_str(),
                "decision": decision.as_str(),
                "reason": reason,
            }),
        );
        record_event_in_tx(&mut tx, &event).await?;

        let decisions = sqlx::query_scalar::<_, ApprovalDecision>(
            "SELECT decision FROM business_succession_approvals
             WHERE business_id = $1 AND plan_id = $2",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&mut *tx)
        .await?;

        let quorum = ApprovalQuorum::new(required.max(1) as u32, &decisions)?;
        if quorum.is_satisfied() {
            let quorum_event = DomainEvent::new(
                business_id,
                "business_succession_plan",
                plan_id,
                DomainEventType::ApprovalQuorumReached,
                approver_wallet,
                json!({
                    "required": quorum.required,
                    "approved": quorum.approved,
                }),
            );
            record_event_in_tx(&mut tx, &quorum_event).await?;
        }

        tx.commit().await?;
        Ok((record, quorum))
    }
}

// ── Execution Tracking Service ───────────────────────────────────────────────

#[derive(Clone)]
pub struct ExecutionTrackingService {
    pool: PgPool,
    soroban: StellarSorobanAdapter,
}

impl ExecutionTrackingService {
    pub fn new(pool: PgPool, stellar_submit: StellarSubmitClient) -> Self {
        Self {
            pool,
            soroban: StellarSorobanAdapter::new(stellar_submit),
        }
    }

    pub fn soroban(&self) -> &StellarSorobanAdapter {
        &self.soroban
    }

    pub async fn count_in_flight_for_business(
        &self,
        business_id: Uuid,
    ) -> Result<i64, ServiceError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM business_succession_transactions
             WHERE business_id = $1
               AND status IN ('prepared', 'simulated', 'submitted', 'timed_out')",
        )
        .bind(business_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }

    pub async fn record_prepared_transaction(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        operation: SorobanOperation,
        nonce: &str,
        actor_wallet: &str,
    ) -> Result<SuccessionTransactionRecord, ServiceError> {
        let idempotency_key = derive_idempotency_key(business_id, plan_id, operation, nonce);
        let mut tx = self.pool.begin().await?;

        let record = sqlx::query_as::<_, SuccessionTransactionRecord>(
            "INSERT INTO business_succession_transactions
                (business_id, plan_id, idempotency_key, operation, status)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (idempotency_key) DO UPDATE
                SET updated_at = NOW()
             RETURNING id, business_id, plan_id, idempotency_key, operation,
                       contract_id, tx_hash, status, attempts, last_error,
                       submitted_at, confirmed_at, created_at, updated_at",
        )
        .bind(business_id)
        .bind(plan_id)
        .bind(&idempotency_key)
        .bind(operation)
        .bind(TxLifecycleStatus::Prepared)
        .fetch_one(&mut *tx)
        .await?;

        let event = DomainEvent::new(
            business_id,
            "business_succession_transaction",
            record.id,
            DomainEventType::ContractTxPrepared,
            actor_wallet,
            json!({
                "plan_id": plan_id,
                "operation": operation.as_str(),
                "idempotency_key": idempotency_key,
            }),
        )
        .with_idempotency_key(record.idempotency_key.clone());

        record_event_in_tx(&mut tx, &event).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Lists all transactions for a succession plan, ordered by created_at DESC.
    pub async fn list_transactions_for_plan(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
    ) -> Result<Vec<SuccessionTransactionRecord>, ServiceError> {
        let transactions = sqlx::query_as::<_, SuccessionTransactionRecord>(
            r#"
            SELECT id, business_id, plan_id, idempotency_key,
                   operation as "operation: SorobanOperation",
                   contract_id, tx_hash,
                   status as "status: TxLifecycleStatus",
                   attempts, last_error, submitted_at, confirmed_at,
                   created_at, updated_at
            FROM business_succession_transactions
            WHERE business_id = $1 AND plan_id = $2
            ORDER BY created_at DESC
            "#,
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(transactions)
    }

    /// Lists all transactions for a business, ordered by created_at DESC.
    pub async fn list_transactions_for_business(
        &self,
        business_id: Uuid,
        limit: Option<i64>,
    ) -> Result<Vec<SuccessionTransactionRecord>, ServiceError> {
        let limit = limit.unwrap_or(100).min(1000); // Max 1000 records

        let transactions = sqlx::query_as::<_, SuccessionTransactionRecord>(
            r#"
            SELECT id, business_id, plan_id, idempotency_key,
                   operation as "operation: SorobanOperation",
                   contract_id, tx_hash,
                   status as "status: TxLifecycleStatus",
                   attempts, last_error, submitted_at, confirmed_at,
                   created_at, updated_at
            FROM business_succession_transactions
            WHERE business_id = $1
            ORDER BY created_at DESC
            LIMIT $2
            "#,
        )
        .bind(business_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        Ok(transactions)
    }

    /// Gets a single transaction by ID with business authorization check.
    pub async fn get_transaction(
        &self,
        business_id: Uuid,
        transaction_id: Uuid,
    ) -> Result<SuccessionTransactionRecord, ServiceError> {
        let transaction = sqlx::query_as::<_, SuccessionTransactionRecord>(
            r#"
            SELECT id, business_id, plan_id, idempotency_key,
                   operation as "operation: SorobanOperation",
                   contract_id, tx_hash,
                   status as "status: TxLifecycleStatus",
                   attempts, last_error, submitted_at, confirmed_at,
                   created_at, updated_at
            FROM business_succession_transactions
            WHERE id = $1 AND business_id = $2
            "#,
        )
        .bind(transaction_id)
        .bind(business_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(ServiceError::NotFound("transaction not found"))?;

        Ok(transaction)
    }

    /// Lists transactions needing reconciliation (submitted, timed_out, or old prepared/simulated).
    /// Used by background reconciliation worker.
    pub async fn list_pending_transactions(
        &self,
        max_age_minutes: i32,
        limit: i64,
    ) -> Result<Vec<SuccessionTransactionRecord>, ServiceError> {
        let transactions = sqlx::query_as::<_, SuccessionTransactionRecord>(
            r#"
            SELECT id, business_id, plan_id, idempotency_key,
                   operation as "operation: SorobanOperation",
                   contract_id, tx_hash,
                   status as "status: TxLifecycleStatus",
                   attempts, last_error, submitted_at, confirmed_at,
                   created_at, updated_at
            FROM business_succession_transactions
            WHERE status IN ('submitted', 'timed_out')
               OR (status IN ('prepared', 'simulated') AND updated_at < NOW() - INTERVAL '1 minute' * $1)
            ORDER BY updated_at ASC
            LIMIT $2
            FOR UPDATE SKIP LOCKED
            "#,
        )
        .bind(max_age_minutes)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        Ok(transactions)
    }

    /// Reconciles transaction status by polling Stellar RPC.
    /// Returns updated transaction record if status changed.
    pub async fn reconcile_transaction_status(
        &self,
        transaction_id: Uuid,
    ) -> Result<SuccessionTransactionRecord, ServiceError> {
        let record = sqlx::query_as::<_, SuccessionTransactionRecord>(
            r#"
            SELECT id, business_id, plan_id, idempotency_key,
                   operation as "operation: SorobanOperation",
                   contract_id, tx_hash,
                   status as "status: TxLifecycleStatus",
                   attempts, last_error, submitted_at, confirmed_at,
                   created_at, updated_at
            FROM business_succession_transactions
            WHERE id = $1
            "#,
        )
        .bind(transaction_id)
        .fetch_one(&self.pool)
        .await?;

        // Only reconcile transactions that have a tx_hash
        let tx_hash = match record.tx_hash.as_ref() {
            Some(hash) => hash,
            None => {
                // No tx_hash yet, cannot reconcile
                return Ok(record);
            }
        };

        // Poll Stellar RPC for transaction status
        match self.soroban.poll_transaction_status(tx_hash).await {
            Ok(confirmed) if confirmed => {
                // Transaction confirmed on-chain
                sqlx::query!(
                    r#"
                    UPDATE business_succession_transactions
                    SET status = $2,
                        confirmed_at = NOW(),
                        updated_at = NOW()
                    WHERE id = $1 AND status != 'confirmed'
                    "#,
                    transaction_id,
                    TxLifecycleStatus::Confirmed.as_str(),
                )
                .execute(&self.pool)
                .await?;

                // Record domain event
                let mut tx_db = self.pool.begin().await?;
                let event = DomainEvent::new(
                    record.business_id,
                    "business_succession_transaction",
                    record.id,
                    DomainEventType::ContractTxConfirmed,
                    "reconciliation_worker",
                    json!({
                        "transaction_id": record.id,
                        "tx_hash": tx_hash,
                        "operation": record.operation.as_str(),
                    }),
                );
                record_event_in_tx(&mut tx_db, &event).await?;
                tx_db.commit().await?;

                // Fetch updated record
                self.get_transaction(record.business_id, transaction_id)
                    .await
            }
            Ok(false) => {
                // Still pending, check if timeout threshold exceeded
                if let Some(submitted_at) = record.submitted_at {
                    let elapsed = chrono::Utc::now() - submitted_at;
                    if elapsed.num_minutes() > 10 {
                        // Mark as timed_out after 10 minutes
                        sqlx::query!(
                            r#"
                            UPDATE business_succession_transactions
                            SET status = $2,
                                last_error = 'transaction did not confirm within timeout threshold',
                                updated_at = NOW()
                            WHERE id = $1 AND status = 'submitted'
                            "#,
                            transaction_id,
                            TxLifecycleStatus::TimedOut.as_str(),
                        )
                        .execute(&self.pool)
                        .await?;

                        return self
                            .get_transaction(record.business_id, transaction_id)
                            .await;
                    }
                }
                // Still pending, return current record
                Ok(record)
            }
            Err(e) => {
                // Network or RPC error, do not mark as failed (may recover)
                sqlx::query!(
                    r#"
                    UPDATE business_succession_transactions
                    SET last_error = $2,
                        attempts = attempts + 1,
                        updated_at = NOW()
                    WHERE id = $1
                    "#,
                    transaction_id,
                    e.to_string(),
                )
                .execute(&self.pool)
                .await?;

                Err(ServiceError::Conflict(format!(
                    "reconciliation failed: {}",
                    e
                )))
            }
        }
    }
}

// ── Succession Plan Service ──────────────────────────────────────────────────

#[derive(Clone)]
pub struct SuccessionPlanService {
    pool: PgPool,
    approvals: ApprovalService,
}

impl SuccessionPlanService {
    pub fn new(pool: PgPool) -> Self {
        Self {
            approvals: ApprovalService::new(pool.clone()),
            pool,
        }
    }

    pub async fn list_for_business(
        &self,
        business_id: Uuid,
    ) -> Result<Vec<BusinessSuccessionPlan>, ServiceError> {
        let rows = sqlx::query_as::<_, BusinessSuccessionPlan>(
            "SELECT id, business_id, owner_wallet, linked_plan_id, on_chain_plan_id,
                    required_approvals, status, configuration, created_at, updated_at
             FROM business_succession_plans
             WHERE business_id = $1
             ORDER BY created_at DESC",
        )
        .bind(business_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_plan(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
    ) -> Result<PlanWithTransitions, ServiceError> {
        let plan = sqlx::query_as::<_, BusinessSuccessionPlan>(
            "SELECT id, business_id, owner_wallet, linked_plan_id, on_chain_plan_id,
                    required_approvals, status, configuration, created_at, updated_at
             FROM business_succession_plans
             WHERE id = $1 AND business_id = $2",
        )
        .bind(plan_id)
        .bind(business_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(ServiceError::NotFound("business succession plan not found"))?;

        let quorum = self
            .approvals
            .evaluate_quorum(business_id, plan_id, plan.required_approvals.max(1) as u32)
            .await?;

        let allowed_transitions = plan.status.allowed_transitions().to_vec();
        Ok(PlanWithTransitions {
            plan,
            allowed_transitions,
            quorum,
        })
    }

    /// Transitions a business succession plan to `target_status`, enforcing the
    /// deterministic state machine and approval quorum (when activating from
    /// `PendingApproval`), and atomically records an outbox event.
    pub async fn transition_status(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        target_status: SuccessionPlanStatus,
        actor_wallet: &str,
        reason: Option<&str>,
    ) -> Result<PlanWithTransitions, ServiceError> {
        let mut tx = self.pool.begin().await?;

        let current = sqlx::query_as::<_, BusinessSuccessionPlan>(
            "SELECT id, business_id, owner_wallet, linked_plan_id, on_chain_plan_id,
                    required_approvals, status, configuration, created_at, updated_at
             FROM business_succession_plans
             WHERE id = $1 AND business_id = $2
             FOR UPDATE",
        )
        .bind(plan_id)
        .bind(business_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound("business succession plan not found"))?;

        let next = current.status.transition(target_status)?;

        // When moving from PendingApproval -> Active, verify approval quorum.
        let decisions = sqlx::query_scalar::<_, ApprovalDecision>(
            "SELECT decision FROM business_succession_approvals
             WHERE business_id = $1 AND plan_id = $2",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&mut *tx)
        .await?;
        let quorum = ApprovalQuorum::new(current.required_approvals.max(1) as u32, &decisions)?;

        if current.status == SuccessionPlanStatus::PendingApproval
            && next == SuccessionPlanStatus::Active
            && !quorum.is_satisfied()
        {
            return Err(ServiceError::Conflict(format!(
                "approval quorum not met: {}/{} approved, {} rejected",
                quorum.approved, quorum.required, quorum.rejected
            )));
        }

        let updated = sqlx::query_as::<_, BusinessSuccessionPlan>(
            "UPDATE business_succession_plans
             SET status = $1, updated_at = NOW()
             WHERE id = $2 AND business_id = $3
             RETURNING id, business_id, owner_wallet, linked_plan_id, on_chain_plan_id,
                       required_approvals, status, configuration, created_at, updated_at",
        )
        .bind(next)
        .bind(plan_id)
        .bind(business_id)
        .fetch_one(&mut *tx)
        .await?;

        let event_type = if next == SuccessionPlanStatus::Cancelled {
            DomainEventType::PlanCancelled
        } else {
            DomainEventType::PlanStateTransitioned
        };

        let event = DomainEvent::new(
            business_id,
            "business_succession_plan",
            plan_id,
            event_type,
            actor_wallet,
            json!({
                "from": current.status.as_str(),
                "to": next.as_str(),
                "reason": reason,
            }),
        );
        record_event_in_tx(&mut tx, &event).await?;

        tx.commit().await?;

        let allowed_transitions = updated.status.allowed_transitions().to_vec();
        Ok(PlanWithTransitions {
            plan: updated,
            allowed_transitions,
            quorum,
        })
    }
}

// ── Top-Level Coordinator Facade ─────────────────────────────────────────────

#[derive(Clone)]
pub struct BusinessSuccessionService {
    pub profiles: BusinessProfileService,
    pub assets: AssetCoordinationService,
    pub successors: SuccessorService,
    pub plans: SuccessionPlanService,
    pub approvals: ApprovalService,
    pub execution: ExecutionTrackingService,
    pub receipts: crate::business_succession::receipts::TransferReceiptService,
}

impl BusinessSuccessionService {
    pub fn new(pool: PgPool, stellar_submit: StellarSubmitClient) -> Self {
        Self {
            profiles: BusinessProfileService::new(pool.clone()),
            assets: AssetCoordinationService::new(pool.clone()),
            successors: SuccessorService::new(pool.clone()),
            plans: SuccessionPlanService::new(pool.clone()),
            approvals: ApprovalService::new(pool.clone()),
            execution: ExecutionTrackingService::new(pool.clone(), stellar_submit),
            receipts: crate::business_succession::receipts::TransferReceiptService::new(pool),
        }
    }

    pub async fn get_overview(
        &self,
        business_id: Uuid,
    ) -> Result<BusinessSuccessionOverview, ServiceError> {
        let (business_name, business_status) = self.profiles.fetch_summary(business_id).await?;
        let active_assets_count = self.assets.count_active_assets(business_id).await?;
        let plans = self.plans.list_for_business(business_id).await?;
        let pending_approvals_count = self
            .approvals
            .count_pending_for_business(business_id)
            .await?;
        let in_flight_transactions_count = self
            .execution
            .count_in_flight_for_business(business_id)
            .await?;

        Ok(BusinessSuccessionOverview {
            business_id,
            business_name,
            business_status,
            active_assets_count,
            plans,
            pending_approvals_count,
            in_flight_transactions_count,
        })
    }
}
