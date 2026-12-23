//! Collaborator access management for business succession information.
//!
//!   GET    /api/business-access                          — everything the caller may see
//!   POST   /api/businesses                               — register a business (caller = owner)
//!   POST   /api/businesses/{id}/collaborators            — invite a wallet
//!   POST   /api/businesses/{id}/invitation/accept        — accept the caller's invitation
//!   PUT    /api/businesses/{id}/collaborators/{cid}/role — change a role
//!   DELETE /api/businesses/{id}/collaborators/{cid}      — revoke access / cancel an invitation
//!
//! Every route requires a wallet signature, and every handler re-reads the
//! caller's role from the database, so a revocation or demotion applies to the
//! very next request. Platform admin JWTs are deliberately not accepted: only
//! the business decides who can see its succession information.
//!
//! Each route answers with the caller's full, refreshed [`AccessState`], so a
//! client needs one wallet signature per action rather than one more to reload.

use crate::api::{decode_guardian_public_key, AppState};
use crate::auth::UserContext;
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

const MAX_NAME_CHARS: usize = 120;
const MAX_DESCRIPTION_CHARS: usize = 2000;
const MAX_ADDRESS_CHARS: usize = 500;
const MAX_REGISTRATION_NUMBER_CHARS: usize = 100;
const MAX_URL_CHARS: usize = 2048;
const MAX_REGISTRATION_DOCUMENTS: usize = 10;
/// Most recent access changes returned per business.
const HISTORY_LIMIT: i64 = 100;

// ── Roles and permissions ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum Role {
    Owner,
    Admin,
    Editor,
    Viewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    ViewSuccession,
    EditSuccession,
    ManageAccess,
    ManageAdmins,
}

impl Permission {
    const ALL: [Permission; 4] = [
        Permission::ViewSuccession,
        Permission::EditSuccession,
        Permission::ManageAccess,
        Permission::ManageAdmins,
    ];

    fn label(self) -> &'static str {
        match self {
            Permission::ViewSuccession => "View succession information",
            Permission::EditSuccession => "Edit succession information",
            Permission::ManageAccess => "Manage access",
            Permission::ManageAdmins => "Manage administrators",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Permission::ViewSuccession => {
                "Read the business's succession plans, successors and related documents."
            }
            Permission::EditSuccession => {
                "Create and update succession plans, successors and related documents."
            }
            Permission::ManageAccess => {
                "See collaborators and access history, and invite, change or revoke editors and viewers."
            }
            Permission::ManageAdmins => {
                "Appoint administrators, change their role and revoke their access."
            }
        }
    }
}

impl Role {
    const ALL: [Role; 4] = [Role::Owner, Role::Admin, Role::Editor, Role::Viewer];

    pub fn permissions(self) -> &'static [Permission] {
        use Permission::*;
        match self {
            Role::Owner => &[ViewSuccession, EditSuccession, ManageAccess, ManageAdmins],
            Role::Admin => &[ViewSuccession, EditSuccession, ManageAccess],
            Role::Editor => &[ViewSuccession, EditSuccession],
            Role::Viewer => &[ViewSuccession],
        }
    }

    pub fn can(self, permission: Permission) -> bool {
        self.permissions().contains(&permission)
    }

    /// Whether a caller with this role may grant `other`, or change or revoke
    /// someone who holds it. Nobody can manage the owner, and administrators
    /// cannot manage their peers or themselves.
    pub fn can_manage(self, other: Role) -> bool {
        match other {
            Role::Owner => false,
            Role::Admin => self.can(Permission::ManageAdmins),
            Role::Editor | Role::Viewer => self.can(Permission::ManageAccess),
        }
    }

    fn manageable_roles(self) -> Vec<Role> {
        Role::ALL
            .into_iter()
            .filter(|role| self.can_manage(*role))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum CollaboratorStatus {
    Pending,
    Active,
    Revoked,
}

// ── Wire types ────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct PermissionInfo {
    id: Permission,
    label: &'static str,
    description: &'static str,
}

#[derive(Debug, Serialize)]
struct RoleInfo {
    id: Role,
    permissions: &'static [Permission],
}

