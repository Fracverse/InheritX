//! Business asset details, supporting-document download and guarded removal.
//!
//! Every route requires a wallet signature, and every handler re-reads the
//! caller's role in the business from the database. As in
//! [`crate::business_access`], platform admin JWTs are not accepted.

use crate::api::AppState;
use crate::auth::UserContext;
use crate::business_access::{caller_wallet, AccessError, Permission, Role};
use axum::{
    extract::{Extension, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::HashMap, sync::Arc};
use uuid::Uuid;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct BusinessAssetRow {
    pub id: Uuid,
    pub business_id: Uuid,
    pub business_name: String,
    pub registered_by: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub declared_legal_owner: Option<String>,
    pub ownership_share_bps: Option<i32>,
    /// Units held, as a decimal string, when the asset is not held as a share.
    pub quantity: Option<String>,
    /// Serial number, share certificate, title deed or similar reference.
    pub identifier: String,
    /// Decimal string, so large valuations are not rounded through a float.
    pub estimated_value: Option<String>,
    pub currency: Option<String>,
    pub valued_at: Option<DateTime<Utc>>,
    pub ledger_type: String,
    pub network: Option<String>,
    pub contract_address: Option<String>,
    pub verification_status: String,
    pub verified_at: Option<DateTime<Utc>>,
    pub transfer_restrictions: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct AssetDocumentRow {
    #[serde(skip)]
    pub asset_id: Uuid,
    pub id: Uuid,
    pub document_type: String,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub uploaded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct AssociatedPlanRow {
    #[serde(skip)]
    pub asset_id: Uuid,
    pub id: Uuid,
    /// `inheritance` or `business_succession`.
    pub kind: String,
    /// Only inheritance plans hold a token.
    pub token_address: Option<String>,
    pub status: String,
    pub assigned_at: DateTime<Utc>,
    /// True until the plan is finished. Triggered and claimable plans still
    /// depend on the asset even though they are no longer `ACTIVE`.
    pub blocks_removal: bool,
}

#[derive(Debug, Serialize)]
pub struct BusinessAssetDetails {
    #[serde(flatten)]
    pub asset: BusinessAssetRow,
    pub documents: Vec<AssetDocumentRow>,
    pub plans: Vec<AssociatedPlanRow>,
    pub can_remove: bool,
    pub eligible_for_plan: bool,
    /// Why the asset cannot be added to a new succession plan.
    pub ineligibility_reason: Option<&'static str>,
}

impl BusinessAssetDetails {
    fn new(
        asset: BusinessAssetRow,
        documents: Vec<AssetDocumentRow>,
        plans: Vec<AssociatedPlanRow>,
        role: Role,
    ) -> Self {
        let ineligibility_reason = ineligibility_reason(&asset.verification_status, &plans);
        Self {
            can_remove: role.can(Permission::EditSuccession)
                && !plans.iter().any(|plan| plan.blocks_removal),
            eligible_for_plan: ineligibility_reason.is_none(),
            ineligibility_reason,
            asset,
            documents,
            plans,
        }
    }
}

/// The single eligibility rule, used both to display and to accept assets.
fn ineligibility_reason(
    verification_status: &str,
    plans: &[AssociatedPlanRow],
) -> Option<&'static str> {
    if plans.iter().any(|plan| plan.blocks_removal) {
        Some("Already assigned to another plan that is still in progress")
    } else if verification_status == "rejected" {
        Some("The evidence for this asset was rejected")
    } else {
        None
    }
}

/// Mirrors ASSET_CATEGORIES in frontend/app/lib/validation/businessSuccession.ts.
const ASSET_CATEGORIES: [&str; 6] = [
    "company_shares",
    "funds",
    "digital_assets",
    "equipment",
    "property",
    "intellectual_property",
];

fn not_found(message: &'static str) -> AccessError {
    AccessError::Rejected(StatusCode::NOT_FOUND, message)
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateBusinessAsset {
    pub name: String,
    pub category: String,
    #[serde(default)]
    pub description: String,
    pub declared_legal_owner: Option<String>,
    pub ownership_share_bps: Option<i32>,
    #[serde(default)]
    pub quantity: Option<String>,
    #[serde(default)]
    pub identifier: String,
    pub estimated_value: Option<String>,
    pub currency: Option<String>,
    pub ledger_type: String,
    pub network: Option<String>,
    pub contract_address: Option<String>,
    #[serde(default)]
    pub transfer_restrictions: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AssetDocumentUpload {
    pub document_type: String,
    pub filename: String,
    pub content_type: String,
    pub content_base64: String,
}

pub const MAX_ASSET_DOCUMENT_BYTES: usize = 10 * 1024 * 1024;
/// Base64 expansion plus JSON keys and a small UTF-8 filename allowance.
pub const MAX_ASSET_UPLOAD_BODY_BYTES: usize = 14 * 1024 * 1024;

pub(crate) fn decode_asset_document(input: &AssetDocumentUpload) -> Result<Vec<u8>, AccessError> {
    if input.document_type != "supporting_evidence"
        || !matches!(
            input.content_type.as_str(),
            "application/pdf" | "image/jpeg" | "image/png"
        )
        || input.filename.trim().is_empty()
        || input.filename.len() > 200
    {
        return Err(AccessError::Rejected(
            StatusCode::BAD_REQUEST,
            "Unsupported document type or filename",
        ));
    }
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&input.content_base64)
        .map_err(|_| AccessError::Rejected(StatusCode::BAD_REQUEST, "Invalid document encoding"))?;
    if bytes.is_empty() || bytes.len() > MAX_ASSET_DOCUMENT_BYTES {
        return Err(AccessError::Rejected(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Documents must be 10 MB or smaller",
        ));
    }
    let signature_matches = match input.content_type.as_str() {
        "application/pdf" => bytes.starts_with(b"%PDF-"),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/png" => bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        _ => false,
    };
    if !signature_matches {
        return Err(AccessError::Rejected(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Document content does not match its declared type",
        ));
    }
    Ok(bytes)
}

pub async fn upload_asset_document(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(asset_id): Path<Uuid>,
    Json(input): Json<AssetDocumentUpload>,
) -> Result<Response, AccessError> {
    let bytes = decode_asset_document(&input)?;
    let role = caller_role(&state, &ctx, asset_id).await?;
    require(role, Permission::EditSuccession)?;
    let row = sqlx::query_as::<_, AssetDocumentRow>("INSERT INTO business_asset_documents (asset_id, document_type, filename, content_type, content) VALUES ($1,$2,$3,$4,$5) RETURNING asset_id, id, document_type, filename, content_type, octet_length(content)::bigint AS size_bytes, uploaded_at")
        .bind(asset_id).bind(input.document_type).bind(input.filename).bind(input.content_type).bind(bytes).fetch_one(&state.db_pool).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"status":"ok", "data": row})),
    )
        .into_response())
}

