#![allow(clippy::result_large_err)]

//! Lending-pool API (issue #1270).
//!
//! Reads are served from the deployed lending contract through Soroban
//! simulation. Writes relay a wallet-signed transaction after confirming it
//! invokes `deposit`/`withdraw` on the configured contract for the caller's own
//! wallet, asset and amount. No pool state is fabricated in backend memory.
//!
//! A write is simulated before it is relayed, so contract errors are reported
//! with their cause and cost no fee. It is recorded as `PENDING` before it is
//! sent and only becomes `COMPLETED` or `FAILED` once the network says so.
//! Sending the same signed transaction again returns its recorded outcome.

use crate::api::AppState;
use crate::auth::UserContext;
use crate::stellar_submit::{
    scval_bool_field, scval_u64_field, StellarSubmitClient, StellarSubmitError, TransactionLookup,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use stellar_xdr::{
    ContractId, Hash, HostFunction, InvokeContractArgs, OperationBody, ScAddress, ScSymbol, ScVal,
    TransactionEnvelope,
};
use thiserror::Error;
use uuid::Uuid;

/// Contract amounts are `u64` base units, exposed to clients as decimal strings.
#[derive(Debug, Clone, Error)]
pub enum LendingError {
    #[error("lending contract is not configured (set SOROBAN_RPC_URL, STELLAR_SIGNER_SECRET, INHERITANCE_CONTRACT_ID and LENDING_CONTRACT_ID)")]
    NotConfigured,
    #[error("lending asset is not configured (set LENDING_ASSET_ADDRESS)")]
    AssetNotConfigured,
    #[error("lending contract call failed: {0}")]
    Contract(String),
    #[error("lending state is unavailable: {0}")]
    Unavailable(String),
}

/// Maps a Soroban/Horizon failure into a stable client-facing status.
fn contract_error_status(detail: &str) -> StatusCode {
    if detail.contains("AssetNotSupported") || detail.contains("Error(Contract, #25)") {
        StatusCode::UNPROCESSABLE_ENTITY
    } else if detail.contains("PoolPaused")
        || detail.contains("ContractPaused")
        || detail.contains("Error(Contract, #24)")
        || detail.contains("Error(Contract, #33)")
    {
        StatusCode::CONFLICT
    } else if detail.contains("Unauthorized") || detail.contains("Error(Contract, #10)") {
        StatusCode::FORBIDDEN
    } else if detail.contains("InsufficientLiquidity")
        || detail.contains("InsufficientShares")
        || detail.contains("InvalidAmount")
        || detail.contains("InvalidInsuranceAmount")
        || detail.contains("FlashLoanDefense")
        || detail.contains("Error(Contract, #4)")
        || detail.contains("Error(Contract, #5)")
        || detail.contains("Error(Contract, #8)")
        || detail.contains("Error(Contract, #31)")
        || detail.contains("Error(Contract, #39)")
    {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        // The contract or the network turned the transaction down for a reason
        // without a dedicated status, such as a failed token transfer.
        StatusCode::UNPROCESSABLE_ENTITY
    }
}

/// Extracts the useful part of a Stellar client error for status classification.
fn contract_error_detail(error: &StellarSubmitError) -> String {
    match error {
        StellarSubmitError::Rejected(body) => body
            .get("detail")
            .and_then(Value::as_str)
            .or_else(|| body.get("title").and_then(Value::as_str))
            .unwrap_or("Stellar network rejected the transaction")
            .to_string(),
        StellarSubmitError::Simulation(detail)
        | StellarSubmitError::Rpc(detail)
        | StellarSubmitError::Config(detail)
        | StellarSubmitError::Xdr(detail)
        | StellarSubmitError::ArtifactUnavailable(detail)
        | StellarSubmitError::Network(detail) => detail.clone(),
        StellarSubmitError::TransactionFailed { detail, .. }
        | StellarSubmitError::ArtifactCorrupted { detail } => detail.clone(),
        StellarSubmitError::Timeout { hash } => format!("transaction {hash} timed out"),
        StellarSubmitError::ArtifactMismatch { expected, actual } => {
            format!("deployed WASM hash {actual} does not match {expected}")
        }
        StellarSubmitError::NotConfigured => "not configured".to_string(),
    }
}

/// Separates a refusal by the contract or network from a failure to ask it.
fn map_contract_error(error: &StellarSubmitError) -> LendingError {
    let detail = contract_error_detail(error);
    match error {
        StellarSubmitError::NotConfigured => LendingError::NotConfigured,
        StellarSubmitError::Simulation(_)
        | StellarSubmitError::Rejected(_)
        | StellarSubmitError::TransactionFailed { .. } => {
            // Simulation errors carry the host's whole event log after the
            // first line.
            LendingError::Contract(detail.lines().next().unwrap_or_default().to_string())
        }
        _ => LendingError::Unavailable(detail),
    }
}

impl LendingError {
    fn response(&self) -> Response {
        let (status, message) = match self {
            LendingError::NotConfigured | LendingError::AssetNotConfigured => {
                (StatusCode::SERVICE_UNAVAILABLE, self.to_string())
            }
            LendingError::Unavailable(_) => (StatusCode::BAD_GATEWAY, self.to_string()),
            LendingError::Contract(detail) => (contract_error_status(detail), self.to_string()),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

/// Authoritative values decoded from `get_pool_state(asset)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolSnapshot {
    pub total_deposits: u64,
    pub total_shares: u64,
    pub total_borrowed: u64,
    pub base_rate_bps: u32,
    pub multiplier_bps: u32,
    pub reserve_factor_bps: u32,
    pub is_paused: bool,
}

impl PoolSnapshot {
    /// Mirrors `shares_for_deposit` in the lending contract.
    pub fn shares_for_deposit(&self, amount: u64) -> u64 {
        if self.total_shares == 0 || self.total_deposits == 0 {
            return amount;
        }
        (amount as u128)
            .checked_mul(self.total_shares as u128)
            .and_then(|value| value.checked_div(self.total_deposits as u128))
            .unwrap_or(0) as u64
    }

    /// Mirrors `assets_for_shares` in the lending contract.
    pub fn assets_for_shares(&self, shares: u64) -> u64 {
        if self.total_shares == 0 {
            return 0;
        }
        (shares as u128)
            .checked_mul(self.total_deposits as u128)
            .and_then(|value| value.checked_div(self.total_shares as u128))
            .unwrap_or(0) as u64
    }

    /// Mirrors the contract's borrows / (cash + borrows) calculation.
    pub fn utilization_bps(&self) -> u32 {
        let cash = self.total_deposits.saturating_sub(self.total_borrowed);
        let denominator = (cash as u128).saturating_add(self.total_borrowed as u128);
        if denominator == 0 {
            return 0;
        }
        ((self.total_borrowed as u128)
            .saturating_mul(10_000)
            .checked_div(denominator)
            .unwrap_or(0)
            .min(10_000)) as u32
    }

    /// `supply_rate = borrow_rate * utilization * (1 - reserve_factor)`.
    /// `borrow_rate_bps` comes from the contract, which may use a configured
    /// rate model instead of the pool's own base rate and multiplier.
    pub fn supply_rate_bps(&self, borrow_rate_bps: u32) -> u32 {
        let supply = (borrow_rate_bps as u128)
            .saturating_mul(self.utilization_bps() as u128)
            .saturating_mul((10_000u32.saturating_sub(self.reserve_factor_bps)) as u128)
            / (10_000u128 * 10_000u128);
        supply.min(u32::MAX as u128) as u32
    }
}

/// Decodes the symbol-keyed `PoolState` struct returned by the contract.
pub fn parse_pool_state(value: &ScVal) -> Option<PoolSnapshot> {
    Some(PoolSnapshot {
        total_deposits: scval_u64_field(value, "total_deposits")?,
        total_shares: scval_u64_field(value, "total_shares")?,
        total_borrowed: scval_u64_field(value, "total_borrowed")?,
        base_rate_bps: scval_u64_field(value, "base_rate_bps")? as u32,
        multiplier_bps: scval_u64_field(value, "multiplier_bps")? as u32,
        reserve_factor_bps: scval_u64_field(value, "reserve_factor_bps")? as u32,
        is_paused: scval_bool_field(value, "is_paused").unwrap_or(false),
    })
}

/// Converts a Stellar `G...`/`C...` strkey into a Soroban address argument.
pub fn address_scval(address: &str) -> Option<ScVal> {
    if let Ok(contract) = stellar_strkey::Contract::from_string(address) {
        return Some(ScVal::Address(ScAddress::Contract(ContractId(Hash(
            contract.0,
        )))));
    }
    let public_key = stellar_strkey::ed25519::PublicKey::from_string(address).ok()?;
    let account = stellar_xdr::AccountId(stellar_xdr::PublicKey::PublicKeyTypeEd25519(
        stellar_xdr::Uint256(public_key.0),
    ));
    Some(ScVal::Address(ScAddress::Account(account)))
}

fn strkey_of_scval(value: &ScVal) -> Option<String> {
    match value {
        ScVal::Address(ScAddress::Contract(ContractId(Hash(bytes)))) => {
            Some(stellar_strkey::Contract(*bytes).to_string())
        }
        ScVal::Address(ScAddress::Account(account)) => match &account.0 {
            stellar_xdr::PublicKey::PublicKeyTypeEd25519(key) => {
                Some(stellar_strkey::ed25519::PublicKey(key.0).to_string())
            }
        },
        _ => None,
    }
}

fn amount_of_scval(value: &ScVal) -> Option<u64> {
    match value {
        ScVal::U64(value) => Some(*value),
        ScVal::U32(value) => Some(u64::from(*value)),
        ScVal::I128(stellar_xdr::Int128Parts { hi, lo }) => {
            if *hi != 0 {
                return None;
            }
            Some(*lo)
        }
        _ => None,
    }
}

/// A validated view of the lending call carried by a client-signed envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LendingInvocation {
    pub depositor: String,
    pub asset: String,
    pub amount: u64,
}

/// Confirms the signed XDR contains exactly one invocation of `action` on the
/// configured contract, and returns its validated arguments.
pub fn inspect_lending_invocation(
    xdr: &str,
    contract_id: &str,
    action: &str,
) -> Result<(TransactionEnvelope, LendingInvocation), String> {
    let envelope = crate::xdr::validate_transaction_xdr(xdr).map_err(|e| e.to_string())?;
    let operations = match &envelope {
        TransactionEnvelope::TxV0(v0) => v0.tx.operations.as_slice(),
        TransactionEnvelope::Tx(v1) => v1.tx.operations.as_slice(),
        TransactionEnvelope::TxFeeBump(fee_bump) => {
            let stellar_xdr::FeeBumpTransactionInnerTx::Tx(inner) = &fee_bump.tx.inner_tx;
            inner.tx.operations.as_slice()
        }
    };

    if operations.len() != 1 {
        return Err("signed transaction must contain exactly one operation".to_string());
    }
    let OperationBody::InvokeHostFunction(invoke) = &operations[0].body else {
        return Err("signed transaction must invoke the lending contract".to_string());
    };
    let HostFunction::InvokeContract(InvokeContractArgs {
        contract_address,
        function_name,
        args,
    }) = &invoke.host_function
    else {
        return Err("signed transaction must be a Soroban contract invocation".to_string());
    };

    let ScAddress::Contract(ContractId(Hash(bytes))) = contract_address else {
        return Err("signed transaction targets an unexpected contract".to_string());
    };
    if stellar_strkey::Contract(*bytes).to_string() != contract_id {
        return Err("signed transaction targets an unexpected contract".to_string());
    }
    let expected = ScSymbol(
        action
            .try_into()
            .map_err(|_| "invalid lending action".to_string())?,
    );
    if function_name != &expected {
        return Err(format!("signed transaction must call `{action}`"));
    }

    let args = args.as_slice();
    if args.len() != 3 {
        return Err("signed transaction has unexpected arguments".to_string());
    }
    let invocation = LendingInvocation {
        depositor: strkey_of_scval(&args[0])
            .ok_or_else(|| "depositor argument is not a Stellar address".to_string())?,
        asset: strkey_of_scval(&args[1])
            .ok_or_else(|| "asset argument is not a Stellar address".to_string())?,
        amount: amount_of_scval(&args[2])
            .ok_or_else(|| "amount argument is not an unsigned integer".to_string())?,
    };
    Ok((envelope, invocation))
}

/// Shared read/write client bound to one lending contract and one asset pool.
#[derive(Clone)]
pub struct LendingClient {
    submit: StellarSubmitClient,
    contract_id: String,
    asset: String,
    asset_scval: ScVal,
}

impl LendingClient {
    pub fn new(submit: StellarSubmitClient, asset: &str) -> Result<Self, LendingError> {
        let contract_id = submit
            .contract_id()
            .ok_or(LendingError::NotConfigured)?
            .to_string();
        let asset = asset.trim().to_string();
        let asset_scval = address_scval(&asset).ok_or(LendingError::AssetNotConfigured)?;
        Ok(Self {
            submit,
            contract_id,
            asset,
            asset_scval,
        })
    }

    pub fn asset(&self) -> &str {
        &self.asset
    }

    pub async fn pool_state(&self) -> Result<PoolSnapshot, LendingError> {
        let value = self
            .submit
            .simulate_contract("get_pool_state", vec![self.asset_scval.clone()])
            .await
            .map_err(|e| map_contract_error(&e))?;
        parse_pool_state(&value).ok_or_else(|| {
            LendingError::Unavailable("get_pool_state returned an unknown shape".to_string())
        })
    }

    pub async fn shares_of(&self, wallet: &str) -> Result<u64, LendingError> {
        let wallet_scval = address_scval(wallet)
            .ok_or_else(|| LendingError::Contract(format!("{wallet} is not a Stellar address")))?;
        let value = self
            .submit
            .simulate_contract(
                "get_shares_of",
                vec![self.asset_scval.clone(), wallet_scval],
            )
            .await
            .map_err(|e| map_contract_error(&e))?;
        amount_of_scval(&value)
            .ok_or_else(|| LendingError::Unavailable("get_shares_of returned a non-u64".into()))
    }

    /// Annual borrow rate the contract currently charges, in basis points.
    pub async fn borrow_rate_bps(&self) -> Result<u32, LendingError> {
        let value = self
            .submit
            .simulate_contract("get_current_interest_rate", vec![self.asset_scval.clone()])
            .await
            .map_err(|e| map_contract_error(&e))?;
        amount_of_scval(&value)
            .and_then(|rate| u32::try_from(rate).ok())
            .ok_or_else(|| {
                LendingError::Unavailable("get_current_interest_rate returned a non-u32".into())
            })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PoolStateResponse {
    pub total_deposits: String,
    pub total_borrowed: String,
    /// Utilization as a percentage (0-100).
    pub utilization_rate: f64,
    /// Current deposit (supply) APY as a percentage.
    pub current_apy: f64,
    /// Reserve factor as a percentage.
    pub reserve_factor: f64,
}

impl PoolStateResponse {
    fn new(snapshot: &PoolSnapshot, borrow_rate_bps: u32) -> Self {
        Self {
            total_deposits: snapshot.total_deposits.to_string(),
            total_borrowed: snapshot.total_borrowed.to_string(),
            utilization_rate: f64::from(snapshot.utilization_bps()) / 100.0,
            current_apy: f64::from(snapshot.supply_rate_bps(borrow_rate_bps)) / 100.0,
            reserve_factor: f64::from(snapshot.reserve_factor_bps) / 100.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct LendingTransactionResponse {
    pub id: Uuid,
    #[serde(rename = "type")]
    pub tx_type: String,
    pub amount: String,
    pub timestamp: DateTime<Utc>,
    pub tx_hash: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserLendingDataResponse {
    pub shares: String,
    pub underlying_balance: String,
    pub total_earnings: String,
    pub deposit_history: Vec<LendingTransactionResponse>,
}

#[derive(Debug, Deserialize)]
pub struct DepositRequest {
    pub amount: String,
    pub signed_transaction: String,
}

#[derive(Debug, Deserialize)]
pub struct WithdrawRequest {
    pub shares: String,
    pub signed_transaction: String,
}

fn lending_client(state: &Arc<AppState>) -> Result<&LendingClient, LendingError> {
    state.lending.as_deref().ok_or(LendingError::NotConfigured)
}

fn bad_request(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": message.into() })),
    )
        .into_response()
}

fn db_error(action: &str, error: sqlx::Error) -> Response {
    tracing::error!(error = %error, "Failed to {action}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": format!("Failed to {action}") })),
    )
        .into_response()
}

/// Parses a positive base-unit amount supplied by a client.
fn parse_positive_u64(value: &str, label: &str) -> Result<u64, String> {
    let parsed = value
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("{label} must be a positive integer string"))?;
    if parsed == 0 {
        return Err(format!("{label} must be greater than zero"));
    }
    Ok(parsed)
}

/// Earnings on the part of a position this API recorded. Shares obtained
/// directly from the contract have no known cost, so they add nothing, and a
/// position reduced outside the API has no usable cost basis at all.
fn recorded_earnings(
    snapshot: &PoolSnapshot,
    onchain_shares: u64,
    net_contributed: i128,
    net_shares: i128,
) -> i128 {
    match u64::try_from(net_shares) {
        Ok(tracked) if tracked <= onchain_shares => {
            i128::from(snapshot.assets_for_shares(tracked)) - net_contributed
        }
        _ => 0,
    }
}

/// Returns the amount a withdrawal would release, after contract-equivalent
/// rounding and liquidity checks.
fn withdrawal_amount(snapshot: &PoolSnapshot, shares: u64) -> Result<u64, &'static str> {
    let amount = snapshot.assets_for_shares(shares);
    if amount == 0 {
        return Err("InvalidAmount");
    }
    if amount
        > snapshot
            .total_deposits
            .saturating_sub(snapshot.total_borrowed)
    {
        return Err("InsufficientLiquidity");
    }
    Ok(amount)
}

/// Resolves the authenticated caller to a Stellar account strkey. Signature
/// auth identifies users by hex public key; JWT `sub` may already be a strkey.
fn caller_wallet(ctx: &UserContext) -> Option<String> {
    if stellar_strkey::ed25519::PublicKey::from_string(&ctx.user_id).is_ok() {
        return Some(ctx.user_id.clone());
    }
    let bytes = hex::decode(ctx.user_id.trim_start_matches("0x")).ok()?;
    let key = <[u8; 32]>::try_from(bytes.as_slice()).ok()?;
    Some(stellar_strkey::ed25519::PublicKey(key).to_string())
}

/// GET /api/lending/pool-state
pub async fn get_pool_state(State(state): State<Arc<AppState>>) -> Response {
    let client = match lending_client(&state) {
        Ok(client) => client,
        Err(error) => return error.response(),
    };
    let snapshot = match client.pool_state().await {
        Ok(snapshot) => snapshot,
        Err(error) => return error.response(),
    };
    match client.borrow_rate_bps().await {
        Ok(rate) => Json(PoolStateResponse::new(&snapshot, rate)).into_response(),
        Err(error) => error.response(),
    }
}

/// GET /api/lending/shares/{address}
pub async fn get_user_shares(
    State(state): State<Arc<AppState>>,
    Path(address): Path<String>,
) -> Response {
    if address_scval(&address).is_none() {
        return bad_request("address must be a Stellar G... or C... strkey");
    }
    let client = match lending_client(&state) {
        Ok(client) => client,
        Err(error) => return error.response(),
    };

    let (snapshot, shares) = match client.pool_state().await {
        Ok(snapshot) => match client.shares_of(&address).await {
            Ok(shares) => (snapshot, shares),
            Err(error) => return error.response(),
        },
        Err(error) => return error.response(),
    };

    refresh_pending(&state, client, &address).await;

    let history = match sqlx::query_as::<_, LendingTransactionResponse>(
        r#"
        SELECT id,
               tx_type,
               amount::text AS amount,
               created_at   AS timestamp,
               tx_hash,
               status
        FROM lending_transactions
        WHERE wallet_address = $1 AND asset = $2
        ORDER BY created_at DESC
        LIMIT 100
        "#,
    )
    .bind(&address)
    .bind(client.asset())
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(history) => history,
        Err(error) => return db_error("load lending history", error),
    };

    let recorded: (String, String) = match sqlx::query_as(
        r#"
        SELECT COALESCE(SUM(CASE WHEN tx_type = 'DEPOSIT' THEN amount ELSE -amount END), 0)::text,
               COALESCE(SUM(CASE WHEN tx_type = 'DEPOSIT' THEN shares ELSE -shares END), 0)::text
        FROM lending_transactions
        WHERE wallet_address = $1 AND asset = $2 AND status = 'COMPLETED'
        "#,
    )
    .bind(&address)
    .bind(client.asset())
    .fetch_one(&state.db_pool)
    .await
    {
        Ok(value) => value,
        Err(error) => return db_error("load lending cost basis", error),
    };

    let underlying = snapshot.assets_for_shares(shares);
    let earnings = recorded_earnings(
        &snapshot,
        shares,
        recorded.0.parse().unwrap_or(0),
        recorded.1.parse().unwrap_or(0),
    );

    Json(UserLendingDataResponse {
        shares: shares.to_string(),
        underlying_balance: underlying.to_string(),
        total_earnings: earnings.to_string(),
        deposit_history: history,
    })
    .into_response()
}

/// POST /api/lending/deposit
pub async fn deposit(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Json(request): Json<DepositRequest>,
) -> Response {
    let amount = match parse_positive_u64(&request.amount, "amount") {
        Ok(amount) => amount,
        Err(message) => return bad_request(message),
    };
    if request.signed_transaction.trim().is_empty() {
        return bad_request("signed_transaction is required to authorise a deposit");
    }
    let Some(wallet) = caller_wallet(&ctx) else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "an authenticated wallet is required for deposits" })),
        )
            .into_response();
    };
    let client = match lending_client(&state) {
        Ok(client) => client,
        Err(error) => return error.response(),
    };

    let (envelope, invocation) = match inspect_lending_invocation(
        &request.signed_transaction,
        &client.contract_id,
        "deposit",
    ) {
        Ok(inspected) => inspected,
        Err(message) => return bad_request(message),
    };
    if invocation.depositor != wallet {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "signed transaction depositor does not match the caller" })),
        )
            .into_response();
    }
    if invocation.asset != client.asset() {
        return bad_request("signed transaction targets an unsupported asset");
    }
    if invocation.amount != amount {
        return bad_request("amount does not match the signed transaction");
    }
    let tx_hash = match replay(&state, client, &envelope).await {
        Replay::New(tx_hash) => tx_hash,
        Replay::Answered(response) => return response,
    };

    let snapshot = match client.pool_state().await {
        Ok(snapshot) => snapshot,
        Err(error) => return error.response(),
    };
    if snapshot.is_paused {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "lending pool for this asset is paused" })),
        )
            .into_response();
    }

    let shares = match client.preflight(&envelope).await {
        Ok(shares) => shares,
        Err(error) => return error.response(),
    };
    let operation = Operation {
        tx_hash,
        kind: OperationKind::Deposit,
        amount,
        shares,
    };
    record_and_relay(&state, client, &wallet, operation, &envelope).await
}