#[derive(Debug, sqlx::FromRow)]
struct CollaboratorRow {
    id: Uuid,
    name: String,
    wallet_address: String,
    role: Role,
    status: CollaboratorStatus,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct CollaboratorView {
    id: Uuid,
    name: String,
    wallet_address: String,
    role: Role,
    status: CollaboratorStatus,
    created_at: DateTime<Utc>,
    /// Whether the caller may change this person's role or revoke them.
    can_manage: bool,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct AccessEvent {
    id: i64,
    action: String,
    actor_name: String,
    actor_wallet: String,
    target_name: String,
    target_wallet: String,
    previous_role: Option<Role>,
    new_role: Option<Role>,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct BusinessView {
    id: Uuid,
    name: String,
    description: String,
    industry: String,
    registration_number: String,
    country: String,
    address: String,
    website: String,
    logo_url: String,
    logo_document_id: Option<Uuid>,
    registration_documents: Vec<String>,
    plan_ids: Vec<Uuid>,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    your_role: Role,
    can_manage_access: bool,
    /// Roles the caller may grant.
    manageable_roles: Vec<Role>,
    /// Empty unless the caller can manage access.
    collaborators: Vec<CollaboratorView>,
    /// Empty unless the caller can manage access.
    history: Vec<AccessEvent>,
}

#[derive(Debug, sqlx::FromRow)]
struct MembershipRow {
    id: Uuid,
    name: String,
    description: String,
    industry: String,
    registration_number: String,
    country: String,
    address: String,
    website: String,
    logo_url: String,
    logo_document_id: Option<Uuid>,
    registration_documents: Vec<String>,
    plan_ids: Vec<Uuid>,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    role: Role,
    membership: CollaboratorStatus,
}

#[derive(Debug, Serialize)]
struct InvitationView {
    business_id: Uuid,
    business_name: String,
    role: Role,
    invited_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct AccessState {
    permissions: Vec<PermissionInfo>,
    roles: Vec<RoleInfo>,
    businesses: Vec<BusinessView>,
    invitations: Vec<InvitationView>,
}

#[derive(Debug, Deserialize)]
pub struct CreateBusinessRequest {
    pub name: String,
    /// Falls back to the wallet address in a draft. On update, only the owner
    /// can change it and a blank value keeps the stored name.
    #[serde(default)]
    pub owner_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub industry: String,
    #[serde(default)]
    pub registration_number: String,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub website: String,
    #[serde(default)]
    pub logo_url: String,
    #[serde(default)]
    pub logo_document_id: Option<Uuid>,
    #[serde(default)]
    pub registration_documents: Vec<String>,
    #[serde(default)]
    pub plan_ids: Vec<Uuid>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct InviteRequest {
    pub name: String,
    pub wallet_address: String,
    pub role: Role,
}

#[derive(Debug, Deserialize)]
pub struct ChangeRoleRequest {
    pub role: Role,
}

// ── Errors ────────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum AccessError {
    Rejected(StatusCode, &'static str),
    /// Problems with individual fields, keyed by request field name.
    Invalid(BTreeMap<&'static str, String>),
    Database(sqlx::Error),
}

impl From<sqlx::Error> for AccessError {
    fn from(e: sqlx::Error) -> Self {
        AccessError::Database(e)
    }
}

impl IntoResponse for AccessError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            AccessError::Rejected(status, message) => (status, message),
            AccessError::Invalid(errors) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "Some business details were not accepted",
                        "errors": errors,
                    })),
                )
                    .into_response()
            }
            AccessError::Database(e) => {
                tracing::error!(error = %e, "Business access query failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to process the business access request",
                )
            }
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

type AccessResult = Result<Json<AccessState>, AccessError>;

fn forbidden(message: &'static str) -> AccessError {
    AccessError::Rejected(StatusCode::FORBIDDEN, message)
}

fn not_found(message: &'static str) -> AccessError {
    AccessError::Rejected(StatusCode::NOT_FOUND, message)
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Canonical `G…` wallet of the signer. The signature middleware passes the
/// `X-Public-Key` header through verbatim, and its hex has several spellings.
pub(crate) fn caller_wallet(ctx: &UserContext) -> Result<String, AccessError> {
    decode_guardian_public_key(&ctx.user_id)
        .map(|(_, wallet)| wallet)
        .map_err(|_| AccessError::Rejected(StatusCode::UNAUTHORIZED, "Invalid wallet identity"))
}

fn clean_name(raw: &str) -> Result<String, AccessError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(AccessError::Rejected(
            StatusCode::BAD_REQUEST,
            "Names must be between 1 and 120 characters",
        ));
    }
    Ok(name.to_string())
}