/// Parses a plain positive decimal that fits a `NUMERIC(_, max_scale)` column.
/// Extra precision is refused because Postgres would silently round it.
fn is_positive_decimal(value: &str, max_scale: usize) -> bool {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, "0"));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    digits(whole)
        && digits(fraction)
        && whole.len() <= 20
        && fraction.len() <= max_scale
        && value.bytes().any(|b| matches!(b, b'1'..=b'9'))
}

fn is_blank(value: &Option<String>) -> bool {
    value.as_deref().unwrap_or_default().trim().is_empty()
}

fn validate_asset(input: &CreateBusinessAsset) -> Result<(), AccessError> {
    let error = if input.name.trim().is_empty() || input.name.trim().chars().count() > 160 {
        "Asset name is required and must be 160 characters or fewer"
    } else if !ASSET_CATEGORIES.contains(&input.category.as_str()) {
        "Select a supported asset category"
    } else if input.description.chars().count() > 4000 {
        "Description must be 4000 characters or fewer"
    } else if input.identifier.trim().is_empty() || input.identifier.trim().chars().count() > 100 {
        "Identification details are required and must be 100 characters or fewer"
    } else if input.ownership_share_bps.is_some() == input.quantity.is_some() {
        "Provide either an ownership percentage or a quantity"
    } else if input
        .ownership_share_bps
        .is_some_and(|bps| !(1..=10_000).contains(&bps))
    {
        "Ownership percentage must be between 0.01 and 100"
    } else if input
        .quantity
        .as_deref()
        .is_some_and(|quantity| !is_positive_decimal(quantity, 7))
    {
        "Quantity must be greater than zero, with up to 7 decimal places"
    } else if !input
        .estimated_value
        .as_deref()
        .is_some_and(|value| is_positive_decimal(value, 2))
    {
        "Estimated value must be greater than zero, with up to 2 decimal places"
    } else if !input.currency.as_deref().is_some_and(|currency| {
        (3..=12).contains(&currency.len())
            && currency
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    }) {
        "Enter a currency code, such as USD or XLM"
    } else {
        match input.ledger_type.as_str() {
            "on_chain" if is_blank(&input.network) || is_blank(&input.contract_address) => {
                "On-chain assets need a network and a contract address"
            }
            "off_chain" if input.network.is_some() || input.contract_address.is_some() => {
                "Off-chain assets cannot have a network or contract address"
            }
            "on_chain" | "off_chain" => return Ok(()),
            _ => "Unsupported ledger type",
        }
    };
    Err(AccessError::Rejected(StatusCode::BAD_REQUEST, error))
}

