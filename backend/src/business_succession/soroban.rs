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

use crate::stellar_submit::{StellarSubmitClient, StellarSubmitError};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use stellar_xdr::{Limits, ScVal, VecM, WriteXdr};
use thiserror::Error;
use tracing::{debug, error, info, warn};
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
    #[error("transaction simulation failed: {0}")]
    SimulationFailed(String),
    #[error("transaction timed out waiting for confirmation")]
    TransactionTimedOut,
    #[error("invalid configuration: {0}")]
    InvalidConfiguration(String),
    #[error("database error: {0}")]
    DatabaseError(String),
    #[error("contract error: {0}")]
    ContractError(String),
    #[error("XDR encoding/decoding failed: {0}")]
    XdrError(String),
    #[error("network error: {0}")]
    NetworkError(String),
}

impl From<StellarSubmitError> for SorobanBoundaryError {
    fn from(err: StellarSubmitError) -> Self {
        match err {
            StellarSubmitError::NotConfigured => Self::NotConfigured,
            StellarSubmitError::Simulation(msg) => Self::SimulationFailed(msg),
            StellarSubmitError::Timeout { hash } => {
                error!(tx_hash = %hash, "transaction timed out");
                Self::TransactionTimedOut
            }
            StellarSubmitError::TransactionFailed { hash, detail } => {
                error!(tx_hash = %hash, detail = %detail, "transaction failed on-chain");
                Self::ContractError(detail)
            }
            StellarSubmitError::Config(msg) => Self::InvalidConfiguration(msg),
            StellarSubmitError::Xdr(msg) => Self::XdrError(msg),
            StellarSubmitError::Network(msg) => Self::NetworkError(msg),
            StellarSubmitError::Rpc(msg) => Self::NetworkError(msg),
            StellarSubmitError::Rejected(val) => {
                Self::SubmissionFailed(format!("network rejected transaction: {val}"))
            }
            StellarSubmitError::ArtifactMismatch { expected, actual } => {
                Self::InvalidConfiguration(format!(
                    "contract WASM hash mismatch: expected {expected}, got {actual}"
                ))
            }
            StellarSubmitError::ArtifactCorrupted { detail } => {
                Self::InvalidConfiguration(format!("contract artifact corrupted: {detail}"))
            }
            StellarSubmitError::ArtifactUnavailable(msg) => Self::NetworkError(msg),
        }
    }
}

impl From<sqlx::Error> for SorobanBoundaryError {
    fn from(err: sqlx::Error) -> Self {
        Self::DatabaseError(err.to_string())
    }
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

