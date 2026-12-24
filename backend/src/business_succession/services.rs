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
    validate_successor_allocations, ApprovalDecision, ApprovalQuorum, ApprovalRecord,
    ApprovalRequestRecord, BusinessSuccessionGuardian, BusinessSuccessionOverview,
    BusinessSuccessionPlan, DomainError, PlanWithTransitions, ProofOfLifeRecord,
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
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

const MIN_APPROVAL_TTL_SECONDS: i64 = 3_600;
const MAX_APPROVAL_TTL_SECONDS: i64 = 2_592_000;

#[derive(Debug, Clone)]
pub struct GuardianInput {
    pub wallet_address: String,
    pub name: String,
    pub email: String,
    pub phone: Option<String>,
    pub responsibility: String,
}

fn validate_guardian(input: &GuardianInput) -> Result<(), ServiceError> {
    let email = input.email.trim();
    let Some((local, domain)) = email.split_once('@') else {
        return Err(ServiceError::Conflict(
            "guardian email is invalid".to_string(),
        ));
    };
    if input.wallet_address.trim().is_empty()
        || input.name.trim().is_empty()
        || input.name.chars().count() > 160
        || local.is_empty()
        || !domain.contains('.')
        || domain.split('.').any(str::is_empty)
        || email.chars().any(char::is_whitespace)
        || input.responsibility.trim().is_empty()
        || input.responsibility.chars().count() > 500
    {
        return Err(ServiceError::Conflict(
            "guardian wallet, name, valid email, and responsibility are required".to_string(),
        ));
    }
    if input
        .phone
        .as_ref()
        .is_some_and(|phone| phone.chars().count() > 40)
    {
        return Err(ServiceError::Conflict(
            "guardian phone must not exceed 40 characters".to_string(),
        ));
    }
    Ok(())
}

