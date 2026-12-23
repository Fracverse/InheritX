//! Review, details and on-chain activation of Business Succession plans.
//!
//!   GET  /api/businesses/{id}/succession-review            — the saved draft, ready to review
//!   GET  /api/business-succession-plans/{id}               — one plan and what the caller may do
//!   POST /api/business-succession-plans/{id}/activate      — confirm the owner's signed transaction
//!   POST /api/business-succession-plans/{id}/withdraw      — cancel a submitted plan and edit it again
//!
//! A plan becomes active only after this backend has itself found the owner's
//! successful `activate_business_plan` transaction through Soroban RPC and
//! matched its contract, function, owner, plan reference and configuration
//! hash. Nothing the client says about the transaction is trusted.

use crate::api::AppState;
use crate::auth::UserContext;
use crate::business_access::{caller_wallet, AccessError, Permission, Role};
use crate::stellar_submit::{StellarSubmitClient, StellarSubmitError};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use stellar_xdr::{
    AccountId, ContractId, FeeBumpTransactionInnerTx, HostFunction, OperationBody, PublicKey,
    ScAddress, ScBytes, ScVal, TransactionEnvelope, Uint256,
};
use uuid::Uuid;

/// Entrypoint in contracts/inheritance-contract that records an activation.
const ACTIVATE_FUNCTION: &str = "activate_business_plan";

const CONDITIONS: [&str; 5] = [
    "owner_death",
    "incapacity",
    "inactivity",
    "scheduled",
    "manual",
];

#[derive(Debug, sqlx::FromRow)]
struct PlanRow {
    id: Uuid,
    owner_wallet: String,
    business_id: Uuid,
    configuration: Value,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    activated_at: Option<DateTime<Utc>>,
    activation_tx_hash: Option<String>,
    activation_contract_id: Option<String>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct BusinessSummary {
    id: Uuid,
    name: String,
    description: String,
    industry: String,
    registration_number: String,
    country: String,
    address: String,
    website: String,
    status: String,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct AssetSummary {
    id: Uuid,
    name: String,
    category: String,
    description: String,
    declared_legal_owner: Option<String>,
    ownership_share_bps: Option<i32>,
    /// Decimal string, so large valuations are not rounded through a float.
    estimated_value: Option<String>,
    currency: Option<String>,
    verification_status: String,
    /// False once the asset has been removed from the business.
    available: bool,
    /// True when another live plan already depends on the asset.
    committed_elsewhere: bool,
}

/// Something the owner must fix before the plan can be activated. `section`
/// names the part of the plan it belongs to, so a client can link to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Requirement {
    section: &'static str,
    message: String,
}

fn requirement(section: &'static str, message: impl Into<String>) -> Requirement {
    Requirement {
        section,
        message: message.into(),
    }
}

fn rejected(status: StatusCode, message: &'static str) -> AccessError {
    AccessError::Rejected(status, message)
}

// ── Commitments ───────────────────────────────────────────────────────────────

/// JSON with object keys sorted and no whitespace, so the same configuration
/// always hashes the same. Mirrored by `canonicalJson` in
/// frontend/app/lib/stellar/businessPlanCommitment.ts.
fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<_, _> = map.iter().collect();
            let fields: Vec<_> = sorted
                .into_iter()
                .map(|(key, value)| {
                    format!("{}:{}", Value::from(key.as_str()), canonical_json(value))
                })
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(items) => {
            let items: Vec<_> = items.iter().map(canonical_json).collect();
            format!("[{}]", items.join(","))
        }
        other => other.to_string(),
    }
}

/// Opaque on-chain reference of a plan: its id is not published.
fn plan_reference(plan_id: Uuid) -> [u8; 32] {
    Sha256::digest(format!("inheritx:business-succession-plan:{plan_id}")).into()
}

/// Commits to the exact configuration. The unpublished plan id is part of the
/// input, so names and emails cannot be guessed from the public hash.
fn configuration_hash(plan_id: Uuid, business_id: Uuid, configuration: &Value) -> [u8; 32] {
    Sha256::digest(canonical_json(&json!({
        "plan_id": plan_id,
        "business_id": business_id,
        "configuration": configuration,
    })))
    .into()
}

// ── Requirements ──────────────────────────────────────────────────────────────