/// POST /api/lending/withdraw
pub async fn withdraw(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Json(request): Json<WithdrawRequest>,
) -> Response {
    let shares = match parse_positive_u64(&request.shares, "shares") {
        Ok(shares) => shares,
        Err(message) => return bad_request(message),
    };
    if request.signed_transaction.trim().is_empty() {
        return bad_request("signed_transaction is required to authorise a withdrawal");
    }
    let Some(wallet) = caller_wallet(&ctx) else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "an authenticated wallet is required for withdrawals" })),
        )
            .into_response();
    };
    let client = match lending_client(&state) {
        Ok(client) => client,
        Err(error) => return error.response(),
    };

    let (envelope, invocation) = match inspect_lending_invocation(
        &request.signed_transaction,
        &client.contract_id,
        "withdraw",
    ) {
        Ok(inspected) => inspected,
        Err(message) => return bad_request(message),
    };
    if invocation.depositor != wallet {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "signed transaction depositor does not match the caller" })),
        )
            .into_response();
    }
    if invocation.asset != client.asset() {
        return bad_request("signed transaction targets an unsupported asset");
    }
    if invocation.amount != shares {
        return bad_request("shares do not match the signed transaction");
    }
    let tx_hash = match replay(&state, client, &envelope).await {
        Replay::New(tx_hash) => tx_hash,
        Replay::Answered(response) => return response,
    };

    let snapshot = match client.pool_state().await {
        Ok(snapshot) => snapshot,
        Err(error) => return error.response(),
    };
    if snapshot.is_paused {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "lending pool for this asset is paused" })),
        )
            .into_response();
    }

    let onchain_shares = match client.shares_of(&wallet).await {
        Ok(shares) => shares,
        Err(error) => return error.response(),
    };
    if shares > onchain_shares {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "insufficient shares for withdrawal" })),
        )
            .into_response();
    }
    if let Err(detail) = withdrawal_amount(&snapshot, shares) {
        return LendingError::Contract(detail.to_string()).response();
    }

    let amount = match client.preflight(&envelope).await {
        Ok(amount) => amount,
        Err(error) => return error.response(),
    };
    let operation = Operation {
        tx_hash,
        kind: OperationKind::Withdraw,
        amount,
        shares,
    };
    record_and_relay(&state, client, &wallet, operation, &envelope).await
}