async fn ensure_guardians_editable(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    business_id: Uuid,
    plan_id: Uuid,
) -> Result<String, ServiceError> {
    let status: String = sqlx::query_scalar(
        "SELECT status FROM business_succession_plans
         WHERE business_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(business_id)
    .bind(plan_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(ServiceError::NotFound("business succession plan not found"))?;
    if !matches!(status.as_str(), "draft" | "submitted" | "paused") {
        return Err(ServiceError::Conflict(
            "guardians can only be changed before activation or while the plan is paused"
                .to_string(),
        ));
    }
    Ok(status)
}

async fn record_guardian_history(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    business_id: Uuid,
    plan_id: Uuid,
    guardian_id: Option<Uuid>,
    actor_wallet: &str,
    action: &str,
    details: serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO business_succession_guardian_history
            (business_id, plan_id, guardian_id, actor_wallet, action, details)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(business_id)
    .bind(plan_id)
    .bind(guardian_id)
    .bind(actor_wallet)
    .bind(action)
    .bind(details)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Clone)]
pub struct GuardianService {
    pool: PgPool,
}

impl GuardianService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn list_for_plan(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
    ) -> Result<Vec<BusinessSuccessionGuardian>, ServiceError> {
        let rows = sqlx::query_as::<_, BusinessSuccessionGuardian>(
            "SELECT id, business_id, plan_id, wallet_address, name, email, phone,
                    responsibility, invitation_status, invited_at, accepted_at,
                    created_at, updated_at
             FROM business_succession_guardians
             WHERE business_id = $1 AND plan_id = $2
             ORDER BY created_at, id",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn add(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        actor_wallet: &str,
        input: &GuardianInput,
    ) -> Result<BusinessSuccessionGuardian, ServiceError> {
        validate_guardian(input)?;
        let mut tx = self.pool.begin().await?;
        ensure_guardians_editable(&mut tx, business_id, plan_id).await?;
        let duplicate: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM business_succession_guardians
                WHERE plan_id = $1 AND lower(wallet_address) = lower($2)
                  AND invitation_status <> 'revoked'
             )",
        )
        .bind(plan_id)
        .bind(input.wallet_address.trim())
        .fetch_one(&mut *tx)
        .await?;
        if duplicate {
            return Err(ServiceError::Conflict(
                "guardian is already assigned to this plan".to_string(),
            ));
        }
        let guardian = sqlx::query_as::<_, BusinessSuccessionGuardian>(
            "INSERT INTO business_succession_guardians
                (business_id, plan_id, wallet_address, name, email, phone, responsibility)
             VALUES ($1, $2, $3, $4, lower($5), $6, $7)
             RETURNING id, business_id, plan_id, wallet_address, name, email, phone,
                       responsibility, invitation_status, invited_at, accepted_at,
                       created_at, updated_at",
        )
        .bind(business_id)
        .bind(plan_id)
        .bind(input.wallet_address.trim())
        .bind(input.name.trim())
        .bind(input.email.trim())
        .bind(input.phone.as_deref().map(str::trim))
        .bind(input.responsibility.trim())
        .fetch_one(&mut *tx)
        .await?;
        record_guardian_history(
            &mut tx,
            business_id,
            plan_id,
            Some(guardian.id),
            actor_wallet,
            "added",
            json!({"invitation_status": "pending"}),
        )
        .await?;
        let event = DomainEvent::new(
            business_id,
            "business_succession_guardian",
            guardian.id,
            DomainEventType::GuardianAdded,
            actor_wallet,
            json!({"plan_id": plan_id, "wallet_address": guardian.wallet_address}),
        );
        record_event_in_tx(&mut tx, &event).await?;
        tx.commit().await?;
        Ok(guardian)
    }

    pub async fn update(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        guardian_id: Uuid,
        actor_wallet: &str,
        input: &GuardianInput,
    ) -> Result<BusinessSuccessionGuardian, ServiceError> {
        validate_guardian(input)?;
        let mut tx = self.pool.begin().await?;
        ensure_guardians_editable(&mut tx, business_id, plan_id).await?;
        let duplicate: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM business_succession_guardians
                WHERE plan_id = $1 AND id <> $2
                  AND lower(wallet_address) = lower($3)
                  AND invitation_status <> 'revoked'
             )",
        )
        .bind(plan_id)
        .bind(guardian_id)
        .bind(input.wallet_address.trim())
        .fetch_one(&mut *tx)
        .await?;
        if duplicate {
            return Err(ServiceError::Conflict(
                "guardian is already assigned to this plan".to_string(),
            ));
        }
        let guardian = sqlx::query_as::<_, BusinessSuccessionGuardian>(
            "UPDATE business_succession_guardians
             SET wallet_address = $1, name = $2, email = lower($3), phone = $4,
                 responsibility = $5, updated_at = NOW()
             WHERE id = $6 AND business_id = $7 AND plan_id = $8
               AND invitation_status <> 'revoked'
             RETURNING id, business_id, plan_id, wallet_address, name, email, phone,
                       responsibility, invitation_status, invited_at, accepted_at,
                       created_at, updated_at",
        )
        .bind(input.wallet_address.trim())
        .bind(input.name.trim())
        .bind(input.email.trim())
        .bind(input.phone.as_deref().map(str::trim))
        .bind(input.responsibility.trim())
        .bind(guardian_id)
        .bind(business_id)
        .bind(plan_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound("guardian not found"))?;
        record_guardian_history(
            &mut tx,
            business_id,
            plan_id,
            Some(guardian_id),
            actor_wallet,
            "updated",
            json!({"wallet_address": guardian.wallet_address}),
        )
        .await?;
        let event = DomainEvent::new(
            business_id,
            "business_succession_guardian",
            guardian.id,
            DomainEventType::GuardianUpdated,
            actor_wallet,
            json!({"plan_id": plan_id}),
        );
        record_event_in_tx(&mut tx, &event).await?;
        tx.commit().await?;
        Ok(guardian)
    }

    pub async fn remove(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        guardian_id: Uuid,
        actor_wallet: &str,
    ) -> Result<(), ServiceError> {
        let mut tx = self.pool.begin().await?;
        ensure_guardians_editable(&mut tx, business_id, plan_id).await?;
        let result = sqlx::query(
            "UPDATE business_succession_guardians
             SET invitation_status = 'revoked', updated_at = NOW()
             WHERE id = $1 AND business_id = $2 AND plan_id = $3
               AND invitation_status <> 'revoked'",
        )
        .bind(guardian_id)
        .bind(business_id)
        .bind(plan_id)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() == 0 {
            return Err(ServiceError::NotFound("guardian not found"));
        }
        record_guardian_history(
            &mut tx,
            business_id,
            plan_id,
            Some(guardian_id),
            actor_wallet,
            "removed",
            json!({}),
        )
        .await?;
        let event = DomainEvent::new(
            business_id,
            "business_succession_guardian",
            guardian_id,
            DomainEventType::GuardianRemoved,
            actor_wallet,
            json!({"plan_id": plan_id}),
        );
        record_event_in_tx(&mut tx, &event).await?;
        tx.commit().await?;
        Ok(())
    }
}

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