fn asset_ids(configuration: &Value) -> Vec<Uuid> {
    configuration["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| Uuid::parse_str(id.as_str()?).ok())
        .collect()
}

/// Requirements that depend only on the configuration itself.
fn configuration_requirements(configuration: &Value, today: NaiveDate) -> Vec<Requirement> {
    let mut missing = Vec::new();
    let empty = Vec::new();

    let assets = configuration["assets"].as_array().unwrap_or(&empty);
    if assets.is_empty() {
        missing.push(requirement("assets", "Select at least one business asset."));
    }

    let successors = configuration["successors"].as_array().unwrap_or(&empty);
    if successors.is_empty() {
        missing.push(requirement(
            "successors",
            "Designate at least one successor.",
        ));
    }
    let mut emails = HashSet::new();
    let mut total = 0;
    for (index, successor) in successors.iter().enumerate() {
        let text = |key: &str| successor[key].as_str().unwrap_or_default().trim();
        let label = match text("name") {
            "" => format!("Successor {}", index + 1),
            name => name.to_string(),
        };
        if text("name").is_empty() {
            missing.push(requirement("successors", format!("{label} needs a name.")));
        }
        let email = text("email").to_lowercase();
        let valid = email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && domain.contains('.')
                && domain.split('.').all(|part| !part.is_empty())
                && !email.contains(char::is_whitespace)
        });
        if !valid {
            missing.push(requirement(
                "successors",
                format!("{label} needs a valid email address."),
            ));
        } else if !emails.insert(email) {
            missing.push(requirement(
                "successors",
                format!("{label} has the same email address as another successor."),
            ));
        }
        let wallet = text("wallet");
        if !wallet.is_empty() && stellar_strkey::ed25519::PublicKey::from_string(wallet).is_err() {
            missing.push(requirement(
                "successors",
                format!("{label} has an invalid wallet address."),
            ));
        }
        match successor["allocation"].as_i64() {
            Some(share) if (1..=100).contains(&share) => total += share,
            _ => missing.push(requirement(
                "allocations",
                format!("{label} needs a whole allocation between 1% and 100%."),
            )),
        }
    }
    if !successors.is_empty() && total != 100 {
        missing.push(requirement(
            "allocations",
            format!("Allocations total {total}%. They must total 100%."),
        ));
    }

    // Optional split of individual assets; without it the shares above apply.
    if let Some(splits) = configuration["assetAllocations"].as_object() {
        for asset in assets.iter().filter_map(Value::as_str) {
            let Some(split) = splits.get(asset) else {
                continue;
            };
            let amounts = split["amounts"].as_object();
            let sum: f64 = amounts
                .into_iter()
                .flat_map(|amounts| amounts.values())
                .filter_map(Value::as_f64)
                .sum();
            if split["mode"] == "quantity" {
                if sum <= 0.0 {
                    missing.push(requirement(
                        "allocations",
                        "An asset split by quantity has no units assigned.",
                    ));
                }
            } else if (sum - 100.0).abs() > 1e-6 {
                missing.push(requirement(
                    "allocations",
                    format!("An asset's own allocation totals {sum}%. It must total 100%."),
                ));
            }
        }
    }

    let condition = configuration["condition"].as_str().unwrap_or_default();
    if !CONDITIONS.contains(&condition) {
        missing.push(requirement("conditions", "Choose a succession condition."));
    }
    if condition == "inactivity"
        && !configuration["inactivityDays"]
            .as_i64()
            .is_some_and(|days| (1..=3650).contains(&days))
    {
        missing.push(requirement(
            "conditions",
            "Set an inactivity period between 1 and 3650 days.",
        ));
    }
    if condition == "scheduled"
        && !configuration["scheduledDate"]
            .as_str()
            .and_then(|date| date.parse::<NaiveDate>().ok())
            .is_some_and(|date| date >= today)
    {
        missing.push(requirement(
            "conditions",
            "Choose a succession date that has not passed.",
        ));
    }

    if !configuration["guardianCount"]
        .as_i64()
        .is_some_and(|count| (1..=5).contains(&count))
    {
        missing.push(requirement(
            "guardians",
            "Require between one and five guardian confirmations.",
        ));
    }
    missing
}