/// Checks the profile fields. A draft may leave anything but the name blank;
/// a submitted profile must be complete. Limits match the frontend's
/// `validation/businessSuccession.ts`.
fn validate_profile(payload: &CreateBusinessRequest, status: &str) -> Result<(), AccessError> {
    if !matches!(status, "draft" | "pending") {
        return Err(AccessError::Rejected(
            StatusCode::BAD_REQUEST,
            "Business profile status is invalid",
        ));
    }

    let mut errors = BTreeMap::new();
    let submitted = status == "pending";
    for (field, label, value, max, required) in [
        ("name", "Business name", &payload.name, MAX_NAME_CHARS, true),
        (
            "description",
            "Description",
            &payload.description,
            MAX_DESCRIPTION_CHARS,
            false,
        ),
        (
            "industry",
            "Industry",
            &payload.industry,
            MAX_NAME_CHARS,
            submitted,
        ),
        (
            "registration_number",
            "Registration number",
            &payload.registration_number,
            MAX_REGISTRATION_NUMBER_CHARS,
            submitted,
        ),
        (
            "country",
            "Country of registration",
            &payload.country,
            MAX_NAME_CHARS,
            submitted,
        ),
        (
            "address",
            "Business address",
            &payload.address,
            MAX_ADDRESS_CHARS,
            submitted,
        ),
        ("website", "Website", &payload.website, MAX_URL_CHARS, false),
        ("logo_url", "Logo", &payload.logo_url, MAX_URL_CHARS, false),
    ] {
        let value = value.trim();
        if value.is_empty() {
            if required {
                errors.insert(field, format!("{label} is required."));
            }
        } else if value.chars().count() > max {
            errors.insert(field, format!("{label} must be {max} characters or fewer."));
        } else if matches!(field, "website" | "logo_url")
            && !(value.starts_with("https://") || value.starts_with("http://"))
        {
            errors.insert(
                field,
                format!("{label} must be a full web address, such as https://example.com."),
            );
        }
    }
    if payload.registration_documents.len() > MAX_REGISTRATION_DOCUMENTS {
        errors.insert(
            "registration_documents",
            format!("Attach no more than {MAX_REGISTRATION_DOCUMENTS} registration documents."),
        );
    } else if payload
        .registration_documents
        .iter()
        .any(|document| Uuid::parse_str(document).is_err())
    {
        errors.insert(
            "registration_documents",
            "Registration documents are invalid.".to_string(),
        );
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(AccessError::Invalid(errors))
    }
}

/// The caller may attach files and plans of their own, and keep whatever the
/// business already has: an editor saving the profile must not have to own the
/// documents the owner uploaded.
async fn authorize_references(
    conn: &mut PgConnection,
    payload: &CreateBusinessRequest,
    business_id: Option<Uuid>,
    wallet: &str,
) -> Result<(), AccessError> {
    let documents_allowed = sqlx::query_scalar::<_, bool>(
        "SELECT NOT EXISTS (
             SELECT 1 FROM unnest($1::text[]) AS requested(id)
             WHERE NOT EXISTS (
                 SELECT 1 FROM kyc_documents d
                 WHERE d.id = requested.id::uuid AND d.owner_address = $2
                   AND d.document_type = 'business_registration')
               AND NOT EXISTS (
                 SELECT 1 FROM businesses b
                 WHERE b.id = $3 AND b.registration_documents ? requested.id))",
    )
    .bind(&payload.registration_documents)
    .bind(wallet)
    .bind(business_id)
    .fetch_one(&mut *conn)
    .await?;
    if !documents_allowed {
        return Err(forbidden(
            "You can attach only registration documents uploaded by this wallet",
        ));
    }

    if let Some(logo) = payload.logo_document_id {
        let logo_allowed = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM kyc_documents
                           WHERE id = $1 AND owner_address = $2 AND document_type = 'business_logo')
                 OR EXISTS(SELECT 1 FROM businesses WHERE id = $3 AND logo_document_id = $1)",
        )
        .bind(logo)
        .bind(wallet)
        .bind(business_id)
        .fetch_one(&mut *conn)
        .await?;
        if !logo_allowed {
            return Err(forbidden("You can use only a logo uploaded by this wallet"));
        }
    }

    let plans_allowed = sqlx::query_scalar::<_, bool>(
        "SELECT NOT EXISTS (
             SELECT 1 FROM unnest($1::uuid[]) AS requested(id)
             WHERE NOT EXISTS (
                 SELECT 1 FROM plans p WHERE p.id = requested.id AND p.owner_address = $2)
               AND NOT EXISTS (
                 SELECT 1 FROM business_plan_links l
                 WHERE l.business_id = $3 AND l.plan_id = requested.id))",
    )
    .bind(&payload.plan_ids)
    .bind(wallet)
    .bind(business_id)
    .fetch_one(conn)
    .await?;
    if !plans_allowed {
        return Err(forbidden("You can link only plans owned by this wallet"));
    }
    Ok(())
}