// ── Relaying and tracking ─────────────────────────────────────────────────────

/// How long an unknown transaction may still turn up before it is given up on.
const PENDING_GRACE_SECS: i64 = 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OperationKind {
    Deposit,
    Withdraw,
}

impl OperationKind {
    fn as_str(self) -> &'static str {
        match self {
            OperationKind::Deposit => "DEPOSIT",
            OperationKind::Withdraw => "WITHDRAW",
        }
    }
}

/// One wallet-signed pool operation. The side the caller did not choose is what
/// the contract reported: shares minted, or the amount released.
#[derive(Debug, Clone)]
struct Operation {
    tx_hash: String,
    kind: OperationKind,
    amount: u64,
    shares: u64,
}

impl Operation {
    /// Applies the contract's actual return value once the ledger has it.
    fn settled_with(mut self, contract_result: Option<u64>) -> Self {
        if let Some(value) = contract_result {
            match self.kind {
                OperationKind::Deposit => self.shares = value,
                OperationKind::Withdraw => self.amount = value,
            }
        }
        self
    }

    fn response(&self, status: StatusCode, state: &str) -> Response {
        (
            status,
            Json(json!({
                "tx_hash": self.tx_hash,
                "amount": self.amount.to_string(),
                "shares": self.shares.to_string(),
                "status": state,
            })),
        )
            .into_response()
    }
}