/// Every mandatory requirement still unresolved, including the current state
/// of the business and its assets.
fn unresolved_requirements(
    configuration: &Value,
    business: &BusinessSummary,
    assets: &[AssetSummary],
) -> Vec<Requirement> {
    let mut missing = configuration_requirements(configuration, Utc::now().date_naive());
    if business.status != "verified" {
        missing.push(requirement(
            "business",
            "The business must be verified before activating a plan.",
        ));
    }
    let selected = configuration["assets"].as_array().map_or(0, Vec::len);
    if assets.len() < selected {
        missing.push(requirement(
            "assets",
            "A selected asset is not registered to this business.",
        ));
    }
    for asset in assets {
        let problem = if !asset.available {
            "has been removed from the business"
        } else if asset.verification_status != "verified" {
            "has not completed verification"
        } else if asset.committed_elsewhere {
            "is already part of another active plan"
        } else {
            continue;
        };
        missing.push(requirement("assets", format!("{} {problem}.", asset.name)));
    }
    missing
}

// ── Queries ───────────────────────────────────────────────────────────────────

async fn fetch_plan(
    conn: &mut PgConnection,
    plan_id: Uuid,
    lock: bool,
) -> Result<PlanRow, AccessError> {
    let mut sql = "SELECT id, owner_wallet, business_id, configuration, status, \
         created_at, updated_at, activated_at, activation_tx_hash, activation_contract_id \
         FROM business_succession_plans WHERE id = $1"
        .to_string();
    if lock {
        sql.push_str(" FOR UPDATE");
    }
    sqlx::query_as(&sql)
        .bind(plan_id)
        .fetch_optional(conn)
        .await?
        .ok_or(rejected(StatusCode::NOT_FOUND, "Plan not found"))
}

async fn fetch_role(
    conn: &mut PgConnection,
    business_id: Uuid,
    wallet: &str,
) -> Result<Option<Role>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT role FROM business_collaborators \
         WHERE business_id = $1 AND wallet_address = $2 AND status = 'active'",
    )
    .bind(business_id)
    .bind(wallet)
    .fetch_optional(conn)
    .await
}

/// The business and selected assets as they are now. `plan_id` is the plan
/// being looked at, which does not conflict with itself.
async fn fetch_context(
    conn: &mut PgConnection,
    business_id: Uuid,
    plan_id: Option<Uuid>,
    configuration: &Value,
) -> Result<(BusinessSummary, Vec<AssetSummary>), sqlx::Error> {
    let business = sqlx::query_as(
        "SELECT id, name, description, industry, registration_number, country, address, \
                website, status \
         FROM businesses WHERE id = $1",
    )
    .bind(business_id)
    .fetch_one(&mut *conn)
    .await?;
    let assets = sqlx::query_as(
        "SELECT a.id, a.name, a.category, a.description, a.declared_legal_owner, \
                a.ownership_share_bps, a.estimated_value::text AS estimated_value, a.currency, \
                a.verification_status, a.removed_at IS NULL AS available, \
                (EXISTS (SELECT 1 FROM business_asset_plans ap JOIN plans p ON p.id = ap.plan_id \
                         WHERE ap.asset_id = a.id \
                           AND lower(p.status) NOT IN ('paid_out', 'deactivated', 'cancelled')) \
                 OR EXISTS (SELECT 1 FROM business_succession_plans s \
                            WHERE s.business_id = a.business_id AND s.status = 'active' \
                              AND s.id IS DISTINCT FROM $3 \
                              AND s.configuration->'assets' ? a.id::text)) AS committed_elsewhere \
         FROM business_assets a \
         WHERE a.business_id = $1 AND a.id = ANY($2) \
         ORDER BY a.name, a.id",
    )
    .bind(business_id)
    .bind(asset_ids(configuration))
    .bind(plan_id)
    .fetch_all(conn)
    .await?;
    Ok((business, assets))
}