/// GET /api/businesses/{business_id}/assets — list live assets for a business.
pub async fn list_business_assets(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> Result<Response, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let role: Option<Role> = sqlx::query_scalar("SELECT role FROM business_collaborators WHERE business_id=$1 AND wallet_address=$2 AND status='active'")
        .bind(business_id).bind(wallet).fetch_optional(&state.db_pool).await?;
    let role = require(role, Permission::ViewSuccession)?;
    let rows = sqlx::query_as::<_, BusinessAssetRow>("SELECT a.id, a.business_id, b.name AS business_name, a.registered_by, a.name, a.category, a.description, a.declared_legal_owner, a.ownership_share_bps, a.quantity::text AS quantity, a.identifier, a.estimated_value::text AS estimated_value, a.currency, a.valued_at, a.ledger_type, a.network, a.contract_address, a.verification_status, a.verified_at, a.transfer_restrictions, a.created_at, a.updated_at FROM business_assets a JOIN businesses b ON b.id=a.business_id WHERE a.business_id=$1 AND a.removed_at IS NULL ORDER BY a.created_at DESC, a.id")
        .bind(business_id).fetch_all(&state.db_pool).await?;

    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let mut plans: HashMap<Uuid, Vec<AssociatedPlanRow>> = HashMap::new();
    for plan in fetch_plans(&state.db_pool, &ids).await? {
        plans.entry(plan.asset_id).or_default().push(plan);
    }
    let mut documents: HashMap<Uuid, Vec<AssetDocumentRow>> = HashMap::new();
    for document in fetch_documents(&state.db_pool, &ids).await? {
        documents
            .entry(document.asset_id)
            .or_default()
            .push(document);
    }
    let data: Vec<BusinessAssetDetails> = rows
        .into_iter()
        .map(|asset| {
            let documents = documents.remove(&asset.id).unwrap_or_default();
            let plans = plans.remove(&asset.id).unwrap_or_default();
            BusinessAssetDetails::new(asset, documents, plans, role)
        })
        .collect();
    Ok(Json(json!({"status":"ok", "data": data})).into_response())
}

