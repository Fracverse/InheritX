//! Integration boundary between the Business Succession backend and Soroban.
//!
//! # Separation of Responsibilities
//!
//! | Concern | Owner | Rationale |
//! | --- | --- | --- |
//! | Business profiles, collaborators, RBAC, audit logs | PostgreSQL | Off-chain identity, privacy, and fast multi-tenant queries |
//! | Off-chain asset records, supporting documents, drafts | PostgreSQL / Object Store | Legal metadata and binary evidence do not belong on-chain |
//! | Multi-party off-chain approvals & workflow coordination | PostgreSQL | Flexible quorum workflows before committing on-chain |
//! | Vault custody, proof-of-life timestamps, yield accounting | Soroban Contract | Trust-minimized asset custody and deterministic math |
//! | Trigger verification, beneficiary share math, asset release | Soroban Contract | Immutable execution and verifiable settlement |
//! | Transaction idempotency, retries, crash recovery, status projection | PostgreSQL + Watchdog | Reliable submission around RPC/network failures |

use crate::stellar_submit::StellarSubmitClient;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

/// Identifies which layer owns a given responsibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponsibilityOwner {
    Database,
    SorobanContract,
    Coordinated,
}

/// Operations crossing the backend -> Soroban boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum SorobanOperation {
    RegisterPlan,
    UpdatePlan,
    RecordPing,
    SubmitGuardianApproval,
    TriggerSuccession,
    ExecutePayout,
    CancelPlan,
}

impl SorobanOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RegisterPlan => "register_plan",
            Self::UpdatePlan => "update_plan",
            Self::RecordPing => "record_ping",
            Self::SubmitGuardianApproval => "submit_guardian_approval",
            Self::TriggerSuccession => "trigger_succession",
            Self::ExecutePayout => "execute_payout",
            Self::CancelPlan => "cancel_plan",
        }
    }
}

/// Lifecycle of a single Soroban contract transaction tracked in
/// `business_succession_transactions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum TxLifecycleStatus {
    Prepared,
    Simulated,
    Submitted,
    Confirmed,
    Failed,
    TimedOut,
}

impl TxLifecycleStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Simulated => "simulated",
            Self::Submitted => "submitted",
            Self::Confirmed => "confirmed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
        }
    }

    pub fn allowed_transitions(self) -> &'static [TxLifecycleStatus] {
        use TxLifecycleStatus::*;
        match self {
            Prepared => &[Simulated, Failed],
            Simulated => &[Submitted, Failed],
            Submitted => &[Confirmed, Failed, TimedOut],
            TimedOut => &[Submitted, Confirmed, Failed],
            Failed => &[Prepared], // explicit retry with a fresh sequence number
            Confirmed => &[],
        }
    }

    pub fn can_transition_to(self, target: Self) -> bool {
        self.allowed_transitions().contains(&target)
    }
}

#[derive(Debug, Error)]
pub enum SorobanBoundaryError {
    #[error("Soroban client is not configured in this environment")]
    NotConfigured,
    #[error("invalid transaction state transition from '{from:?}' to '{to:?}'")]
    InvalidTxTransition {
        from: TxLifecycleStatus,
        to: TxLifecycleStatus,
    },
    #[error("contract submission failed: {0}")]
    SubmissionFailed(String),
}

/// Command passed across the Soroban boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SorobanInvocationRequest {
    pub business_id: Uuid,
    pub plan_id: Uuid,
    pub on_chain_plan_id: Option<i64>,
    pub operation: SorobanOperation,
    pub idempotency_key: String,
    pub payload: serde_json::Value,
}

/// Receipt returned when a Soroban invocation is submitted or confirmed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SorobanInvocationReceipt {
    pub contract_id: Option<String>,
    pub tx_hash: Option<String>,
    pub status: TxLifecycleStatus,
    pub ledger_sequence: Option<u64>,
    pub recorded_at: DateTime<Utc>,
}

/// Persisted row in `business_succession_transactions`.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct SuccessionTransactionRecord {
    pub id: Uuid,
    pub business_id: Uuid,
    pub plan_id: Uuid,
    pub idempotency_key: String,
    pub operation: SorobanOperation,
    pub contract_id: Option<String>,
    pub tx_hash: Option<String>,
    pub status: TxLifecycleStatus,
    pub attempts: i32,
    pub last_error: Option<String>,
    pub submitted_at: Option<DateTime<Utc>>,
    pub confirmed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Derives a deterministic SHA-256 idempotency key for a contract operation so
/// retries after timeouts or worker crashes never submit duplicate state changes.
pub fn derive_idempotency_key(
    business_id: Uuid,
    plan_id: Uuid,
    operation: SorobanOperation,
    nonce: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(business_id.as_bytes());
    hasher.update(b":");
    hasher.update(plan_id.as_bytes());
    hasher.update(b":");
    hasher.update(operation.as_str().as_bytes());
    hasher.update(b":");
    hasher.update(nonce.as_bytes());
    format!("bs-tx-{}", hex::encode(hasher.finalize()))
}

/// Adapter wrapping [`StellarSubmitClient`] to keep Soroban RPC, XDR encoding,
/// and WASM artifact verification isolated from Business Succession domain logic.
#[derive(Clone)]
pub struct StellarSorobanAdapter {
    client: StellarSubmitClient,
}

impl StellarSorobanAdapter {
    pub fn new(client: StellarSubmitClient) -> Self {
        Self { client }
    }

    /// Returns `true` when the underlying [`StellarSubmitClient`] has Soroban
    /// RPC, contract ID, and signer credentials configured.
    pub fn is_configured(&self) -> bool {
        self.client.soroban_enabled()
    }

    /// Returns the configured Soroban contract ID, if any.
    pub fn contract_id(&self) -> Option<&str> {
        self.client.contract_id()
    }

    /// Prepares a transaction receipt for tracking in PostgreSQL prior to
    /// on-chain submission. Concrete contract methods (e.g. `trigger_inheritance`)
    /// are invoked via [`StellarSubmitClient`] once the on-chain plan ID exists.
    pub fn prepare_invocation(
        &self,
        _request: &SorobanInvocationRequest,
    ) -> Result<SorobanInvocationReceipt, SorobanBoundaryError> {
        if !self.is_configured() {
            return Err(SorobanBoundaryError::NotConfigured);
        }
        Ok(SorobanInvocationReceipt {
            contract_id: self.client.contract_id().map(str::to_string),
            tx_hash: None,
            status: TxLifecycleStatus::Prepared,
            ledger_sequence: None,
            recorded_at: Utc::now(),
        })
    }
}