#[derive(sqlx::FromRow)]
struct OperationRow {
    tx_hash: String,
    tx_type: String,
    amount: String,
    shares: String,
    status: String,
    created_at: DateTime<Utc>,
}

impl OperationRow {
    fn operation(&self) -> Operation {
        Operation {
            tx_hash: self.tx_hash.clone(),
            kind: if self.tx_type == "DEPOSIT" {
                OperationKind::Deposit
            } else {
                OperationKind::Withdraw
            },
            amount: self.amount.parse().unwrap_or(0),
            shares: self.shares.parse().unwrap_or(0),
        }
    }
}

const OPERATION_COLUMNS: &str = "tx_hash, tx_type, amount::text AS amount, \
     shares::text AS shares, status, created_at";

impl LendingClient {
    /// Runs the signed transaction through simulation and returns what the
    /// contract would: shares for a deposit, the amount for a withdrawal.
    async fn preflight(&self, envelope: &TransactionEnvelope) -> Result<u64, LendingError> {
        let value = self
            .submit
            .simulate_signed(envelope)
            .await
            .map_err(|e| map_contract_error(&e))?;
        amount_of_scval(&value)
            .filter(|value| *value > 0)
            .ok_or_else(|| {
                LendingError::Unavailable("the lending contract returned a non-u64".into())
            })
    }
}