/// POST /api/businesses/{business_id}/assets — register an asset.
pub async fn create_business_asset(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(input): Json<CreateBusinessAsset>,
) -> Result<Response, AccessError> {
    validate_asset(&input)?;
    let wallet = caller_wallet(&ctx)?;
    let role: Option<Role> = sqlx::query_scalar("SELECT role FROM business_collaborators WHERE business_id=$1 AND wallet_address=$2 AND status='active'")
        .bind(business_id).bind(&wallet).fetch_optional(&state.db_pool).await?;
    let role = require(role, Permission::EditSuccession)?;
    let row = sqlx::query_as::<_, BusinessAssetRow>("INSERT INTO business_assets (business_id, registered_by, name, category, description, declared_legal_owner, ownership_share_bps, estimated_value, currency, ledger_type, network, contract_address, transfer_restrictions, quantity, identifier) SELECT b.id, $2, $3, $4, $5, $6, $7, $8::numeric, $9, $10, $11, $12, $13, $14::numeric, $15 FROM businesses b WHERE b.id=$1 RETURNING id, business_id, (SELECT name FROM businesses WHERE id=$1) AS business_name, registered_by, name, category, description, declared_legal_owner, ownership_share_bps, quantity::text AS quantity, identifier, estimated_value::text AS estimated_value, currency, valued_at, ledger_type, network, contract_address, verification_status, verified_at, transfer_restrictions, created_at, updated_at")
        .bind(business_id).bind(wallet).bind(input.name.trim()).bind(input.category.trim()).bind(input.description.trim()).bind(input.declared_legal_owner).bind(input.ownership_share_bps).bind(input.estimated_value).bind(input.currency).bind(input.ledger_type).bind(input.network).bind(input.contract_address).bind(input.transfer_restrictions).bind(input.quantity).bind(input.identifier.trim()).fetch_optional(&state.db_pool).await?.ok_or(not_found("Business not found"))?;
    let data = BusinessAssetDetails::new(row, vec![], vec![], role);
    Ok((
        StatusCode::CREATED,
        Json(json!({"status":"ok", "data": data})),
    )
        .into_response())
}

/// Update a registered asset, while it is not bound to an active succession plan.
pub async fn update_business_asset(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(asset_id): Path<Uuid>,
    Json(input): Json<CreateBusinessAsset>,
) -> Result<Response, AccessError> {
    validate_asset(&input)?;
    let wallet = caller_wallet(&ctx)?;
    let mut tx = state.db_pool.begin().await?;
    // Holds off a concurrent plan submission; see `remove_asset`.
    let role = sqlx::query_scalar(&format!("{CALLER_ROLE_SQL} FOR UPDATE OF a FOR SHARE OF c"))
        .bind(asset_id)
        .bind(&wallet)
        .fetch_optional(&mut *tx)
        .await?;
    let role = require(role, Permission::EditSuccession)?;
    let plans = fetch_plans(&mut *tx, &[asset_id]).await?;
    if plans.iter().any(|plan| plan.blocks_removal) {
        return Err(AccessError::Rejected(
            StatusCode::CONFLICT,
            "Assets assigned to an active succession plan cannot be edited",
        ));
    }
    let row = sqlx::query_as::<_, BusinessAssetRow>("UPDATE business_assets SET name=$2, category=$3, description=$4, declared_legal_owner=$5, ownership_share_bps=$6, estimated_value=$7::numeric, currency=$8, ledger_type=$9, network=$10, contract_address=$11, transfer_restrictions=$12, quantity=$13::numeric, identifier=$14, updated_at=NOW() WHERE id=$1 AND removed_at IS NULL RETURNING id, business_id, (SELECT name FROM businesses WHERE id=business_id) AS business_name, registered_by, name, category, description, declared_legal_owner, ownership_share_bps, quantity::text AS quantity, identifier, estimated_value::text AS estimated_value, currency, valued_at, ledger_type, network, contract_address, verification_status, verified_at, transfer_restrictions, created_at, updated_at")
        .bind(asset_id).bind(input.name.trim()).bind(input.category.trim()).bind(input.description.trim()).bind(input.declared_legal_owner).bind(input.ownership_share_bps).bind(input.estimated_value).bind(input.currency).bind(input.ledger_type).bind(input.network).bind(input.contract_address).bind(input.transfer_restrictions).bind(input.quantity).bind(input.identifier.trim()).fetch_optional(&mut *tx).await?.ok_or(not_found("Asset not found"))?;
    let documents = fetch_documents(&mut *tx, &[asset_id]).await?;
    tx.commit().await?;
    let data = BusinessAssetDetails::new(row, documents, plans, role);
    Ok(Json(json!({"status":"ok", "data": data})).into_response())
}

