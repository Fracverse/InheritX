//! Event and transaction processing patterns for Business Succession.
//!
//! State mutations write a [`DomainEvent`] into `business_succession_events`
//! inside the **same PostgreSQL transaction** as the domain write (Transactional
//! Outbox pattern). Background workers poll pending rows using
//! `FOR UPDATE SKIP LOCKED` and fan out to webhooks (`webhooks.rs`) and
//! WebSocket subscribers (`ws.rs`), retrying transient failures with bounded
//! exponential backoff.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

/// Canonical event types emitted by the Business Succession domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainEventType {
    BusinessCreated,
    BusinessProfileUpdated,
    BusinessVerified,
    CollaboratorInvited,
    CollaboratorRevoked,
    AssetRegistered,
    AssetRemoved,
    PlanDraftSaved,
    PlanSubmitted,
    ApprovalRecorded,
    ApprovalQuorumReached,
    ApprovalRequestCreated,
    GuardianAdded,
    GuardianUpdated,
    GuardianRemoved,
    ProofOfLifeRecorded,
    ProofOfLifeMissed,
    PlanStateTransitioned,
    ContractTxPrepared,
    ContractTxSubmitted,
    ContractTxConfirmed,
    ContractTxFailed,
    ExecutionCompleted,
    PlanCancelled,
    TransferReceiptGenerated,
}

impl DomainEventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BusinessCreated => "business.created",
            Self::BusinessProfileUpdated => "business.profile_updated",
            Self::BusinessVerified => "business.verified",
            Self::CollaboratorInvited => "business.collaborator_invited",
            Self::CollaboratorRevoked => "business.collaborator_revoked",
            Self::AssetRegistered => "business.asset_registered",
            Self::AssetRemoved => "business.asset_removed",
            Self::PlanDraftSaved => "succession.plan_draft_saved",
            Self::PlanSubmitted => "succession.plan_submitted",
            Self::ApprovalRecorded => "succession.approval_recorded",
            Self::ApprovalQuorumReached => "succession.approval_quorum_reached",
            Self::ApprovalRequestCreated => "succession.approval_request_created",
            Self::GuardianAdded => "succession.guardian_added",
            Self::GuardianUpdated => "succession.guardian_updated",
            Self::GuardianRemoved => "succession.guardian_removed",
            Self::ProofOfLifeRecorded => "succession.proof_of_life_recorded",
            Self::ProofOfLifeMissed => "succession.proof_of_life_missed",
            Self::PlanStateTransitioned => "succession.plan_state_transitioned",
            Self::ContractTxPrepared => "succession.contract_tx_prepared",
            Self::ContractTxSubmitted => "succession.contract_tx_submitted",
            Self::ContractTxConfirmed => "succession.contract_tx_confirmed",
            Self::ContractTxFailed => "succession.contract_tx_failed",
            Self::ExecutionCompleted => "succession.execution_completed",
            Self::PlanCancelled => "succession.plan_cancelled",
            Self::TransferReceiptGenerated => "succession.transfer_receipt_generated",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum OutboxStatus {
    Pending,
    Published,
    Failed,
}

/// Domain event envelope written to `business_succession_events`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DomainEvent {
    pub event_id: Uuid,
    pub business_id: Uuid,
    pub aggregate_type: String,
    pub aggregate_id: Uuid,
    pub event_type: DomainEventType,
    pub actor_wallet: String,
    pub idempotency_key: Option<String>,
    pub payload: serde_json::Value,
    pub occurred_at: DateTime<Utc>,
}

impl DomainEvent {
    pub fn new(
        business_id: Uuid,
        aggregate_type: impl Into<String>,
        aggregate_id: Uuid,
        event_type: DomainEventType,
        actor_wallet: impl Into<String>,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            event_id: Uuid::new_v4(),
            business_id,
            aggregate_type: aggregate_type.into(),
            aggregate_id,
            event_type,
            actor_wallet: actor_wallet.into(),
            idempotency_key: None,
            payload,
            occurred_at: Utc::now(),
        }
    }

    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
}

/// Bounded exponential backoff policy matching `inactivity_watchdog::OnChainTriggerConfig`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            initial_backoff: Duration::from_secs(2),
            max_backoff: Duration::from_secs(300),
        }
    }
}

impl RetryPolicy {
    /// Computes the delay before `attempt` (1-indexed), capped at `max_backoff`.
    pub fn backoff_for(&self, attempt: u32) -> Duration {
        let exponent = attempt.saturating_sub(1);
        let factor = 1u32.checked_shl(exponent).unwrap_or(u32::MAX);
        self.initial_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }

    pub fn should_retry(&self, attempt: u32) -> bool {
        attempt < self.max_attempts
    }
}

/// Persists a [`DomainEvent`] inside an active PostgreSQL transaction so the
/// domain mutation and outbox record commit or roll back atomically.
pub async fn record_event_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    event: &DomainEvent,
) -> Result<(), sqlx::Error> {
    record_event_on_conn(tx, event).await
}

/// Persists a [`DomainEvent`] on an existing PostgreSQL connection.
pub async fn record_event_on_conn(
    conn: &mut PgConnection,
    event: &DomainEvent,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO business_succession_events (
            event_id,
            business_id,
            aggregate_type,
            aggregate_id,
            event_type,
            actor_wallet,
            idempotency_key,
            payload,
            created_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(event.event_id)
    .bind(event.business_id)
    .bind(&event.aggregate_type)
    .bind(event.aggregate_id)
    .bind(event.event_type.as_str())
    .bind(&event.actor_wallet)
    .bind(&event.idempotency_key)
    .bind(&event.payload)
    .bind(event.occurred_at)
    .execute(conn)
    .await?;

    Ok(())
}