enum Replay {
    /// Not seen before; carries the transaction's hash.
    New(String),
    Answered(Response),
}

/// Answers a transaction that was already relayed from its record, so a client
/// that lost the first response can safely repeat the request.
async fn replay(
    state: &Arc<AppState>,
    client: &LendingClient,
    envelope: &TransactionEnvelope,
) -> Replay {
    let tx_hash = match client.submit.signed_transaction_hash(envelope) {
        Ok(tx_hash) => tx_hash,
        Err(error) => return Replay::Answered(map_contract_error(&error).response()),
    };
    let row = sqlx::query_as::<_, OperationRow>(&format!(
        "SELECT {OPERATION_COLUMNS} FROM lending_transactions WHERE tx_hash = $1"
    ))
    .bind(&tx_hash)
    .fetch_optional(&state.db_pool)
    .await;

    match row {
        Ok(None) => Replay::New(tx_hash),
        Ok(Some(row)) => {
            let operation = row.operation();
            Replay::Answered(if row.status == "COMPLETED" {
                operation.response(StatusCode::OK, "COMPLETED")
            } else {
                // Relaying again is harmless: the network includes a
                // transaction once, and one it already refused fails again.
                relay(state, client, operation, envelope).await
            })
        }
        Err(error) => Replay::Answered(db_error("load the lending transaction", error)),
    }
}