/// Rejects callers whose role lacks `permission`. `role` is `None` when the
/// asset does not exist or the caller is not an active collaborator; both get
/// the same answer so outsiders cannot probe for assets.
fn require(role: Option<Role>, permission: Permission) -> Result<Role, AccessError> {
    let role = role.ok_or(not_found("Asset not found"))?;
    if !role.can(permission) {
        return Err(AccessError::Rejected(
            StatusCode::FORBIDDEN,
            "Your role does not allow this action",
        ));
    }
    Ok(role)
}

/// The caller's current role in the business holding a live asset.
const CALLER_ROLE_SQL: &str = "SELECT c.role FROM business_assets a \
     JOIN business_collaborators c ON c.business_id = a.business_id \
     WHERE a.id = $1 AND a.removed_at IS NULL \
       AND c.wallet_address = $2 AND c.status = 'active'";

async fn caller_role(
    state: &AppState,
    ctx: &UserContext,
    asset_id: Uuid,
) -> Result<Option<Role>, AccessError> {
    Ok(sqlx::query_scalar(CALLER_ROLE_SQL)
        .bind(asset_id)
        .bind(caller_wallet(ctx)?)
        .fetch_optional(&state.db_pool)
        .await?)
}

/// Every plan the given assets are assigned to. Business succession plans keep
/// their assets in the submitted configuration rather than a link table.
async fn fetch_plans<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    asset_ids: &[Uuid],
) -> Result<Vec<AssociatedPlanRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT bap.asset_id, p.id, 'inheritance' AS kind, p.token_address, \
                p.status::text AS status, bap.assigned_at, \
                upper(p.status) NOT IN ('PAID_OUT', 'DEACTIVATED', 'CANCELLED') AS blocks_removal \
         FROM business_asset_plans bap \
         JOIN plans p ON p.id = bap.plan_id \
         WHERE bap.asset_id = ANY($1) \
         UNION ALL \
         SELECT a.id, sp.id, 'business_succession', NULL, sp.status, sp.created_at, \
                sp.status NOT IN ('cancelled', 'rejected', 'completed', 'expired', 'deactivated') \
         FROM business_assets a \
         JOIN business_succession_plans sp ON sp.business_id = a.business_id \
              AND sp.configuration -> 'assets' ? a.id::text \
         WHERE a.id = ANY($1) \
         ORDER BY assigned_at DESC, id",
    )
    .bind(asset_ids)
    .fetch_all(executor)
    .await
}

async fn fetch_documents<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    asset_ids: &[Uuid],
) -> Result<Vec<AssetDocumentRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT asset_id, id, document_type, filename, content_type, \
                octet_length(content)::bigint AS size_bytes, uploaded_at \
         FROM business_asset_documents WHERE asset_id = ANY($1) ORDER BY uploaded_at DESC, id",
    )
    .bind(asset_ids)
    .fetch_all(executor)
    .await
}

/// An asset that cannot be included in a new succession plan.
#[derive(Debug, Serialize)]
pub struct IneligibleAsset {
    pub id: Uuid,
    pub name: Option<String>,
    pub reason: &'static str,
}

