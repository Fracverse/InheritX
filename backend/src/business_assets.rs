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
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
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
    pub id: Uuid,
    pub document_type: String,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub uploaded_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct AssociatedPlanRow {
    pub id: Uuid,
    pub token_address: String,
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
}

fn not_found(message: &'static str) -> AccessError {
    AccessError::Rejected(StatusCode::NOT_FOUND, message)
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

async fn fetch_plans<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    asset_id: Uuid,
) -> Result<Vec<AssociatedPlanRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.id, p.token_address, p.status::text AS status, bap.assigned_at, \
                p.status NOT IN ('PAID_OUT', 'DEACTIVATED') AS blocks_removal \
         FROM business_asset_plans bap \
         JOIN plans p ON p.id = bap.plan_id \
         WHERE bap.asset_id = $1 \
         ORDER BY bap.assigned_at DESC, p.id",
    )
    .bind(asset_id)
    .fetch_all(executor)
    .await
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
                a.estimated_value::text AS estimated_value, a.currency, a.valued_at, \
                a.ledger_type, a.network, a.contract_address, a.verification_status, \
                a.verified_at, a.transfer_restrictions, a.created_at, a.updated_at \
         FROM business_assets a JOIN businesses b ON b.id = a.business_id \
         WHERE a.id = $1 AND a.removed_at IS NULL",
    )
    .bind(asset_id)
    .fetch_optional(&state.db_pool)
    .await?
    .ok_or(not_found("Asset not found"))?;

    let documents = sqlx::query_as::<_, AssetDocumentRow>(
        "SELECT id, document_type, filename, content_type, \
                octet_length(content)::bigint AS size_bytes, uploaded_at \
         FROM business_asset_documents WHERE asset_id = $1 ORDER BY uploaded_at DESC, id",
    )
    .bind(asset_id)
    .fetch_all(&state.db_pool)
    .await?;

    let plans = fetch_plans(&state.db_pool, asset_id).await?;
    let can_remove =
        role.can(Permission::EditSuccession) && !plans.iter().any(|plan| plan.blocks_removal);
    let data = BusinessAssetDetails {
        asset,
        documents,
        plans,
        can_remove,
    };
    Ok(Json(json!({ "status": "ok", "data": data })).into_response())
}

/// Makes a stored name safe to embed in a quoted `Content-Disposition` value.
fn header_safe_filename(filename: &str) -> String {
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

    let plans = fetch_plans(&mut *tx, asset_id).await?;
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
}