/// What one caller may see of a plan and do with it now.
async fn plan_view(
    conn: &mut PgConnection,
    client: &StellarSubmitClient,
    plan: &PlanRow,
    role: Role,
    wallet: &str,
) -> Result<Value, sqlx::Error> {
    let (business, assets) =
        fetch_context(conn, plan.business_id, Some(plan.id), &plan.configuration).await?;
    let submitted = matches!(plan.status.as_str(), "submitted" | "pending_approval");
    let mut unresolved = if submitted {
        unresolved_requirements(&plan.configuration, &business, &assets)
    } else {
        Vec::new()
    };
    if submitted {
        let required_guardians = plan.configuration["guardianCount"].as_i64().unwrap_or(0);
        let assigned_guardians: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM business_succession_guardians
             WHERE business_id = $1 AND plan_id = $2
               AND invitation_status NOT IN ('revoked', 'declined')",
        )
        .bind(plan.business_id)
        .bind(plan.id)
        .fetch_one(&mut *conn)
        .await?;
        if required_guardians > 0 && assigned_guardians < required_guardians {
            unresolved.push(requirement(
                "guardians",
                format!("Assign at least {required_guardians} guardians to this plan."),
            ));
        }
        let approval_met: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM business_succession_approval_requests
                WHERE plan_id = $1 AND status = 'approved'
                  AND completed_at <= expires_at
             )",
        )
        .bind(plan.id)
        .fetch_one(&mut *conn)
        .await?;
        if !approval_met {
            unresolved.push(requirement(
                "guardians",
                "The required guardian approvals must be recorded before activation.",
            ));
        }
    }
    let mut actions = Vec::new();
    if submitted && role == Role::Owner && plan.owner_wallet == wallet {
        if unresolved.is_empty() {
            actions.push("activate");
        }
        actions.push("withdraw");
    }
    let activation_attempts =
        sqlx::query_as::<_, (Uuid, String, String, DateTime<Utc>, Option<String>)>(
            "SELECT id, transaction_hash, status, created_at, failure_reason
         FROM business_plan_activation_attempts
         WHERE plan_id = $1 ORDER BY created_at DESC, id DESC",
        )
        .bind(plan.id)
        .fetch_all(&mut *conn)
        .await?;
    Ok(json!({
        "id": plan.id,
        "business_id": plan.business_id,
        "configuration": plan.configuration,
        "status": plan.status,
        "created_at": plan.created_at,
        "updated_at": plan.updated_at,
        "activated_at": plan.activated_at,
        "activation_tx_hash": plan.activation_tx_hash,
        "activation_contract_id": plan.activation_contract_id,
        "business": business,
        "assets": assets,
        "unresolved_requirements": unresolved,
        "permitted_actions": actions,
        "activation": {
            // Null until an operator configures the deployed contract.
            "contract_id": client.contract_id(),
            "network_passphrase": client.network_passphrase(),
            "plan_reference": hex::encode(plan_reference(plan.id)),
            "configuration_hash": hex::encode(configuration_hash(
                plan.id, plan.business_id, &plan.configuration)),
            "attempts": activation_attempts.into_iter().map(|(id, transaction_hash, status, created_at, failure_reason)| {
                json!({
                    "id": id,
                    "transaction_hash": transaction_hash,
                    "status": status,
                    "created_at": created_at,
                    "failure_reason": failure_reason,
                })
            }).collect::<Vec<_>>(),
        },
    }))
}

/// The plan and the caller's role. Outsiders get the same answer as for a plan
/// that does not exist.
async fn authorized_plan(
    conn: &mut PgConnection,
    plan_id: Uuid,
    wallet: &str,
    lock: bool,
) -> Result<(PlanRow, Role), AccessError> {
    let plan = fetch_plan(conn, plan_id, lock).await?;
    let role = fetch_role(conn, plan.business_id, wallet)
        .await?
        .filter(|role| role.can(Permission::ViewSuccession))
        .ok_or(rejected(StatusCode::NOT_FOUND, "Plan not found"))?;
    Ok((plan, role))
}

fn require_plan_owner(plan: &PlanRow, role: Role, wallet: &str) -> Result<(), AccessError> {
    if role == Role::Owner && plan.owner_wallet == wallet {
        Ok(())
    } else {
        Err(rejected(
            StatusCode::FORBIDDEN,
            "Only the business owner who submitted this plan can do this",
        ))
    }
}

// ── Handlers ──────────────────────────────────────────────────────────────────