    /// Activates a business succession plan on-chain by invoking the contract's
    /// `activate` method. This records the owner's commitment to a specific plan
    /// configuration hash on the Stellar blockchain.
    ///
    /// # Arguments
    /// * `pool` - Database connection pool for transaction persistence
    /// * `business_id` - UUID of the business profile
    /// * `plan_id` - UUID of the succession plan
    /// * `owner_wallet` - Stellar address (G...) of the plan owner
    /// * `configuration` - Serializable plan configuration for hash computation
    ///
    /// # Returns
    /// Transaction hash and confirmation receipt on success
    pub async fn activate_business_plan(
        &self,
        pool: &PgPool,
        business_id: Uuid,
        plan_id: Uuid,
        owner_wallet: &str,
        configuration: &serde_json::Value,
    ) -> Result<SorobanInvocationReceipt, SorobanBoundaryError> {
        if !self.is_configured() {
            return Err(SorobanBoundaryError::NotConfigured);
        }

        info!(
            business_id = %business_id,
            plan_id = %plan_id,
            owner = %owner_wallet,
            "activating business succession plan on-chain"
        );

        // Generate idempotency key
        let idempotency_key =
            derive_idempotency_key(business_id, plan_id, SorobanOperation::RegisterPlan, "v1");

        // Check for existing transaction
        if let Some(existing) = self
            .find_transaction_by_idempotency_key(pool, &idempotency_key)
            .await?
        {
            match existing.status {
                TxLifecycleStatus::Confirmed => {
                    info!(
                        tx_hash = ?existing.tx_hash,
                        "returning existing confirmed activation"
                    );
                    return Ok(SorobanInvocationReceipt {
                        contract_id: existing.contract_id,
                        tx_hash: existing.tx_hash,
                        status: TxLifecycleStatus::Confirmed,
                        ledger_sequence: None,
                        recorded_at: existing.updated_at,
                    });
                }
                TxLifecycleStatus::Submitted => {
                    info!(
                        tx_hash = ?existing.tx_hash,
                        "transaction already submitted, polling for confirmation"
                    );
                    return self
                        .poll_and_update_transaction(pool, existing.id, &idempotency_key)
                        .await;
                }
                _ => {
                    debug!(
                        status = ?existing.status,
                        "existing transaction not finalized, proceeding with new attempt"
                    );
                }
            }
        }

        // Compute plan reference and configuration hash
        let plan_ref = plan_ref_from_uuid(plan_id)?;
        let config_hash = config_hash_from_configuration(configuration)?;

        debug!(
            plan_ref = ?hex::encode(plan_ref.as_slice()),
            config_hash = ?hex::encode(config_hash.as_slice()),
            "computed contract invocation parameters"
        );

        // Create transaction record in prepared state
        let tx_id = self
            .create_transaction_record(
                pool,
                business_id,
                plan_id,
                &idempotency_key,
                SorobanOperation::RegisterPlan,
            )
            .await?;

        // Build contract invocation arguments
        let owner_address = stellar_address_from_strkey(owner_wallet).map_err(|e| {
            SorobanBoundaryError::InvalidConfiguration(format!("invalid owner wallet: {e}"))
        })?;

        let args =
            vec![
                owner_address,
                ScVal::Bytes(plan_ref.try_into().map_err(|e| {
                    SorobanBoundaryError::XdrError(format!("plan_ref bytes: {e:?}"))
                })?),
                ScVal::Bytes(config_hash.try_into().map_err(|e| {
                    SorobanBoundaryError::XdrError(format!("config_hash bytes: {e:?}"))
                })?),
            ];

        // Simulate transaction
        debug!("simulating business plan activation");
        match self
            .client
            .simulate_contract("activate", args.clone())
            .await
        {
            Ok(_) => {
                self.update_transaction_status(pool, tx_id, TxLifecycleStatus::Simulated, None)
                    .await?;
                debug!("simulation succeeded");
            }
            Err(e) => {
                let error_msg = e.to_string();
                error!(error = %error_msg, "simulation failed");
                self.update_transaction_status(
                    pool,
                    tx_id,
                    TxLifecycleStatus::Failed,
                    Some(&error_msg),
                )
                .await?;
                return Err(SorobanBoundaryError::from(e));
            }
        }

        // Invoke contract and await confirmation
        info!("invoking activate contract method");
        match self.client.invoke_contract("activate", args).await {
            Ok(outcome) => {
                info!(
                    tx_hash = %outcome.tx_hash,
                    events_count = outcome.events.len(),
                    "business plan activation confirmed on-chain"
                );

                self.update_transaction_confirmed(
                    pool,
                    tx_id,
                    &outcome.tx_hash,
                    self.client.contract_id().map(str::to_string),
                )
                .await?;

                Ok(SorobanInvocationReceipt {
                    contract_id: self.client.contract_id().map(str::to_string),
                    tx_hash: Some(outcome.tx_hash),
                    status: TxLifecycleStatus::Confirmed,
                    ledger_sequence: None,
                    recorded_at: Utc::now(),
                })
            }
            Err(e) => {
                let error_msg = e.to_string();
                error!(error = %error_msg, "contract invocation failed");
                self.update_transaction_status(
                    pool,
                    tx_id,
                    TxLifecycleStatus::Failed,
                    Some(&error_msg),
                )
                .await?;
                Err(SorobanBoundaryError::from(e))
            }
        }
    }

    /// Queries the on-chain activation record for a business succession plan.
    ///
    /// # Returns
    /// `Some(BusinessPlanActivation)` if the plan has been activated on-chain, `None` otherwise.
    pub async fn get_activation_status(
        &self,
        plan_id: Uuid,
        owner_wallet: &str,
    ) -> Result<Option<BusinessPlanActivation>, SorobanBoundaryError> {
        if !self.is_configured() {
            return Err(SorobanBoundaryError::NotConfigured);
        }

        let plan_ref = plan_ref_from_uuid(plan_id)?;
        let owner_address = stellar_address_from_strkey(owner_wallet)?;

        let args =
            vec![
                owner_address,
                ScVal::Bytes(plan_ref.try_into().map_err(|e| {
                    SorobanBoundaryError::XdrError(format!("plan_ref bytes: {e:?}"))
                })?),
            ];

        match self.client.simulate_contract("get_activation", args).await {
            Ok(result) => Ok(parse_activation_result(&result)),
            Err(StellarSubmitError::Simulation(_)) => {
                // Simulation failure for view function likely means no record exists
                Ok(None)
            }
            Err(e) => Err(SorobanBoundaryError::from(e)),
        }
    }