fn failed_response(tx_hash: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "error": "The transaction failed on the Stellar network. Nothing was moved.",
            "tx_hash": tx_hash,
            "status": "FAILED",
        })),
    )
        .into_response()
}

/// Records the operation before relaying it: an operation that cannot be
/// tracked must not be sent.
async fn record_and_relay(
    state: &Arc<AppState>,
    client: &LendingClient,
    wallet: &str,
    operation: Operation,
    envelope: &TransactionEnvelope,
) -> Response {
    let inserted = sqlx::query(
        r#"
        INSERT INTO lending_transactions
            (wallet_address, asset, tx_type, amount, shares, tx_hash, status)
        VALUES ($1, $2, $3, $4::numeric, $5::numeric, $6, 'PENDING')
        ON CONFLICT (tx_hash) DO NOTHING
        "#,
    )
    .bind(wallet)
    .bind(client.asset())
    .bind(operation.kind.as_str())
    .bind(operation.amount.to_string())
    .bind(operation.shares.to_string())
    .bind(&operation.tx_hash)
    .execute(&state.db_pool)
    .await;
    if let Err(error) = inserted {
        return db_error("record the lending transaction", error);
    }
    relay(state, client, operation, envelope).await
}

/// Sends the transaction and waits for the ledger. An outcome that cannot be
/// established yet is reported as `PENDING`, never as a failure.
async fn relay(
    state: &Arc<AppState>,
    client: &LendingClient,
    operation: Operation,
    envelope: &TransactionEnvelope,
) -> Response {
    let tx_hash = operation.tx_hash.clone();
    match client.submit.send_signed(envelope, &tx_hash).await {
        Ok(()) => {}
        Err(StellarSubmitError::TransactionFailed { detail, .. }) => {
            // Also the answer for a transaction that is already in a ledger.
            return match client.submit.lookup_transaction(&tx_hash).await {
                Ok(TransactionLookup::Succeeded(outcome)) => {
                    let result = outcome.return_value.as_ref().and_then(amount_of_scval);
                    complete(state, operation.settled_with(result)).await
                }
                Ok(_) => {
                    tracing::warn!(tx_hash, detail, "Lending transaction was refused");
                    fail(state, &tx_hash).await;
                    failed_response(&tx_hash)
                }
                Err(_) => operation.response(StatusCode::ACCEPTED, "PENDING"),
            };
        }
        // Explicitly not accepted. The record stays pending, so sending the
        // same transaction again retries it.
        Err(StellarSubmitError::Rpc(detail)) => {
            return LendingError::Unavailable(detail).response()
        }
        // The request may or may not have arrived.
        Err(error) => {
            tracing::warn!(error = %error, tx_hash, "Lending transaction status is unknown");
            return operation.response(StatusCode::ACCEPTED, "PENDING");
        }
    }

    match client.submit.await_signed(&tx_hash).await {
        Ok(outcome) => {
            let result = outcome.return_value.as_ref().and_then(amount_of_scval);
            complete(state, operation.settled_with(result)).await
        }
        Err(StellarSubmitError::TransactionFailed { detail, .. }) => {
            tracing::warn!(tx_hash, detail, "Lending transaction failed on-chain");
            fail(state, &tx_hash).await;
            failed_response(&tx_hash)
        }
        Err(error) => {
            tracing::warn!(error = %error, tx_hash, "Lending transaction is not confirmed yet");
            operation.response(StatusCode::ACCEPTED, "PENDING")
        }
    }
}