#[derive(Clone)]
pub struct ProofOfLifeService {
    pool: PgPool,
}

impl ProofOfLifeService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn list_check_ins(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
    ) -> Result<Vec<ProofOfLifeRecord>, ServiceError> {
        let rows = sqlx::query_as::<_, ProofOfLifeRecord>(
            "SELECT id, business_id, plan_id, linked_plan_id, owner_wallet,
                    event_type, source_last_ping, recorded_at
             FROM business_succession_check_ins
             WHERE business_id = $1 AND plan_id = $2
             ORDER BY recorded_at DESC, id DESC",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn link_core_plan(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        linked_plan_id: Uuid,
        owner_wallet: &str,
    ) -> Result<Uuid, ServiceError> {
        let mut tx = self.pool.begin().await?;
        let succession_plan = sqlx::query_as::<_, (String, String, Option<Uuid>)>(
            "SELECT owner_wallet, status, linked_plan_id
             FROM business_succession_plans
             WHERE business_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound("business succession plan not found"))?;
        if succession_plan.0 != owner_wallet {
            return Err(ServiceError::Conflict(
                "only the plan owner can associate proof-of-life".to_string(),
            ));
        }
        if !matches!(succession_plan.1.as_str(), "submitted" | "paused") {
            return Err(ServiceError::Conflict(
                "proof-of-life can only be associated before activation or while paused"
                    .to_string(),
            ));
        }
        let core_plan = sqlx::query_as::<_, (String, String, bool, i64)>(
            "SELECT owner_address, status, is_active, last_ping
             FROM plans WHERE id = $1 FOR UPDATE",
        )
        .bind(linked_plan_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound(
            "linked proof-of-life plan not found",
        ))?;
        if core_plan.0 != owner_wallet
            || !core_plan.2
            || !core_plan.1.eq_ignore_ascii_case("active")
        {
            return Err(ServiceError::Conflict(
                "linked plan must be active and owned by the business succession owner".to_string(),
            ));
        }
        let already_linked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM business_succession_plans
             WHERE linked_plan_id = $1 AND id <> $2)",
        )
        .bind(linked_plan_id)
        .bind(plan_id)
        .fetch_one(&mut *tx)
        .await?;
        if already_linked {
            return Err(ServiceError::Conflict(
                "proof-of-life plan is already linked to another succession plan".to_string(),
            ));
        }
        sqlx::query(
            "UPDATE business_succession_plans
             SET linked_plan_id = $1, updated_at = NOW()
             WHERE id = $2 AND business_id = $3",
        )
        .bind(linked_plan_id)
        .bind(plan_id)
        .bind(business_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO business_succession_check_ins
                (business_id, plan_id, linked_plan_id, owner_wallet, event_type, source_last_ping)
             VALUES ($1, $2, $3, $4, 'check_in', $5)
             ON CONFLICT (linked_plan_id, event_type, source_last_ping) DO NOTHING",
        )
        .bind(business_id)
        .bind(plan_id)
        .bind(linked_plan_id)
        .bind(owner_wallet)
        .bind(core_plan.3)
        .execute(&mut *tx)
        .await?;
        let event = DomainEvent::new(
            business_id,
            "business_succession_plan",
            plan_id,
            DomainEventType::ProofOfLifeRecorded,
            owner_wallet,
            json!({"linked_plan_id": linked_plan_id, "action": "linked"}),
        );
        record_event_in_tx(&mut tx, &event).await?;
        tx.commit().await?;
        Ok(linked_plan_id)
    }

    pub async fn record_check_in(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        owner_wallet: &str,
    ) -> Result<serde_json::Value, ServiceError> {
        let mut tx = self.pool.begin().await?;
        let succession_plan = sqlx::query_as::<_, (String, String, Option<Uuid>)>(
            "SELECT owner_wallet, status, linked_plan_id
             FROM business_succession_plans
             WHERE business_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound("business succession plan not found"))?;
        if succession_plan.0 != owner_wallet {
            return Err(ServiceError::Conflict(
                "only the plan owner can submit a proof-of-life check-in".to_string(),
            ));
        }
        if !matches!(succession_plan.1.as_str(), "active" | "paused") {
            return Err(ServiceError::Conflict(
                "proof-of-life check-ins require an active or paused succession plan".to_string(),
            ));
        }
        let linked_plan_id = succession_plan.2.ok_or(ServiceError::Conflict(
            "proof-of-life is not linked to this plan".to_string(),
        ))?;
        let core = sqlx::query_as::<_, (String, String, bool, i64, DateTime<Utc>)>(
            "SELECT owner_address, status, is_active, last_ping, inactivity_deadline_at
             FROM plans WHERE id = $1 FOR UPDATE",
        )
        .bind(linked_plan_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound(
            "linked proof-of-life plan not found",
        ))?;
        if core.0 != owner_wallet || !core.2 {
            return Err(ServiceError::Conflict(
                "linked proof-of-life plan is not active for this owner".to_string(),
            ));
        }
        let recovering = core.1.eq_ignore_ascii_case("trigger_failed") || core.4 <= Utc::now();
        if !core.1.eq_ignore_ascii_case("active") && !core.1.eq_ignore_ascii_case("trigger_failed")
        {
            return Err(ServiceError::Conflict(
                "succession execution has started and cannot be reversed by a check-in".to_string(),
            ));
        }
        let now = Utc::now().timestamp();
        sqlx::query(
            "UPDATE plans
             SET last_ping = $1, status = 'ACTIVE', trigger_started_at = NULL,
                 last_trigger_error = NULL
             WHERE id = $2 AND owner_address = $3 AND is_active = TRUE
               AND upper(status) IN ('ACTIVE', 'TRIGGER_FAILED')",
        )
        .bind(now)
        .bind(linked_plan_id)
        .bind(owner_wallet)
        .execute(&mut *tx)
        .await?;
        let event_type = if recovering { "recovered" } else { "check_in" };
        let inserted = sqlx::query_scalar::<_, i64>(
            "INSERT INTO business_succession_check_ins
                (business_id, plan_id, linked_plan_id, owner_wallet, event_type, source_last_ping)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (linked_plan_id, event_type, source_last_ping) DO NOTHING
             RETURNING id",
        )
        .bind(business_id)
        .bind(plan_id)
        .bind(linked_plan_id)
        .bind(owner_wallet)
        .bind(event_type)
        .bind(core.3)
        .fetch_optional(&mut *tx)
        .await?;
        let event = DomainEvent::new(
            business_id,
            "business_succession_plan",
            plan_id,
            DomainEventType::ProofOfLifeRecorded,
            owner_wallet,
            json!({
                "linked_plan_id": linked_plan_id,
                "event_type": event_type,
                "checked_at": now,
            }),
        );
        record_event_in_tx(&mut tx, &event).await?;
        tx.commit().await?;
        Ok(json!({
            "linked_plan_id": linked_plan_id,
            "event_type": event_type,
            "recorded": inserted.is_some(),
            "checked_at": now,
            "inactivity_deadline_at": now + (core.4.timestamp() - core.3),
        }))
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
            "SELECT id, business_id, plan_id, request_id, approver_wallet, approver_role,
                    decision, reason, signature_digest, decided_at, expires_at, created_at
             FROM business_succession_approvals
             WHERE business_id = $1 AND plan_id = $2
             ORDER BY created_at ASC, id ASC",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn count_pending_for_business(&self, business_id: Uuid) -> Result<i64, ServiceError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM business_succession_approval_requests
             WHERE business_id = $1 AND status = 'pending' AND expires_at > NOW()",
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
            "SELECT CASE WHEN a.expires_at <= NOW() AND a.decision = 'pending'
                         THEN 'expired' ELSE a.decision END
             FROM business_succession_approvals a
             WHERE a.request_id = (
                 SELECT r.id FROM business_succession_approval_requests r
                 WHERE r.business_id = $1 AND r.plan_id = $2
                 ORDER BY r.created_at DESC, r.id DESC
                 LIMIT 1
             )",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(ApprovalQuorum::new(required, &decisions)?)
    }

    pub async fn create_request(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        created_by: &str,
        expires_in_seconds: i64,
    ) -> Result<ApprovalRequestRecord, ServiceError> {
        if !(MIN_APPROVAL_TTL_SECONDS..=MAX_APPROVAL_TTL_SECONDS).contains(&expires_in_seconds) {
            return Err(ServiceError::Conflict(format!(
                "approval deadline must be between {MIN_APPROVAL_TTL_SECONDS} and {MAX_APPROVAL_TTL_SECONDS} seconds"
            )));
        }
        let mut tx = self.pool.begin().await?;
        let plan = sqlx::query_as::<_, (i32, String)>(
            "SELECT required_approvals, status FROM business_succession_plans
             WHERE id = $1 AND business_id = $2 FOR UPDATE",
        )
        .bind(plan_id)
        .bind(business_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound("business succession plan not found"))?;
        if !matches!(plan.1.as_str(), "submitted" | "pending_approval" | "paused") {
            return Err(ServiceError::Conflict(
                "approval requests can only be created for submitted or paused plans".to_string(),
            ));
        }
        let guardian_wallets = sqlx::query_scalar::<_, String>(
            "SELECT wallet_address FROM business_succession_guardians
             WHERE business_id = $1 AND plan_id = $2
               AND invitation_status NOT IN ('revoked', 'declined')
             ORDER BY created_at, id",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&mut *tx)
        .await?;
        let required = plan.0.max(1);
        if guardian_wallets.len() < required as usize {
            return Err(ServiceError::Conflict(format!(
                "the plan requires {required} approvals but has only {} eligible guardians",
                guardian_wallets.len()
            )));
        }
        let existing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM business_succession_approval_requests
             WHERE plan_id = $1 AND status = 'pending' AND expires_at > NOW())",
        )
        .bind(plan_id)
        .fetch_one(&mut *tx)
        .await?;
        if existing {
            return Err(ServiceError::Conflict(
                "an approval request is already active for this plan".to_string(),
            ));
        }
        sqlx::query(
            "UPDATE business_succession_approval_requests
             SET status = 'expired', completed_at = NOW()
             WHERE plan_id = $1 AND status = 'pending' AND expires_at <= NOW()",
        )
        .bind(plan_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE business_succession_approvals
             SET decision = 'expired'
             WHERE plan_id = $1 AND decision = 'pending'
               AND expires_at <= NOW()",
        )
        .bind(plan_id)
        .execute(&mut *tx)
        .await?;
        let request = sqlx::query_as::<_, ApprovalRequestRecord>(
            "INSERT INTO business_succession_approval_requests
                (business_id, plan_id, created_by, required_approvals, expires_at)
             VALUES ($1, $2, $3, $4, NOW() + make_interval(secs => $5::double precision))
             RETURNING id, business_id, plan_id, created_by, required_approvals,
                       status, expires_at, created_at, completed_at",
        )
        .bind(business_id)
        .bind(plan_id)
        .bind(created_by)
        .bind(required)
        .bind(expires_in_seconds as f64)
        .fetch_one(&mut *tx)
        .await?;
        for wallet in &guardian_wallets {
            sqlx::query(
                "INSERT INTO business_succession_approvals
                    (business_id, plan_id, request_id, approver_wallet, approver_role,
                     decision, expires_at)
                 VALUES ($1, $2, $3, $4, 'guardian', 'pending', $5)",
            )
            .bind(business_id)
            .bind(plan_id)
            .bind(request.id)
            .bind(wallet)
            .bind(request.expires_at)
            .execute(&mut *tx)
            .await?;
        }
        if plan.1 == "submitted" {
            sqlx::query(
                "UPDATE business_succession_plans
                 SET status = 'pending_approval', updated_at = NOW()
                 WHERE id = $1 AND business_id = $2",
            )
            .bind(plan_id)
            .bind(business_id)
            .execute(&mut *tx)
            .await?;
        }
        let event = DomainEvent::new(
            business_id,
            "business_succession_approval_request",
            request.id,
            DomainEventType::ApprovalRequestCreated,
            created_by,
            json!({
                "plan_id": plan_id,
                "expires_at": request.expires_at,
                "guardian_count": guardian_wallets.len(),
                "required_approvals": required,
            }),
        );
        record_event_in_tx(&mut tx, &event).await?;
        tx.commit().await?;
        Ok(request)
    }

    pub async fn record_decision(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        approver_wallet: &str,
        decision: ApprovalDecision,
        reason: Option<&str>,
    ) -> Result<(ApprovalRecord, ApprovalQuorum), ServiceError> {
        if !matches!(
            decision,
            ApprovalDecision::Approved | ApprovalDecision::Rejected
        ) {
            return Err(ServiceError::Conflict(
                "approval decision must be 'approved' or 'rejected'".to_string(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let request = sqlx::query_as::<_, ApprovalRequestRecord>(
            "SELECT id, business_id, plan_id, created_by, required_approvals, status,
                    expires_at, created_at, completed_at
             FROM business_succession_approval_requests
             WHERE business_id = $1 AND plan_id = $2
             ORDER BY created_at DESC, id DESC
             LIMIT 1 FOR UPDATE",
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound("approval request not found"))?;
        let mut record = sqlx::query_as::<_, ApprovalRecord>(
            "SELECT id, business_id, plan_id, request_id, approver_wallet, approver_role,
                    decision, reason, signature_digest, decided_at, expires_at, created_at
             FROM business_succession_approvals
             WHERE request_id = $1 AND lower(approver_wallet) = lower($2)
             FOR UPDATE",
        )
        .bind(request.id)
        .bind(approver_wallet)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            ServiceError::Conflict(
                "caller is not an assigned guardian for this request".to_string(),
            )
        })?;

        if request.status == "pending" && request.expires_at <= Utc::now() {
            sqlx::query(
                "UPDATE business_succession_approval_requests
                 SET status = 'expired', completed_at = NOW() WHERE id = $1",
            )
            .bind(request.id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE business_succession_approvals SET decision = 'expired'
                 WHERE request_id = $1 AND decision = 'pending'",
            )
            .bind(request.id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Err(ServiceError::Conflict(
                "approval request has expired".to_string(),
            ));
        }
        if record.decision != ApprovalDecision::Pending {
            if record.decision == decision {
                let quorum = quorum_for_request(&mut tx, &request).await?;
                tx.commit().await?;
                return Ok((record, quorum));
            }
            return Err(ServiceError::Conflict(
                "guardian has already submitted a different decision".to_string(),
            ));
        }
        if request.status != "pending" {
            return Err(ServiceError::Conflict(
                "approval request is no longer active".to_string(),
            ));
        }
        let updated = sqlx::query_as::<_, ApprovalRecord>(
            "UPDATE business_succession_approvals
             SET decision = $1, reason = $2, decided_at = NOW()
             WHERE id = $3 AND decision = 'pending'
             RETURNING id, business_id, plan_id, request_id, approver_wallet, approver_role,
                       decision, reason, signature_digest, decided_at, expires_at, created_at",
        )
        .bind(decision)
        .bind(reason)
        .bind(record.id)
        .fetch_one(&mut *tx)
        .await?;
        record = updated;
        let accepted = sqlx::query(
            "UPDATE business_succession_guardians
             SET invitation_status = 'accepted', accepted_at = COALESCE(accepted_at, NOW()),
                 updated_at = NOW()
             WHERE business_id = $1 AND plan_id = $2 AND lower(wallet_address) = lower($3)
               AND invitation_status = 'pending'",
        )
        .bind(business_id)
        .bind(plan_id)
        .bind(approver_wallet)
        .execute(&mut *tx)
        .await?;
        if accepted.rows_affected() > 0 {
            record_guardian_history(
                &mut tx,
                business_id,
                plan_id,
                None,
                approver_wallet,
                "invitation_accepted",
                json!({}),
            )
            .await?;
        }

        let event = DomainEvent::new(
            business_id,
            "business_succession_plan",
            plan_id,
            DomainEventType::ApprovalRecorded,
            approver_wallet,
            json!({
                "approval_id": record.id,
                "approver_role": "guardian",
                "decision": decision.as_str(),
                "reason": reason,
            }),
        );
        record_event_in_tx(&mut tx, &event).await?;

        let quorum = quorum_for_request(&mut tx, &request).await?;
        if quorum.is_satisfied() {
            sqlx::query(
                "UPDATE business_succession_approval_requests
                 SET status = 'approved', completed_at = NOW() WHERE id = $1",
            )
            .bind(request.id)
            .execute(&mut *tx)
            .await?;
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
        } else if quorum.rejected > 0 {
            sqlx::query(
                "UPDATE business_succession_approval_requests
                 SET status = 'rejected', completed_at = NOW() WHERE id = $1",
            )
            .bind(request.id)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok((record, quorum))
    }
}

async fn quorum_for_request(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request: &ApprovalRequestRecord,
) -> Result<ApprovalQuorum, ServiceError> {
    let decisions = sqlx::query_scalar::<_, ApprovalDecision>(
        "SELECT CASE WHEN expires_at <= NOW() AND decision = 'pending'
                     THEN 'expired' ELSE decision END
         FROM business_succession_approvals WHERE request_id = $1",
    )
    .bind(request.id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(ApprovalQuorum::new(
        request.required_approvals.max(1) as u32,
        &decisions,
    )?)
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
        if target_status == SuccessionPlanStatus::Active {
            return Err(ServiceError::Conflict(
                "a plan can become active only after its contract activation is confirmed"
                    .to_string(),
            ));
        }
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
             WHERE request_id = (
                 SELECT id FROM business_succession_approval_requests
                 WHERE business_id = $1 AND plan_id = $2 AND status = 'approved'
                   AND completed_at <= expires_at
                 ORDER BY created_at DESC, id DESC
                 LIMIT 1
             )",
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
    pub guardians: GuardianService,
    pub proof_of_life: ProofOfLifeService,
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
            guardians: GuardianService::new(pool.clone()),
            proof_of_life: ProofOfLifeService::new(pool.clone()),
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