    // ── Database Operations ──────────────────────────────────────────────────

    async fn create_transaction_record(
        &self,
        pool: &PgPool,
        business_id: Uuid,
        plan_id: Uuid,
        idempotency_key: &str,
        operation: SorobanOperation,
    ) -> Result<Uuid, SorobanBoundaryError> {
        let tx_id = Uuid::new_v4();
        sqlx::query!(
            r#"
            INSERT INTO business_succession_transactions
                (id, business_id, plan_id, idempotency_key, operation, contract_id, status, attempts)
            VALUES ($1, $2, $3, $4, $5, $6, $7, 0)
            ON CONFLICT (idempotency_key) DO NOTHING
            "#,
            tx_id,
            business_id,
            plan_id,
            idempotency_key,
            operation.as_str(),
            self.client.contract_id(),
            TxLifecycleStatus::Prepared.as_str(),
        )
        .execute(pool)
        .await?;

        Ok(tx_id)
    }

    async fn update_transaction_status(
        &self,
        pool: &PgPool,
        tx_id: Uuid,
        status: TxLifecycleStatus,
        error: Option<&str>,
    ) -> Result<(), SorobanBoundaryError> {
        sqlx::query!(
            r#"
            UPDATE business_succession_transactions
            SET status = $2,
                last_error = $3,
                attempts = attempts + 1,
                updated_at = NOW()
            WHERE id = $1
            "#,
            tx_id,
            status.as_str(),
            error,
        )
        .execute(pool)
        .await?;

        Ok(())
    }

    async fn update_transaction_confirmed(
        &self,
        pool: &PgPool,
        tx_id: Uuid,
        tx_hash: &str,
        contract_id: Option<String>,
    ) -> Result<(), SorobanBoundaryError> {
        sqlx::query!(
            r#"
            UPDATE business_succession_transactions
            SET status = $2,
                tx_hash = $3,
                contract_id = $4,
                confirmed_at = NOW(),
                updated_at = NOW()
            WHERE id = $1
            "#,
            tx_id,
            TxLifecycleStatus::Confirmed.as_str(),
            tx_hash,
            contract_id.as_deref(),
        )
        .execute(pool)
        .await?;

        Ok(())
    }

    async fn find_transaction_by_idempotency_key(
        &self,
        pool: &PgPool,
        idempotency_key: &str,
    ) -> Result<Option<SuccessionTransactionRecord>, SorobanBoundaryError> {
        let record = sqlx::query_as!(
            SuccessionTransactionRecord,
            r#"
            SELECT
                id, business_id, plan_id, idempotency_key,
                operation AS "operation: SorobanOperation",
                contract_id, tx_hash,
                status AS "status: TxLifecycleStatus",
                attempts, last_error, submitted_at, confirmed_at,
                created_at, updated_at
            FROM business_succession_transactions
            WHERE idempotency_key = $1
            "#,
            idempotency_key
        )
        .fetch_optional(pool)
        .await?;

        Ok(record)
    }