/// GET /api/businesses/{business_id}/succession-review
pub async fn review_draft(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> Result<Response, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let mut conn = state.db_pool.acquire().await?;
    if fetch_role(&mut conn, business_id, &wallet).await? != Some(Role::Owner) {
        return Err(rejected(
            StatusCode::FORBIDDEN,
            "Only the business owner can review this plan",
        ));
    }
    let configuration: Value = sqlx::query_scalar(
        "SELECT draft FROM business_succession_drafts WHERE business_id = $1 AND owner_wallet = $2",
    )
    .bind(business_id)
    .bind(&wallet)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(rejected(
        StatusCode::NOT_FOUND,
        "There is no saved draft to review",
    ))?;
    let (business, assets) = fetch_context(&mut conn, business_id, None, &configuration).await?;
    let unresolved = unresolved_requirements(&configuration, &business, &assets);
    Ok(Json(json!({
        "configuration": configuration,
        "business": business,
        "assets": assets,
        "unresolved_requirements": unresolved,
    }))
    .into_response())
}

/// GET /api/business-succession-plans/{plan_id}
pub async fn get_plan(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(plan_id): Path<Uuid>,
) -> Result<Response, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let mut conn = state.db_pool.acquire().await?;
    let (plan, role) = authorized_plan(&mut conn, plan_id, &wallet, false).await?;
    Ok(
        Json(plan_view(&mut conn, &state.stellar_submit, &plan, role, &wallet).await?)
            .into_response(),
    )
}

/// POST /api/business-succession-plans/{plan_id}/withdraw — cancels a plan that
/// was never activated and puts its configuration back as an editable draft,
/// unless the owner has already started another one.
pub async fn withdraw_plan(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(plan_id): Path<Uuid>,
) -> Result<Response, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let mut tx = state.db_pool.begin().await?;
    let (plan, role) = authorized_plan(&mut tx, plan_id, &wallet, true).await?;
    require_plan_owner(&plan, role, &wallet)?;
    if !matches!(plan.status.as_str(), "submitted" | "pending_approval") {
        return Err(rejected(
            StatusCode::CONFLICT,
            "Only a submitted plan can be withdrawn",
        ));
    }
    sqlx::query(
        "UPDATE business_succession_plans SET status = 'cancelled', updated_at = now() \
         WHERE id = $1",
    )
    .bind(plan_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO business_succession_drafts (owner_wallet, business_id, draft) \
         VALUES ($1, $2, $3) ON CONFLICT (owner_wallet, business_id) DO NOTHING",
    )
    .bind(&wallet)
    .bind(plan.business_id)
    .bind(&plan.configuration)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "id": plan_id, "status": "cancelled" })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct ActivateRequest {
    pub transaction_hash: String,
}