/// Makes the business's linked plans exactly `plan_ids`. Existing links are
/// left alone so `linked_at` keeps recording when each plan was linked.
async fn sync_plan_links(
    conn: &mut PgConnection,
    business_id: Uuid,
    plan_ids: &[Uuid],
) -> Result<(), AccessError> {
    sqlx::query("DELETE FROM business_plan_links WHERE business_id = $1 AND plan_id <> ALL($2)")
        .bind(business_id)
        .bind(plan_ids)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO business_plan_links (business_id, plan_id)
         SELECT DISTINCT $1::uuid, id FROM unnest($2::uuid[]) AS requested(id)
         ON CONFLICT DO NOTHING",
    )
    .bind(business_id)
    .bind(plan_ids)
    .execute(conn)
    .await?;
    Ok(())
}

/// Serialises access changes per business, then loads the caller's *current*
/// membership. Taking the lock first means a concurrent revocation of the
/// caller is either already visible here or waits for this change to finish.
async fn lock_and_load_manager(
    conn: &mut PgConnection,
    business_id: Uuid,
    wallet: &str,
) -> Result<CollaboratorRow, AccessError> {
    lock_business(conn, business_id).await?;

    let caller = sqlx::query_as::<_, CollaboratorRow>(
        "SELECT id, name, wallet_address, role, status, created_at
         FROM business_collaborators
         WHERE business_id = $1 AND wallet_address = $2 AND status = 'active'",
    )
    .bind(business_id)
    .bind(wallet)
    .fetch_optional(conn)
    .await?
    // Same answer as an unknown id, so outsiders cannot probe for businesses.
    .ok_or(not_found("Business not found"))?;

    if !caller.role.can(Permission::ManageAccess) {
        return Err(forbidden(
            "Only authorized administrators can manage access",
        ));
    }
    Ok(caller)
}

async fn lock_business(conn: &mut PgConnection, business_id: Uuid) -> Result<(), AccessError> {
    sqlx::query("SELECT id FROM businesses WHERE id = $1 FOR UPDATE")
        .bind(business_id)
        .fetch_optional(conn)
        .await?
        .map(|_| ())
        .ok_or(not_found("Business not found"))
}

async fn load_target(
    conn: &mut PgConnection,
    business_id: Uuid,
    collaborator_id: Uuid,
    caller: &CollaboratorRow,
) -> Result<CollaboratorRow, AccessError> {
    let target = sqlx::query_as::<_, CollaboratorRow>(
        "SELECT id, name, wallet_address, role, status, created_at
         FROM business_collaborators
         WHERE id = $1 AND business_id = $2 AND status <> 'revoked'",
    )
    .bind(collaborator_id)
    .bind(business_id)
    .fetch_optional(conn)
    .await?
    .ok_or(not_found("Collaborator not found"))?;

    if !caller.role.can_manage(target.role) {
        return Err(forbidden("You cannot manage this collaborator's access"));
    }
    Ok(target)
}