    async fn poll_and_update_transaction(
        &self,
        pool: &PgPool,
        tx_id: Uuid,
        _idempotency_key: &str,
    ) -> Result<SorobanInvocationReceipt, SorobanBoundaryError> {
        let record = sqlx::query_as!(
            SuccessionTransactionRecord,
            r#"
            SELECT
                id, business_id, plan_id, idempotency_key,
                operation AS "operation: SorobanOperation",
                contract_id, tx_hash,
                status AS "status: TxLifecycleStatus",
                attempts, last_error, submitted_at, confirmed_at,
                created_at, updated_at
            FROM business_succession_transactions
            WHERE id = $1
            "#,
            tx_id
        )
        .fetch_one(pool)
        .await?;

        let tx_hash = record
            .tx_hash
            .as_ref()
            .ok_or_else(|| SorobanBoundaryError::InvalidConfiguration("missing tx_hash".into()))?;

        match self.client.await_signed(tx_hash).await {
            Ok(outcome) => {
                info!(tx_hash = %outcome.tx_hash, "transaction confirmed");
                self.update_transaction_confirmed(
                    pool,
                    tx_id,
                    &outcome.tx_hash,
                    self.client.contract_id().map(str::to_string),
                )
                .await?;

                Ok(SorobanInvocationReceipt {
                    contract_id: self.client.contract_id().map(str::to_string),
                    tx_hash: Some(outcome.tx_hash),
                    status: TxLifecycleStatus::Confirmed,
                    ledger_sequence: None,
                    recorded_at: Utc::now(),
                })
            }
            Err(e) => {
                let error_msg = e.to_string();
                warn!(error = %error_msg, "transaction polling failed");
                self.update_transaction_status(
                    pool,
                    tx_id,
                    TxLifecycleStatus::TimedOut,
                    Some(&error_msg),
                )
                .await?;
                Err(SorobanBoundaryError::from(e))
            }
        }
    }

    /// Polls Stellar RPC to check if a transaction is confirmed.
    /// Returns `Ok(true)` if confirmed, `Ok(false)` if still pending, `Err` on network/RPC error.
    pub async fn poll_transaction_status(
        &self,
        tx_hash: &str,
    ) -> Result<bool, SorobanBoundaryError> {
        match self.client.await_signed(tx_hash).await {
            Ok(_outcome) => Ok(true),
            Err(StellarSubmitError::Timeout { .. }) => Ok(false),
            Err(e) => Err(SorobanBoundaryError::from(e)),
        }
    }
}

// ── Helper Functions ─────────────────────────────────────────────────────────

/// Converts a UUID to a 32-byte plan reference suitable for contract invocation.
fn plan_ref_from_uuid(plan_id: Uuid) -> Result<Vec<u8>, SorobanBoundaryError> {
    let uuid_bytes = plan_id.as_bytes();
    let mut hasher = Sha256::new();
    hasher.update(b"inheritx:plan:");
    hasher.update(uuid_bytes);
    let hash: [u8; 32] = hasher.finalize().into();

    Ok(hash.to_vec())
}

/// Computes SHA-256 hash of the plan configuration for on-chain verification.
fn config_hash_from_configuration(
    configuration: &serde_json::Value,
) -> Result<Vec<u8>, SorobanBoundaryError> {
    let canonical_json = serde_json::to_vec(configuration).map_err(|e| {
        SorobanBoundaryError::InvalidConfiguration(format!("JSON serialization failed: {e}"))
    })?;

    let hash: [u8; 32] = Sha256::digest(&canonical_json).into();

    Ok(hash.to_vec())
}

/// Converts a Stellar G... strkey to an ScVal Address for contract invocation.
fn stellar_address_from_strkey(address: &str) -> Result<ScVal, SorobanBoundaryError> {
    let public_key = stellar_strkey::ed25519::PublicKey::from_string(address).map_err(|e| {
        SorobanBoundaryError::InvalidConfiguration(format!("invalid Stellar address: {e}"))
    })?;

    let account_id = stellar_xdr::AccountId(stellar_xdr::PublicKey::PublicKeyTypeEd25519(
        stellar_xdr::Uint256(public_key.0),
    ));

    Ok(ScVal::Address(stellar_xdr::ScAddress::Account(account_id)))
}

/// Parses the activation record from a contract's `get_activation` return value.
fn parse_activation_result(value: &ScVal) -> Option<BusinessPlanActivation> {
    // The contract returns Option<BusinessPlanActivation>
    // Soroban Option encoding: Vec with [Symbol("Some"), value] or just Void/Empty Vec for None
    match value {
        ScVal::Void => None,
        ScVal::Vec(Some(vec)) if vec.as_slice().is_empty() => None,
        ScVal::Vec(Some(vec)) => {
            let items = vec.as_slice();
            if items.len() >= 2 {
                // items[0] should be Symbol("Some"), items[1] is the struct
                if let ScVal::Map(Some(map)) = &items[1] {
                    return parse_activation_struct(map);
                }
            }
            // Also handle direct struct without Option wrapper
            if let Some(ScVal::Map(Some(map))) = items.first() {
                return parse_activation_struct(map);
            }
            None
        }
        ScVal::Map(Some(map)) => parse_activation_struct(map),
        _ => None,
    }
}