/// POST /api/business-succession-plans/{plan_id}/activate
///
/// Safe to repeat: the client calls it again while the transaction is still
/// being confirmed, or after losing the first response.
pub async fn activate_plan(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(plan_id): Path<Uuid>,
    Json(request): Json<ActivateRequest>,
) -> Result<Response, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let tx_hash = request.transaction_hash.trim().to_lowercase();
    if tx_hash.len() != 64 || hex::decode(&tx_hash).is_err() {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Enter a valid transaction hash",
        ));
    }

    let mut conn = state.db_pool.acquire().await?;
    let (plan, role) = authorized_plan(&mut conn, plan_id, &wallet, false).await?;
    if let Some(answer) =
        activation_blocker(&mut conn, &state, &plan, role, &wallet, &tx_hash).await?
    {
        return Ok(answer);
    }
    sqlx::query(
        "INSERT INTO business_plan_activation_attempts
            (plan_id, owner_wallet, transaction_hash, status)
         VALUES ($1, $2, $3, 'pending')
         ON CONFLICT (plan_id, transaction_hash) DO UPDATE
         SET updated_at = NOW()
         WHERE business_plan_activation_attempts.status = 'pending'",
    )
    .bind(plan_id)
    .bind(&wallet)
    .bind(&tx_hash)
    .execute(&mut *conn)
    .await?;
    // Do not hold a pooled connection while waiting for the network.
    drop(conn);

    let client = &state.stellar_submit;
    let (Some(contract), Some(contract_id)) = (client.contract(), client.contract_id()) else {
        sqlx::query(
            "UPDATE business_plan_activation_attempts
             SET status = 'failed', failure_reason = 'activation contract is not configured',
                 updated_at = NOW()
             WHERE plan_id = $1 AND transaction_hash = $2 AND status = 'pending'",
        )
        .bind(plan_id)
        .bind(&tx_hash)
        .execute(&state.db_pool)
        .await?;
        return Err(rejected(
            StatusCode::SERVICE_UNAVAILABLE,
            "On-chain activation is not configured on this server",
        ));
    };
    let transaction = match client.confirmed_transaction(&tx_hash).await {
        Ok(Some(transaction)) => transaction,
        Ok(None) => {
            return Ok((
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "The network has not confirmed this transaction yet. The plan is not active.",
                    "code": "transaction_pending",
                })),
            )
                .into_response())
        }
        Err(StellarSubmitError::TransactionFailed { .. }) => {
            sqlx::query(
                "UPDATE business_plan_activation_attempts
                 SET status = 'failed', failure_reason = 'transaction failed on the network',
                     updated_at = NOW()
                 WHERE plan_id = $1 AND transaction_hash = $2 AND status = 'pending'",
            )
            .bind(plan_id)
            .bind(&tx_hash)
            .execute(&state.db_pool)
            .await?;
            return Err(rejected(
                StatusCode::UNPROCESSABLE_ENTITY,
                "The transaction failed on the network. The plan was not activated",
            ))
        }
        Err(error) => {
            tracing::error!(%error, %plan_id, "Could not verify a plan activation");
            return Err(rejected(
                StatusCode::BAD_GATEWAY,
                "The transaction could not be verified. The plan was not activated",
            ));
        }
    };

    // Re-read under locks: the plan, the caller's role or an asset may have
    // changed meanwhile. The business lock serialises activations that would
    // commit the same asset twice.
    let mut tx = state.db_pool.begin().await?;
    sqlx::query("SELECT 1 FROM businesses WHERE id = $1 FOR UPDATE")
        .bind(plan.business_id)
        .execute(&mut *tx)
        .await?;
    let (mut plan, role) = authorized_plan(&mut tx, plan_id, &wallet, true).await?;
    if let Some(answer) =
        activation_blocker(&mut tx, &state, &plan, role, &wallet, &tx_hash).await?
    {
        return Ok(answer);
    }
    let hash = configuration_hash(plan.id, plan.business_id, &plan.configuration);
    if !activates_plan(
        &transaction.envelope,
        contract,
        &plan.owner_wallet,
        plan_reference(plan.id),
        hash,
    ) {
        sqlx::query(
            "UPDATE business_plan_activation_attempts
             SET status = 'failed',
                 failure_reason = 'transaction does not activate the reviewed plan',
                 updated_at = NOW()
             WHERE plan_id = $1 AND transaction_hash = $2 AND status = 'pending'",
        )
        .bind(plan_id)
        .bind(&tx_hash)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Err(rejected(
            StatusCode::UNPROCESSABLE_ENTITY,
            "This transaction does not activate the reviewed plan. The plan was not activated",
        ));
    }
    let activated_at = transaction
        .closed_at
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .unwrap_or_else(Utc::now);
    plan.updated_at = sqlx::query_scalar(
        "UPDATE business_succession_plans \
         SET status = 'active', activated_at = $2, activation_tx_hash = $3, \
             activation_contract_id = $4, configuration_hash = $5, updated_at = now() \
         WHERE id = $1 RETURNING updated_at",
    )
    .bind(plan_id)
    .bind(activated_at)
    .bind(&tx_hash)
    .bind(contract_id)
    .bind(hex::encode(hash))
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE business_plan_activation_attempts
         SET status = 'confirmed', failure_reason = NULL, updated_at = NOW()
         WHERE plan_id = $1 AND transaction_hash = $2",
    )
    .bind(plan_id)
    .bind(&tx_hash)
    .execute(&mut *tx)
    .await?;
    plan.status = "active".to_string();
    plan.activated_at = Some(activated_at);
    plan.activation_tx_hash = Some(tx_hash);
    plan.activation_contract_id = Some(contract_id.to_string());
    let view = plan_view(&mut tx, client, &plan, role, &wallet).await?;
    tx.commit().await?;
    Ok(Json(view).into_response())
}