/// Appends to the access-change history. `actor` and `target` are
/// `(name, wallet)` pairs. Runs in the same transaction as the change itself,
/// so neither can be stored without the other.
async fn record_event(
    conn: &mut PgConnection,
    business_id: Uuid,
    action: &str,
    actor: (&str, &str),
    target: (&str, &str),
    previous_role: Option<Role>,
    new_role: Option<Role>,
) -> Result<(), AccessError> {
    sqlx::query(
        "INSERT INTO business_access_events
             (business_id, action, actor_name, actor_wallet, target_name, target_wallet,
              previous_role, new_role)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(business_id)
    .bind(action)
    .bind(actor.0)
    .bind(actor.1)
    .bind(target.0)
    .bind(target.1)
    .bind(previous_role)
    .bind(new_role)
    .execute(conn)
    .await?;
    Ok(())
}

async fn load_access_state(pool: &PgPool, wallet: &str) -> AccessResult {
    let memberships = sqlx::query_as::<_, MembershipRow>(
        "SELECT b.id, b.name, b.description, b.industry, b.registration_number,
                b.country, b.address, b.website, b.logo_url, b.logo_document_id,
                ARRAY(SELECT jsonb_array_elements_text(b.registration_documents)) AS registration_documents,
                ARRAY(SELECT plan_id FROM business_plan_links WHERE business_id = b.id ORDER BY plan_id) AS plan_ids,
                b.status, b.created_at, b.updated_at, c.role, c.status AS membership
         FROM business_collaborators c
         JOIN businesses b ON b.id = c.business_id
         WHERE c.wallet_address = $1 AND c.status <> 'revoked'
         ORDER BY b.created_at, b.id",
    )
    .bind(wallet)
    .fetch_all(pool)
    .await?;

    let mut businesses = Vec::new();
    let mut invitations = Vec::new();

    for row in memberships {
        if row.membership == CollaboratorStatus::Pending {
            invitations.push(InvitationView {
                business_id: row.id,
                business_name: row.name,
                role: row.role,
                invited_at: row.created_at,
            });
            continue;
        }

        let can_manage_access = row.role.can(Permission::ManageAccess);
        let (collaborators, history) = if can_manage_access {
            (
                load_collaborators(pool, row.id, row.role).await?,
                load_history(pool, row.id).await?,
            )
        } else {
            (Vec::new(), Vec::new())
        };

        businesses.push(BusinessView {
            id: row.id,
            name: row.name,
            description: row.description,
            industry: row.industry,
            registration_number: row.registration_number,
            country: row.country,
            address: row.address,
            website: row.website,
            logo_url: row.logo_url,
            logo_document_id: row.logo_document_id,
            registration_documents: row.registration_documents,
            plan_ids: row.plan_ids,
            status: row.status,
            created_at: row.created_at,
            updated_at: row.updated_at,
            your_role: row.role,
            can_manage_access,
            manageable_roles: row.role.manageable_roles(),
            collaborators,
            history,
        });
    }

    Ok(Json(AccessState {
        permissions: Permission::ALL
            .into_iter()
            .map(|id| PermissionInfo {
                id,
                label: id.label(),
                description: id.description(),
            })
            .collect(),
        roles: Role::ALL
            .into_iter()
            .map(|id| RoleInfo {
                id,
                permissions: id.permissions(),
            })
            .collect(),
        businesses,
        invitations,
    }))
}

async fn load_collaborators(
    pool: &PgPool,
    business_id: Uuid,
    caller_role: Role,
) -> Result<Vec<CollaboratorView>, sqlx::Error> {
    let rows = sqlx::query_as::<_, CollaboratorRow>(
        "SELECT id, name, wallet_address, role, status, created_at
         FROM business_collaborators
         WHERE business_id = $1 AND status <> 'revoked'
         ORDER BY created_at, id",
    )
    .bind(business_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| CollaboratorView {
            can_manage: caller_role.can_manage(row.role),
            id: row.id,
            name: row.name,
            wallet_address: row.wallet_address,
            role: row.role,
            status: row.status,
            created_at: row.created_at,
        })
        .collect())
}

async fn load_history(pool: &PgPool, business_id: Uuid) -> Result<Vec<AccessEvent>, sqlx::Error> {
    sqlx::query_as::<_, AccessEvent>(
        "SELECT id, action, actor_name, actor_wallet, target_name, target_wallet,
                previous_role, new_role, created_at
         FROM business_access_events
         WHERE business_id = $1
         ORDER BY id DESC
         LIMIT $2",
    )
    .bind(business_id)
    .bind(HISTORY_LIMIT)
    .fetch_all(pool)
    .await
}

// ── Handlers ──────────────────────────────────────────────────────────────────

pub async fn get_access(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
) -> AccessResult {
    load_access_state(&state.db_pool, &caller_wallet(&ctx)?).await
}