fn parse_activation_struct(map: &stellar_xdr::ScMap) -> Option<BusinessPlanActivation> {
    let mut config_hash = None;
    let mut activated_at = None;

    for entry in map.as_slice() {
        if let ScVal::Symbol(ref sym) = entry.key {
            let field_name = String::from_utf8_lossy(sym.as_vec().as_slice());
            match field_name.as_ref() {
                "config_hash" => {
                    if let ScVal::Bytes(ref bytes) = entry.val {
                        let bytes_slice = bytes.as_slice();
                        if bytes_slice.len() == 32 {
                            let mut arr = [0u8; 32];
                            arr.copy_from_slice(bytes_slice);
                            config_hash = Some(bytes_slice.to_vec());
                        }
                    }
                }
                "activated_at" => {
                    if let ScVal::U64(ts) = entry.val {
                        activated_at = Some(ts);
                    }
                }
                _ => {}
            }
        }
    }

    match (config_hash, activated_at) {
        (Some(config_hash), Some(activated_at)) => Some(BusinessPlanActivation {
            config_hash,
            activated_at,
        }),
        _ => None,
    }
}

/// On-chain activation record as returned by the contract.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusinessPlanActivation {
    pub config_hash: Vec<u8>, // 32 bytes
    pub activated_at: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use stellar_xdr::{ScMap, ScMapEntry, ScSymbol};

    #[test]
    fn test_derive_idempotency_key_deterministic() {
        let business_id = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap();
        let plan_id = Uuid::parse_str("6ba7b810-9dad-11d1-80b4-00c04fd430c8").unwrap();
        let operation = SorobanOperation::RegisterPlan;
        let nonce = "test-123";

        let key1 = derive_idempotency_key(business_id, plan_id, operation, nonce);
        let key2 = derive_idempotency_key(business_id, plan_id, operation, nonce);

        assert_eq!(key1, key2, "same inputs must produce same key");
        assert!(key1.starts_with("bs-tx-"));
        assert_eq!(key1.len(), 70); // "bs-tx-" + 64 hex chars
    }

    #[test]
    fn test_derive_idempotency_key_unique_per_operation() {
        let business_id = Uuid::new_v4();
        let plan_id = Uuid::new_v4();
        let nonce = "nonce";

        let key1 =
            derive_idempotency_key(business_id, plan_id, SorobanOperation::RegisterPlan, nonce);
        let key2 = derive_idempotency_key(
            business_id,
            plan_id,
            SorobanOperation::TriggerSuccession,
            nonce,
        );

        assert_ne!(
            key1, key2,
            "different operations must produce different keys"
        );
    }

    #[test]
    fn test_derive_idempotency_key_unique_per_plan() {
        let business_id = Uuid::new_v4();
        let plan_id1 = Uuid::new_v4();
        let plan_id2 = Uuid::new_v4();
        let nonce = "nonce";

        let key1 =
            derive_idempotency_key(business_id, plan_id1, SorobanOperation::RegisterPlan, nonce);
        let key2 =
            derive_idempotency_key(business_id, plan_id2, SorobanOperation::RegisterPlan, nonce);

        assert_ne!(key1, key2, "different plans must produce different keys");
    }

    #[test]
    fn test_plan_ref_from_uuid_deterministic() {
        let plan_id = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap();

        let ref1 = plan_ref_from_uuid(plan_id).unwrap();
        let ref2 = plan_ref_from_uuid(plan_id).unwrap();

        assert_eq!(
            ref1.as_slice(),
            ref2.as_slice(),
            "same UUID must produce same plan_ref"
        );
        assert_eq!(ref1.as_slice().len(), 32);
    }

    #[test]
    fn test_plan_ref_unique_per_uuid() {
        let plan_id1 = Uuid::new_v4();
        let plan_id2 = Uuid::new_v4();

        let ref1 = plan_ref_from_uuid(plan_id1).unwrap();
        let ref2 = plan_ref_from_uuid(plan_id2).unwrap();

        assert_ne!(
            ref1.as_slice(),
            ref2.as_slice(),
            "different UUIDs must produce different plan_refs"
        );
    }

    #[test]
    fn test_config_hash_from_configuration_deterministic() {
        let config = json!({"successors": [], "trigger_conditions": ["inactivity"]});

        let hash1 = config_hash_from_configuration(&config).unwrap();
        let hash2 = config_hash_from_configuration(&config).unwrap();

        assert_eq!(
            hash1.as_slice(),
            hash2.as_slice(),
            "same configuration must produce same hash"
        );
        assert_eq!(hash1.as_slice().len(), 32);
    }

    #[test]
    fn test_config_hash_different_for_different_configs() {
        let config1 = json!({"successors": [], "trigger_conditions": ["inactivity"]});
        let config2 = json!({"successors": [], "trigger_conditions": ["death"]});

        let hash1 = config_hash_from_configuration(&config1).unwrap();
        let hash2 = config_hash_from_configuration(&config2).unwrap();

        assert_ne!(
            hash1.as_slice(),
            hash2.as_slice(),
            "different configurations must produce different hashes"
        );
    }

    #[test]
    fn test_stellar_address_from_valid_strkey() {
        let valid_address = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";
        let result = stellar_address_from_strkey(valid_address);
        assert!(result.is_ok());
    }

    #[test]
    fn test_stellar_address_from_invalid_strkey() {
        let invalid_address = "not-a-stellar-address";
        let result = stellar_address_from_strkey(invalid_address);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("invalid Stellar address"));
    }

    #[test]
    fn test_tx_lifecycle_status_transitions() {
        use TxLifecycleStatus::*;

        // Valid transitions
        assert!(Prepared.can_transition_to(Simulated));
        assert!(Prepared.can_transition_to(Failed));
        assert!(Simulated.can_transition_to(Submitted));
        assert!(Simulated.can_transition_to(Failed));
        assert!(Submitted.can_transition_to(Confirmed));
        assert!(Submitted.can_transition_to(Failed));
        assert!(Submitted.can_transition_to(TimedOut));
        assert!(TimedOut.can_transition_to(Submitted));
        assert!(Failed.can_transition_to(Prepared));

        // Invalid transitions
        assert!(!Confirmed.can_transition_to(Prepared));
        assert!(!Confirmed.can_transition_to(Failed));
        assert!(!Prepared.can_transition_to(Confirmed));
        assert!(!Simulated.can_transition_to(Confirmed));
    }

    #[test]
    fn test_soroban_operation_as_str() {
        assert_eq!(SorobanOperation::RegisterPlan.as_str(), "register_plan");
        assert_eq!(SorobanOperation::UpdatePlan.as_str(), "update_plan");
        assert_eq!(
            SorobanOperation::TriggerSuccession.as_str(),
            "trigger_succession"
        );
        assert_eq!(SorobanOperation::ExecutePayout.as_str(), "execute_payout");
    }

    #[test]
    fn test_parse_activation_result_none() {
        let void_val = ScVal::Void;
        assert!(parse_activation_result(&void_val).is_none());

        let empty_vec = ScVal::Vec(Some(vec![].try_into().unwrap()));
        assert!(parse_activation_result(&empty_vec).is_none());
    }

    #[test]
    fn test_parse_activation_struct() {
        let config_hash_bytes = vec![1u8; 32];
        let activated_at = 1_700_000_000u64;

        let map = ScMap(
            vec![
                ScMapEntry {
                    key: ScVal::Symbol(ScSymbol("config_hash".try_into().unwrap())),
                    val: ScVal::Bytes(config_hash_bytes.clone().try_into().unwrap()),
                },
                ScMapEntry {
                    key: ScVal::Symbol(ScSymbol("activated_at".try_into().unwrap())),
                    val: ScVal::U64(activated_at),
                },
            ]
            .try_into()
            .unwrap(),
        );

        let result = parse_activation_struct(&map);
        assert!(result.is_some());

        let activation = result.unwrap();
        assert_eq!(activation.config_hash.as_slice(), &config_hash_bytes[..]);
        assert_eq!(activation.activated_at, activated_at);
    }

    #[test]
    fn test_error_conversions() {
        // Test StellarSubmitError -> SorobanBoundaryError conversions
        let submit_err = StellarSubmitError::NotConfigured;
        let boundary_err: SorobanBoundaryError = submit_err.into();
        assert!(matches!(boundary_err, SorobanBoundaryError::NotConfigured));

        let sim_err = StellarSubmitError::Simulation("test error".into());
        let boundary_err: SorobanBoundaryError = sim_err.into();
        assert!(matches!(
            boundary_err,
            SorobanBoundaryError::SimulationFailed(_)
        ));
    }
}