/// The final answer when activation cannot go ahead (or already happened with
/// this very transaction), or `None` when it can.
async fn activation_blocker(
    conn: &mut PgConnection,
    state: &AppState,
    plan: &PlanRow,
    role: Role,
    wallet: &str,
    tx_hash: &str,
) -> Result<Option<Response>, AccessError> {
    require_plan_owner(plan, role, wallet)?;
    if plan.status == "active" && plan.activation_tx_hash.as_deref() == Some(tx_hash) {
        let view = plan_view(conn, &state.stellar_submit, plan, role, wallet).await?;
        return Ok(Some(Json(view).into_response()));
    }
    if !matches!(plan.status.as_str(), "submitted" | "pending_approval") {
        return Err(rejected(
            StatusCode::CONFLICT,
            "Only a submitted plan can be activated",
        ));
    }
    let (business, assets) =
        fetch_context(conn, plan.business_id, Some(plan.id), &plan.configuration).await?;
    let mut unresolved = unresolved_requirements(&plan.configuration, &business, &assets);
    let required_guardians = plan.configuration["guardianCount"].as_i64().unwrap_or(0);
    let assigned_guardians: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM business_succession_guardians
         WHERE business_id = $1 AND plan_id = $2
           AND invitation_status NOT IN ('revoked', 'declined')",
    )
    .bind(plan.business_id)
    .bind(plan.id)
    .fetch_one(&mut *conn)
    .await?;
    if required_guardians > 0 && assigned_guardians < required_guardians {
        unresolved.push(requirement(
            "guardians",
            format!("Assign at least {required_guardians} guardians to this plan."),
        ));
    }
    let approval_met: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM business_succession_approval_requests
            WHERE plan_id = $1 AND status = 'approved'
              AND completed_at <= expires_at
         )",
    )
    .bind(plan.id)
    .fetch_one(&mut *conn)
    .await?;
    if !approval_met {
        unresolved.push(requirement(
            "guardians",
            "The required guardian approvals must be recorded before activation.",
        ));
    }
    if unresolved.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": "Resolve every mandatory requirement before activating this plan",
                "unresolved_requirements": unresolved,
            })),
        )
            .into_response(),
    ))
}