pub async fn create_business(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Json(payload): Json<CreateBusinessRequest>,
) -> AccessResult {
    let wallet = caller_wallet(&ctx)?;
    let status = payload.status.as_deref().unwrap_or("draft");
    validate_profile(&payload, status)?;
    let name = clean_name(&payload.name)?;
    let owner_name = if status == "draft" && payload.owner_name.trim().is_empty() {
        wallet.clone()
    } else {
        clean_name(&payload.owner_name)?
    };

    let mut tx = state.db_pool.begin().await?;
    authorize_references(&mut tx, &payload, None, &wallet).await?;
    let (business_id,): (Uuid,) =
        sqlx::query_as("INSERT INTO businesses (owner_account, name, description, industry, registration_number, jurisdiction, country, address, website, logo_url, registration_documents, status, logo_document_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) RETURNING id")
            .bind(&wallet)
            .bind(&name)
            .bind(payload.description.trim())
            .bind(payload.industry.trim())
            .bind(payload.registration_number.trim())
            .bind(payload.country.trim())
            .bind(payload.country.trim())
            .bind(payload.address.trim())
            .bind(payload.website.trim())
            .bind(payload.logo_url.trim())
            .bind(sqlx::types::Json(&payload.registration_documents))
            .bind(status)
            .bind(payload.logo_document_id)
            .fetch_one(&mut *tx)
            .await?;
    sqlx::query(
        "INSERT INTO business_collaborators (business_id, name, wallet_address, role, status)
         VALUES ($1, $2, $3, 'owner', 'active')",
    )
    .bind(business_id)
    .bind(&owner_name)
    .bind(&wallet)
    .execute(&mut *tx)
    .await?;
    sync_plan_links(&mut tx, business_id, &payload.plan_ids).await?;
    record_event(
        &mut tx,
        business_id,
        "business_created",
        (&owner_name, &wallet),
        (&owner_name, &wallet),
        None,
        Some(Role::Owner),
    )
    .await?;
    tx.commit().await?;

    load_access_state(&state.db_pool, &wallet).await
}