async fn complete(state: &Arc<AppState>, operation: Operation) -> Response {
    if let Err(error) = sqlx::query(
        "UPDATE lending_transactions \
         SET status = 'COMPLETED', amount = $2::numeric, shares = $3::numeric WHERE tx_hash = $1",
    )
    .bind(&operation.tx_hash)
    .bind(operation.amount.to_string())
    .bind(operation.shares.to_string())
    .execute(&state.db_pool)
    .await
    {
        // It is on-chain; the record stays pending and is settled on the next read.
        tracing::error!(error = %error, tx_hash = operation.tx_hash, "Failed to settle lending record");
    }
    operation.response(StatusCode::OK, "COMPLETED")
}

async fn fail(state: &Arc<AppState>, tx_hash: &str) {
    if let Err(error) =
        sqlx::query("UPDATE lending_transactions SET status = 'FAILED' WHERE tx_hash = $1")
            .bind(tx_hash)
            .execute(&state.db_pool)
            .await
    {
        tracing::error!(error = %error, tx_hash, "Failed to mark lending record as failed");
    }
}

/// Settles the wallet's pending records from the network. Best effort: a record
/// that cannot be checked now simply stays pending.
async fn refresh_pending(state: &Arc<AppState>, client: &LendingClient, wallet: &str) {
    let rows = match sqlx::query_as::<_, OperationRow>(&format!(
        "SELECT {OPERATION_COLUMNS} FROM lending_transactions \
         WHERE wallet_address = $1 AND asset = $2 AND status = 'PENDING' \
         ORDER BY created_at LIMIT 10"
    ))
    .bind(wallet)
    .bind(client.asset())
    .fetch_all(&state.db_pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(error = %error, "Failed to load pending lending records");
            return;
        }
    };

    for row in rows {
        match client.submit.lookup_transaction(&row.tx_hash).await {
            Ok(TransactionLookup::Succeeded(outcome)) => {
                let result = outcome.return_value.as_ref().and_then(amount_of_scval);
                complete(state, row.operation().settled_with(result)).await;
            }
            Ok(TransactionLookup::Failed(_)) => fail(state, &row.tx_hash).await,
            Ok(TransactionLookup::NotFound {
                oldest_ledger_close_time,
            }) => {
                if never_landed(row.created_at, Utc::now(), oldest_ledger_close_time) {
                    fail(state, &row.tx_hash).await;
                }
            }
            Err(error) => {
                tracing::warn!(error = %error, "Failed to check a pending lending transaction");
                return;
            }
        }
    }
}