/// Locks the assets and returns those that may not join a new plan. The locks
/// last until `tx` ends, so two submissions cannot claim the same asset and an
/// asset cannot be archived while a plan that includes it is being stored.
pub async fn lock_and_find_ineligible(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    business_id: Uuid,
    asset_ids: &[Uuid],
) -> Result<Vec<IneligibleAsset>, sqlx::Error> {
    // Ordered so that overlapping submissions cannot deadlock.
    let live: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, name, verification_status FROM business_assets \
         WHERE id = ANY($1) AND business_id = $2 AND removed_at IS NULL \
         ORDER BY id FOR UPDATE",
    )
    .bind(asset_ids)
    .bind(business_id)
    .fetch_all(&mut **tx)
    .await?;
    let plans = fetch_plans(&mut **tx, asset_ids).await?;

    Ok(asset_ids
        .iter()
        .filter_map(|&id| {
            let Some((_, name, verification)) = live.iter().find(|asset| asset.0 == id) else {
                return Some(IneligibleAsset {
                    id,
                    name: None,
                    reason: "Not a registered asset of this business",
                });
            };
            let assigned: Vec<_> = plans
                .iter()
                .filter(|plan| plan.asset_id == id)
                .cloned()
                .collect();
            ineligibility_reason(verification, &assigned).map(|reason| IneligibleAsset {
                id,
                name: Some(name.clone()),
                reason,
            })
        })
        .collect())
}

/// GET /api/business-assets/{id}
pub async fn get_asset(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(asset_id): Path<Uuid>,
) -> Result<Response, AccessError> {
    let role = require(
        caller_role(&state, &ctx, asset_id).await?,
        Permission::ViewSuccession,
    )?;

    let asset = sqlx::query_as::<_, BusinessAssetRow>(
        "SELECT a.id, a.business_id, b.name AS business_name, a.registered_by, a.name, \
                a.category, a.description, a.declared_legal_owner, a.ownership_share_bps, \
                a.quantity::text AS quantity, a.identifier, a.estimated_value::text AS estimated_value, a.currency, a.valued_at, \
                a.ledger_type, a.network, a.contract_address, a.verification_status, \
                a.verified_at, a.transfer_restrictions, a.created_at, a.updated_at \
         FROM business_assets a JOIN businesses b ON b.id = a.business_id \
         WHERE a.id = $1 AND a.removed_at IS NULL",
    )
    .bind(asset_id)
    .fetch_optional(&state.db_pool)
    .await?
    .ok_or(not_found("Asset not found"))?;

    let documents = fetch_documents(&state.db_pool, &[asset_id]).await?;
    let plans = fetch_plans(&state.db_pool, &[asset_id]).await?;
    let data = BusinessAssetDetails::new(asset, documents, plans, role);
    Ok(Json(json!({ "status": "ok", "data": data })).into_response())
}