pub async fn update_business(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(payload): Json<CreateBusinessRequest>,
) -> AccessResult {
    let wallet = caller_wallet(&ctx)?;
    let status = payload.status.as_deref().unwrap_or("draft");
    validate_profile(&payload, status)?;
    let name = clean_name(&payload.name)?;
    let owner_name = match payload.owner_name.trim() {
        "" => None,
        name => Some(clean_name(name)?),
    };
    let mut tx = state.db_pool.begin().await?;
    lock_business(&mut tx, business_id).await?;
    let role = sqlx::query_as::<_, (Role,)>(
        "SELECT role FROM business_collaborators WHERE business_id = $1 AND wallet_address = $2 AND status = 'active' FOR UPDATE",
    ).bind(business_id).bind(&wallet).fetch_optional(&mut *tx).await?
        .map(|(role,)| role).ok_or(not_found("Business not found"))?;
    if !role.can(Permission::EditSuccession) {
        return Err(forbidden("You cannot edit this business profile"));
    }
    let current_status: String = sqlx::query_scalar("SELECT status FROM businesses WHERE id = $1")
        .bind(business_id)
        .fetch_one(&mut *tx)
        .await?;
    if current_status == "verified" && status == "draft" {
        return Err(AccessError::Rejected(
            StatusCode::CONFLICT,
            "A verified profile cannot become a draft. Submit the changes for verification instead",
        ));
    }
    authorize_references(&mut tx, &payload, Some(business_id), &wallet).await?;
    sqlx::query(
        "UPDATE businesses SET name = $2, description = $3, industry = $4, registration_number = $5,
         country = $6, address = $7, website = $8, logo_url = $9, registration_documents = $10, status = $11,
         logo_document_id = $12, updated_at = NOW()
         WHERE id = $1",
    ).bind(business_id).bind(name).bind(payload.description.trim()).bind(payload.industry.trim())
      .bind(payload.registration_number.trim()).bind(payload.country.trim()).bind(payload.address.trim())
      .bind(payload.website.trim()).bind(payload.logo_url.trim()).bind(sqlx::types::Json(&payload.registration_documents))
      .bind(status).bind(payload.logo_document_id).execute(&mut *tx).await?;
    sync_plan_links(&mut tx, business_id, &payload.plan_ids).await?;
    if let (Role::Owner, Some(owner_name)) = (role, owner_name) {
        sqlx::query(
            "UPDATE business_collaborators SET name = $3
             WHERE business_id = $1 AND wallet_address = $2 AND status = 'active'",
        )
        .bind(business_id)
        .bind(&wallet)
        .bind(owner_name)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    load_access_state(&state.db_pool, &wallet).await
}

pub async fn invite_collaborator(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(payload): Json<InviteRequest>,
) -> AccessResult {
    let wallet = caller_wallet(&ctx)?;

    let mut tx = state.db_pool.begin().await?;
    let caller = lock_and_load_manager(&mut tx, business_id, &wallet).await?;
    if !caller.role.can_manage(payload.role) {
        return Err(forbidden("You cannot grant this role"));
    }

    let name = clean_name(&payload.name)?;
    let (_, invitee) = decode_guardian_public_key(&payload.wallet_address).map_err(|_| {
        AccessError::Rejected(
            StatusCode::BAD_REQUEST,
            "Enter a valid Stellar account address",
        )
    })?;

    let inserted = sqlx::query(
        "INSERT INTO business_collaborators (business_id, name, wallet_address, role, status)
         VALUES ($1, $2, $3, $4, 'pending')
         ON CONFLICT (business_id, wallet_address) WHERE status <> 'revoked' DO NOTHING",
    )
    .bind(business_id)
    .bind(&name)
    .bind(&invitee)
    .bind(payload.role)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted == 0 {
        return Err(AccessError::Rejected(
            StatusCode::CONFLICT,
            "This wallet is already a collaborator or has a pending invitation",
        ));
    }

    record_event(
        &mut tx,
        business_id,
        "invited",
        (&caller.name, &wallet),
        (&name, &invitee),
        None,
        Some(payload.role),
    )
    .await?;
    tx.commit().await?;

    load_access_state(&state.db_pool, &wallet).await
}

/// The invitation is bound to a wallet, so the request signature itself proves
/// the caller is the invitee; no separate invitation token exists to leak.
pub async fn accept_invitation(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> AccessResult {
    let wallet = caller_wallet(&ctx)?;

    let mut tx = state.db_pool.begin().await?;
    lock_business(&mut tx, business_id).await?;
    let (name, role) = sqlx::query_as::<_, (String, Role)>(
        "UPDATE business_collaborators SET status = 'active'
         WHERE business_id = $1 AND wallet_address = $2 AND status = 'pending'
         RETURNING name, role",
    )
    .bind(business_id)
    .bind(&wallet)
    .fetch_optional(&mut *tx)
    .await?
    // Matches the unknown-business answer above.
    .ok_or(not_found("Business not found"))?;

    record_event(
        &mut tx,
        business_id,
        "invitation_accepted",
        (&name, &wallet),
        (&name, &wallet),
        None,
        Some(role),
    )
    .await?;
    tx.commit().await?;

    load_access_state(&state.db_pool, &wallet).await
}

pub async fn change_role(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, collaborator_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<ChangeRoleRequest>,
) -> AccessResult {
    let wallet = caller_wallet(&ctx)?;

    let mut tx = state.db_pool.begin().await?;
    let caller = lock_and_load_manager(&mut tx, business_id, &wallet).await?;
    let target = load_target(&mut tx, business_id, collaborator_id, &caller).await?;
    if !caller.role.can_manage(payload.role) {
        return Err(forbidden("You cannot grant this role"));
    }

    if target.role != payload.role {
        sqlx::query("UPDATE business_collaborators SET role = $1 WHERE id = $2")
            .bind(payload.role)
            .bind(target.id)
            .execute(&mut *tx)
            .await?;
        record_event(
            &mut tx,
            business_id,
            "role_changed",
            (&caller.name, &wallet),
            (&target.name, &target.wallet_address),
            Some(target.role),
            Some(payload.role),
        )
        .await?;
        tx.commit().await?;
    }

    load_access_state(&state.db_pool, &wallet).await
}

pub async fn revoke_collaborator(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, collaborator_id)): Path<(Uuid, Uuid)>,
) -> AccessResult {
    let wallet = caller_wallet(&ctx)?;

    let mut tx = state.db_pool.begin().await?;
    let caller = lock_and_load_manager(&mut tx, business_id, &wallet).await?;
    let target = load_target(&mut tx, business_id, collaborator_id, &caller).await?;

    sqlx::query("UPDATE business_collaborators SET status = 'revoked' WHERE id = $1")
        .bind(target.id)
        .execute(&mut *tx)
        .await?;
    let action = if target.status == CollaboratorStatus::Pending {
        "invitation_cancelled"
    } else {
        "access_revoked"
    };
    record_event(
        &mut tx,
        business_id,
        action,
        (&caller.name, &wallet),
        (&target.name, &target.wallet_address),
        Some(target.role),
        None,
    )
    .await?;
    tx.commit().await?;

    load_access_state(&state.db_pool, &wallet).await
}