/// Whether `envelope` is exactly one call of [`ACTIVATE_FUNCTION`] on
/// `contract`, by `owner`, for this plan reference and configuration. The
/// contract requires `owner`'s authorisation, so a successful call proves it.
fn activates_plan(
    envelope: &TransactionEnvelope,
    contract: &ContractId,
    owner: &str,
    plan_reference: [u8; 32],
    configuration_hash: [u8; 32],
) -> bool {
    let operations = match envelope {
        TransactionEnvelope::TxV0(v0) => v0.tx.operations.as_slice(),
        TransactionEnvelope::Tx(v1) => v1.tx.operations.as_slice(),
        TransactionEnvelope::TxFeeBump(bump) => {
            let FeeBumpTransactionInnerTx::Tx(inner) = &bump.tx.inner_tx;
            inner.tx.operations.as_slice()
        }
    };
    let [operation] = operations else {
        return false;
    };
    let OperationBody::InvokeHostFunction(invoke) = &operation.body else {
        return false;
    };
    let HostFunction::InvokeContract(call) = &invoke.host_function else {
        return false;
    };
    let Ok(owner) = stellar_strkey::ed25519::PublicKey::from_string(owner) else {
        return false;
    };
    let bytes = |value: [u8; 32]| value.to_vec().try_into().map(|b| ScVal::Bytes(ScBytes(b)));
    let (Ok(reference), Ok(hash)) = (bytes(plan_reference), bytes(configuration_hash)) else {
        return false;
    };
    let owner = ScVal::Address(ScAddress::Account(AccountId(
        PublicKey::PublicKeyTypeEd25519(Uint256(owner.0)),
    )));
    call.contract_address == ScAddress::Contract(contract.clone())
        && call.function_name.0.as_slice() == ACTIVATE_FUNCTION.as_bytes()
        && call.args.as_slice() == [owner, reference, hash]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configuration() -> Value {
        json!({
            "assets": ["7f3c1a52-0000-4000-8000-000000000001"],
            "successors": [
                {"name": "Ada", "email": "ada@example.test", "wallet": "", "allocation": 60},
                {"name": "Ben", "email": "ben@example.test", "allocation": 40}
            ],
            "condition": "owner_death",
            "guardianCount": 2
        })
    }

    fn sections(configuration: &Value) -> Vec<&'static str> {
        let today = NaiveDate::from_ymd_opt(2027, 1, 10).unwrap();
        configuration_requirements(configuration, today)
            .into_iter()
            .map(|item| item.section)
            .collect()
    }

    #[test]
    fn a_complete_configuration_has_no_unresolved_requirements() {
        assert!(sections(&configuration()).is_empty());
    }

    #[test]
    fn an_empty_configuration_reports_every_section() {
        assert_eq!(
            sections(&json!({})),
            ["assets", "successors", "conditions", "guardians"]
        );
    }

    #[test]
    fn each_invalid_field_is_reported_in_its_section() {
        for (pointer, value, section) in [
            ("/successors/0/name", json!(" "), "successors"),
            ("/successors/0/email", json!("ada@example"), "successors"),
            (
                "/successors/0/email",
                json!("BEN@example.test"),
                "successors",
            ),
            ("/successors/0/wallet", json!("GNOPE"), "successors"),
            ("/successors/0/allocation", json!(50), "allocations"),
            ("/condition", json!("whenever"), "conditions"),
            ("/condition", json!("inactivity"), "conditions"),
            ("/condition", json!("scheduled"), "conditions"),
            ("/guardianCount", json!(6), "guardians"),
        ] {
            let mut changed = configuration();
            *changed.pointer_mut(pointer).unwrap() = value.clone();
            assert_eq!(sections(&changed), [section], "{pointer} = {value}");
        }
    }

    #[test]
    fn condition_and_per_asset_details_are_checked_when_present() {
        let mut plan = configuration();
        plan["condition"] = json!("scheduled");
        plan["scheduledDate"] = json!("2027-01-10");
        assert!(sections(&plan).is_empty());
        plan["scheduledDate"] = json!("2027-01-09");
        assert_eq!(sections(&plan), ["conditions"]);

        let mut plan = configuration();
        let split = |a: i64| json!({"7f3c1a52-0000-4000-8000-000000000001": {"mode": "percentage", "amounts": {"a": a, "b": 30}}});
        plan["assetAllocations"] = split(70);
        assert!(sections(&plan).is_empty());
        plan["assetAllocations"] = split(60);
        assert_eq!(sections(&plan), ["allocations"]);
    }

    /// The same vector is asserted in the frontend's businessPlanCommitment
    /// test, so the two implementations cannot drift apart.
    #[test]
    fn commitments_match_the_frontend_test_vector() {
        let plan = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        let business = Uuid::parse_str("66666666-7777-4888-8999-aaaaaaaaaaaa").unwrap();
        let configuration = json!({"successors": [{"name": "Zoë \"Z\"\n", "allocation": 100}], "assets": [], "guardianCount": 1});
        assert_eq!(
            canonical_json(&configuration),
            "{\"assets\":[],\"guardianCount\":1,\"successors\":[{\"allocation\":100,\"name\":\"Zoë \\\"Z\\\"\\n\"}]}"
        );
        assert_eq!(
            hex::encode(plan_reference(plan)),
            "383668618130d09d10ca6b33ed6f770231d59d3b4a9458d00baf874551e8f4e1"
        );
        assert_eq!(
            hex::encode(configuration_hash(plan, business, &configuration)),
            "2738229fca46412c0d7e21ecfcd349e0157b0bca6467faa8407369da26ca2802"
        );
    }

    #[test]
    fn the_configuration_hash_depends_on_every_input() {
        let (plan, business) = (Uuid::new_v4(), Uuid::new_v4());
        let base = configuration_hash(plan, business, &configuration());
        let mut changed = configuration();
        changed["guardianCount"] = json!(3);
        assert_ne!(base, configuration_hash(plan, business, &changed));
        assert_ne!(
            base,
            configuration_hash(Uuid::new_v4(), business, &configuration())
        );
        assert_ne!(
            base,
            configuration_hash(plan, Uuid::new_v4(), &configuration())
        );
    }
}