/// Makes a stored name safe to embed in a quoted `Content-Disposition` value.
pub(crate) fn header_safe_filename(filename: &str) -> String {
    filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// GET /api/business-assets/{id}/documents/{document_id}/download
pub async fn download_document(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((asset_id, document_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AccessError> {
    require(
        caller_role(&state, &ctx, asset_id).await?,
        Permission::ViewSuccession,
    )?;

    // Scoped by asset_id: a document id from another asset must not resolve.
    let (filename, content_type, content) = sqlx::query_as::<_, (String, String, Vec<u8>)>(
        "SELECT filename, content_type, content FROM business_asset_documents \
         WHERE id = $1 AND asset_id = $2",
    )
    .bind(document_id)
    .bind(asset_id)
    .fetch_optional(&state.db_pool)
    .await?
    .ok_or(not_found("Document not found"))?;

    let disposition = format!(
        "attachment; filename=\"{}\"",
        header_safe_filename(&filename)
    );
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        content,
    )
        .into_response())
}

/// DELETE /api/business-assets/{id}
pub async fn remove_asset(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(asset_id): Path<Uuid>,
) -> Result<Response, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let mut tx = state.db_pool.begin().await?;

    // Locking the asset conflicts with the key-share lock taken when a plan
    // link is inserted, so no plan can be attached between the check and the
    // update. Locking the membership holds off a concurrent revocation.
    let role = sqlx::query_scalar(&format!("{CALLER_ROLE_SQL} FOR UPDATE OF a FOR SHARE OF c"))
        .bind(asset_id)
        .bind(&wallet)
        .fetch_optional(&mut *tx)
        .await?;
    require(role, Permission::EditSuccession)?;

    let plans = fetch_plans(&mut *tx, &[asset_id]).await?;
    if plans.iter().any(|plan| plan.blocks_removal) {
        return Err(AccessError::Rejected(
            StatusCode::CONFLICT,
            "This asset is assigned to a succession plan that is still in progress and cannot be removed",
        ));
    }

    sqlx::query("UPDATE business_assets SET removed_at = NOW(), updated_at = NOW() WHERE id = $1")
        .bind(asset_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO audit_logs (user_id, action, entity_id, entity_type) \
         VALUES ($1, 'business_asset_removed', $2, 'business_asset')",
    )
    .bind(&wallet)
    .bind(asset_id.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(Json(json!({ "status": "ok" })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames_cannot_break_out_of_the_header() {
        assert_eq!(
            header_safe_filename("deed\"\r\nX-Evil: 1.pdf"),
            "deed___X-Evil_ 1.pdf"
        );
    }

    fn valid_input() -> CreateBusinessAsset {
        CreateBusinessAsset {
            name: "Factory shares".into(),
            category: "company_shares".into(),
            description: "Holding".into(),
            declared_legal_owner: None,
            ownership_share_bps: Some(5000),
            quantity: None,
            identifier: "CERT-001".into(),
            estimated_value: Some("100.00".into()),
            currency: Some("USD".into()),
            ledger_type: "off_chain".into(),
            network: None,
            contract_address: None,
            transfer_restrictions: vec![],
        }
    }

    #[test]
    fn accepts_valid_registration_and_rejects_invalid_values() {
        assert!(validate_asset(&valid_input()).is_ok());
        let mut invalid = valid_input();
        invalid.name = "  ".into();
        assert!(validate_asset(&invalid).is_err());
        let mut invalid = valid_input();
        invalid.ownership_share_bps = Some(10_001);
        assert!(validate_asset(&invalid).is_err());
        let mut invalid = valid_input();
        invalid.ledger_type = "on_chain".into();
        assert!(validate_asset(&invalid).is_err());
    }

    #[test]
    fn requires_identification_category_value_and_one_kind_of_holding() {
        let rejects = |change: fn(&mut CreateBusinessAsset)| {
            let mut input = valid_input();
            change(&mut input);
            validate_asset(&input).is_err()
        };
        assert!(rejects(|a| a.identifier = " ".into()));
        assert!(rejects(|a| a.category = "shares".into()));
        assert!(rejects(|a| a.quantity = Some("5".into())));
        assert!(rejects(|a| a.ownership_share_bps = None));
        assert!(rejects(|a| a.ownership_share_bps = Some(0)));
        assert!(rejects(|a| a.estimated_value = None));
        assert!(rejects(|a| a.estimated_value = Some("10.005".into())));
        assert!(rejects(|a| a.estimated_value = Some("0.00".into())));
        assert!(rejects(|a| a.currency = Some("$".into())));

        let mut units = valid_input();
        units.ownership_share_bps = None;
        units.quantity = Some("12.5".into());
        assert!(validate_asset(&units).is_ok());
        for quantity in ["0", "-1", "1e3", "1.", "1.00000001"] {
            units.quantity = Some(quantity.into());
            assert!(validate_asset(&units).is_err(), "{quantity}");
        }
    }

    #[test]
    fn document_upload_rejects_unsupported_type_and_accepts_pdf_bytes() {
        let valid = AssetDocumentUpload {
            document_type: "supporting_evidence".into(),
            filename: "deed.pdf".into(),
            content_type: "application/pdf".into(),
            content_base64: "JVBERi0=".into(),
        };
        assert_eq!(decode_asset_document(&valid).unwrap(), b"%PDF-");
        let mut invalid = valid.clone();
        invalid.content_type = "text/plain".into();
        assert!(decode_asset_document(&invalid).is_err());
    }
}