/// Absence only proves a transaction never landed when it had ample time to and
/// the RPC's history reaches back to when it was sent.
fn never_landed(
    sent_at: DateTime<Utc>,
    now: DateTime<Utc>,
    oldest_ledger_close_time: Option<i64>,
) -> bool {
    (now - sent_at).num_seconds() > PENDING_GRACE_SECS
        && oldest_ledger_close_time.is_some_and(|oldest| oldest < sent_at.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stellar_xdr::{ScMap, ScMapEntry};

    fn symbol(value: &str) -> ScVal {
        ScVal::Symbol(ScSymbol(value.try_into().unwrap()))
    }

    fn pool_state_map() -> ScVal {
        ScVal::Map(Some(ScMap(
            vec![
                ScMapEntry {
                    key: symbol("total_deposits"),
                    val: ScVal::U64(10_000),
                },
                ScMapEntry {
                    key: symbol("total_shares"),
                    val: ScVal::U64(9_000),
                },
                ScMapEntry {
                    key: symbol("total_borrowed"),
                    val: ScVal::U64(5_000),
                },
                ScMapEntry {
                    key: symbol("base_rate_bps"),
                    val: ScVal::U32(100),
                },
                ScMapEntry {
                    key: symbol("multiplier_bps"),
                    val: ScVal::U32(2_000),
                },
                ScMapEntry {
                    key: symbol("reserve_factor_bps"),
                    val: ScVal::U32(1_000),
                },
                ScMapEntry {
                    key: symbol("is_paused"),
                    val: ScVal::Bool(false),
                },
            ]
            .try_into()
            .unwrap(),
        )))
    }

    fn snapshot(total_deposits: u64, total_shares: u64, total_borrowed: u64) -> PoolSnapshot {
        PoolSnapshot {
            total_deposits,
            total_shares,
            total_borrowed,
            base_rate_bps: 100,
            multiplier_bps: 2_000,
            reserve_factor_bps: 1_000,
            is_paused: false,
        }
    }

    #[test]
    fn parses_a_contract_pool_state_map() {
        let snapshot = parse_pool_state(&pool_state_map()).expect("valid pool state");
        assert_eq!(snapshot.total_deposits, 10_000);
        assert_eq!(snapshot.total_shares, 9_000);
        assert_eq!(snapshot.utilization_bps(), 5_000);
        assert_eq!(snapshot.supply_rate_bps(1_100), 495);
        // A steeper rate from the contract's rate model carries through.
        assert_eq!(snapshot.supply_rate_bps(4_000), 1_800);
        assert!(!snapshot.is_paused);
    }

    #[test]
    fn rejects_values_that_are_not_a_pool_state() {
        assert!(parse_pool_state(&ScVal::U64(1)).is_none());
    }

    #[test]
    fn share_conversions_match_the_contract_rounding() {
        let snapshot = snapshot(1_000, 500, 0);
        assert_eq!(snapshot.shares_for_deposit(100), 50);
        assert_eq!(snapshot.assets_for_shares(50), 100);
        assert_eq!(snapshot.assets_for_shares(0), 0);
    }

    #[test]
    fn empty_pool_converts_one_to_one() {
        let snapshot = snapshot(0, 0, 0);
        assert_eq!(snapshot.shares_for_deposit(250), 250);
        assert_eq!(snapshot.assets_for_shares(250), 0);
    }

    #[test]
    fn parses_stellar_addresses() {
        let account = stellar_strkey::ed25519::PublicKey([0_u8; 32]).to_string();
        let contract = stellar_strkey::Contract([0_u8; 32]).to_string();
        assert!(matches!(
            address_scval(&account),
            Some(ScVal::Address(ScAddress::Account(_)))
        ));
        assert!(matches!(
            address_scval(&contract),
            Some(ScVal::Address(ScAddress::Contract(_)))
        ));
        assert!(address_scval("USDC").is_none());
    }

    #[test]
    fn rejects_invalid_amounts() {
        assert_eq!(
            parse_positive_u64("0", "amount"),
            Err("amount must be greater than zero".to_string())
        );
        assert_eq!(
            parse_positive_u64("-1", "amount"),
            Err("amount must be a positive integer string".to_string())
        );
        assert_eq!(parse_positive_u64("250", "amount"), Ok(250));
    }

    #[test]
    fn rejects_withdrawal_that_exceeds_available_liquidity() {
        // 10 is borrowed, so only 90 of the 100 deposited units are liquid.
        let snapshot = snapshot(100, 100, 90);
        assert_eq!(withdrawal_amount(&snapshot, 10), Ok(10));
        assert_eq!(
            withdrawal_amount(&snapshot, 20),
            Err("InsufficientLiquidity")
        );
        assert_eq!(withdrawal_amount(&snapshot, 0), Err("InvalidAmount"));
    }

    #[test]
    fn maps_contract_errors_to_client_statuses() {
        assert_eq!(
            contract_error_status("HostError: Error(Contract, #25)"),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            contract_error_status("HostError: Error(Contract, #4)"),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            contract_error_status("HostError: Error(Contract, #8)"),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(contract_error_status("PoolPaused"), StatusCode::CONFLICT);
        assert_eq!(contract_error_status("Unauthorized"), StatusCode::FORBIDDEN);
    }

    #[test]
    fn extracts_contract_error_detail_from_horizon_rejection() {
        let error = StellarSubmitError::Rejected(json!({
            "status": 400,
            "detail": "tx_failed: Error(Contract, #4)"
        }));
        assert_eq!(
            contract_error_detail(&error),
            "tx_failed: Error(Contract, #4)"
        );
    }

    #[test]
    fn contract_refusals_differ_from_an_unreachable_network() {
        let refused = map_contract_error(&StellarSubmitError::Simulation(
            "HostError: Error(Contract, #9)\nEvent log (newest first): ...".to_string(),
        ));
        assert_eq!(
            refused.response().status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert!(!refused.to_string().contains("Event log"));

        let unreachable = map_contract_error(&StellarSubmitError::Network("refused".to_string()));
        assert_eq!(unreachable.response().status(), StatusCode::BAD_GATEWAY);
    }

    #[test]
    fn earnings_cover_only_the_recorded_part_of_a_position() {
        let snapshot = snapshot(1_200, 1_000, 0);
        // 100 shares bought for 100 are now worth 120.
        assert_eq!(recorded_earnings(&snapshot, 100, 100, 100), 20);
        // Another 400 shares came from outside the API.
        assert_eq!(recorded_earnings(&snapshot, 500, 100, 100), 20);
        // Shares were withdrawn outside the API: no cost basis is left.
        assert_eq!(recorded_earnings(&snapshot, 50, 100, 100), 0);
        assert_eq!(recorded_earnings(&snapshot, 500, 0, 0), 0);
        // Fully withdrawn through the API at a profit.
        assert_eq!(recorded_earnings(&snapshot, 0, -20, 0), 20);
    }

    #[test]
    fn a_missing_transaction_is_only_failed_when_absence_is_conclusive() {
        let now = Utc::now();
        let long_ago = now - chrono::Duration::hours(3);
        let covered = Some(long_ago.timestamp() - 60);
        assert!(never_landed(long_ago, now, covered));
        assert!(!never_landed(now, now, covered));
        assert!(!never_landed(long_ago, now, Some(now.timestamp())));
        assert!(!never_landed(long_ago, now, None));
    }

    #[test]
    fn rejects_xdr_that_is_not_a_lending_call() {
        let error = inspect_lending_invocation("not-xdr", "CAAAA", "deposit").unwrap_err();
        assert!(!error.is_empty());
    }
}
