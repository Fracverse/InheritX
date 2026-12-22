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
use std::sync::Arc;
use uuid::Uuid;

const MAX_NAME_CHARS: usize = 120;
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
    registration_documents: Vec<String>,
    plan_ids: Vec<Uuid>,
    status: String,
    created_at: DateTime<Utc>,
    your_role: Role,
    can_manage_access: bool,
    /// Roles the caller may grant.
    manageable_roles: Vec<Role>,
    /// Empty unless the caller can manage access.
    collaborators: Vec<CollaboratorView>,
    /// Empty unless the caller can manage access.
    history: Vec<AccessEvent>,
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
    let memberships = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            String,
            String,
            String,
            String,
            String,
            String,
            String,
            Vec<String>,
            Vec<Uuid>,
            String,
            DateTime<Utc>,
            Role,
            CollaboratorStatus,
        ),
    >(
        "SELECT b.id, b.name, b.description, b.industry, b.registration_number,
                    b.country, b.address, b.website, b.logo_url,
                    ARRAY(SELECT jsonb_array_elements_text(b.registration_documents)),
                    ARRAY(SELECT plan_id FROM business_plan_links WHERE business_id = b.id ORDER BY plan_id),
                    b.status, b.created_at, c.role, c.status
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

    for (
        id,
        name,
        description,
        industry,
        registration_number,
        country,
        address,
        website,
        logo_url,
        registration_documents,
        plan_ids,
        business_status,
        created_at,
        role,
        status,
    ) in memberships
    {
        if status == CollaboratorStatus::Pending {
            invitations.push(InvitationView {
                business_id: id,
                business_name: name,
                role,
                invited_at: created_at,
            });
            continue;
        }

        let can_manage_access = role.can(Permission::ManageAccess);
        let (collaborators, history) = if can_manage_access {
            (
                load_collaborators(pool, id, role).await?,
                load_history(pool, id).await?,
            )
        } else {
            (Vec::new(), Vec::new())
        };

        businesses.push(BusinessView {
            id,
            name,
            description,
            industry,
            registration_number,
            country,
            address,
            website,
            logo_url,
            registration_documents,
            plan_ids,
            status: business_status,
            created_at,
            your_role: role,
            can_manage_access,
            manageable_roles: role.manageable_roles(),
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
    let name = clean_name(&payload.name)?;
    let owner_name = clean_name(&payload.owner_name)?;
    let status = payload.status.as_deref().unwrap_or("draft");
    if !matches!(status, "draft" | "pending") {
        return Err(AccessError::Rejected(
            StatusCode::BAD_REQUEST,
            "Business profile status is invalid",
        ));
    }
    if payload.registration_documents.len() > 10
        || payload
            .registration_documents
            .iter()
            .any(|document| Uuid::parse_str(document).is_err())
        || [&payload.website, &payload.logo_url].iter().any(|url| {
            !url.trim().is_empty() && !(url.starts_with("https://") || url.starts_with("http://"))
        })
    {
        return Err(AccessError::Rejected(
            StatusCode::BAD_REQUEST,
            "Business website, logo and document references are invalid",
        ));
    }
    if payload.registration_documents.len() > 10
        || payload
            .registration_documents
            .iter()
            .any(|document| Uuid::parse_str(document).is_err())
        || [&payload.website, &payload.logo_url].iter().any(|url| {
            !url.trim().is_empty() && !(url.starts_with("https://") || url.starts_with("http://"))
        })
    {
        return Err(AccessError::Rejected(
            StatusCode::BAD_REQUEST,
            "Business website, logo and document references must use HTTP or HTTPS URLs",
        ));
    }

    let mut tx = state.db_pool.begin().await?;
    for document_id in &payload.registration_documents {
        let owned = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM kyc_documents WHERE id = $1 AND owner_address = $2 AND document_type = 'business_registration')",
        )
        .bind(Uuid::parse_str(document_id).expect("validated document id"))
        .bind(&wallet)
        .fetch_one(&mut *tx)
        .await?;
        if !owned {
            return Err(forbidden(
                "You can attach only registration documents uploaded by this wallet",
            ));
        }
    }
    let (business_id,): (Uuid,) =
        sqlx::query_as("INSERT INTO businesses (owner_account, name, description, industry, registration_number, jurisdiction, country, address, website, logo_url, registration_documents, status) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) RETURNING id")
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
    for plan_id in &payload.plan_ids {
        let owns_plan = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM plans WHERE id = $1 AND owner_address = $2)",
        )
        .bind(plan_id)
        .bind(&wallet)
        .fetch_one(&mut *tx)
        .await?;
        if !owns_plan {
            return Err(forbidden("You can link only plans owned by this wallet"));
        }
        sqlx::query("INSERT INTO business_plan_links (business_id, plan_id) VALUES ($1, $2)")
            .bind(business_id)
            .bind(plan_id)
            .execute(&mut *tx)
            .await?;
    }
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
    let name = clean_name(&payload.name)?;
    let status = payload.status.as_deref().unwrap_or("draft");
    if !matches!(status, "draft" | "pending") {
        return Err(AccessError::Rejected(
            StatusCode::BAD_REQUEST,
            "Business profile status is invalid",
        ));
    }
    if payload.registration_documents.len() > 10
        || payload
            .registration_documents
            .iter()
            .any(|document| Uuid::parse_str(document).is_err())
        || [&payload.website, &payload.logo_url].iter().any(|url| {
            !url.trim().is_empty() && !(url.starts_with("https://") || url.starts_with("http://"))
        })
    {
        return Err(AccessError::Rejected(
            StatusCode::BAD_REQUEST,
            "Registration documents are invalid",
        ));
    }
    let mut tx = state.db_pool.begin().await?;
    lock_business(&mut tx, business_id).await?;
    let role = sqlx::query_as::<_, (Role,)>(
        "SELECT role FROM business_collaborators WHERE business_id = $1 AND wallet_address = $2 AND status = 'active' FOR UPDATE",
    ).bind(business_id).bind(&wallet).fetch_optional(&mut *tx).await?
        .map(|(role,)| role).ok_or(not_found("Business not found"))?;
    if !role.can(Permission::EditSuccession) {
        return Err(forbidden("You cannot edit this business profile"));
    }
    for document_id in &payload.registration_documents {
        let owned = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM kyc_documents WHERE id = $1 AND owner_address = $2 AND document_type = 'business_registration')",
        )
        .bind(Uuid::parse_str(document_id).expect("validated document id"))
        .bind(&wallet)
        .fetch_one(&mut *tx)
        .await?;
        if !owned {
            return Err(forbidden(
                "You can attach only registration documents uploaded by this wallet",
            ));
        }
    }
    for plan_id in &payload.plan_ids {
        let owns_plan = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM plans WHERE id = $1 AND owner_address = $2)",
        )
        .bind(plan_id)
        .bind(&wallet)
        .fetch_one(&mut *tx)
        .await?;
        if !owns_plan {
            return Err(forbidden("You can link only plans owned by this wallet"));
        }
    }
    sqlx::query(
        "UPDATE businesses SET name = $2, description = $3, industry = $4, registration_number = $5,
         country = $6, address = $7, website = $8, logo_url = $9, registration_documents = $10, status = $11
         WHERE id = $1",
    ).bind(business_id).bind(name).bind(payload.description.trim()).bind(payload.industry.trim())
      .bind(payload.registration_number.trim()).bind(payload.country.trim()).bind(payload.address.trim())
      .bind(payload.website.trim()).bind(payload.logo_url.trim()).bind(sqlx::types::Json(&payload.registration_documents))
      .bind(status).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM business_plan_links WHERE business_id = $1")
        .bind(business_id)
        .execute(&mut *tx)
        .await?;
    for plan_id in &payload.plan_ids {
        sqlx::query("INSERT INTO business_plan_links (business_id, plan_id) VALUES ($1, $2)")
            .bind(business_id)
            .bind(plan_id)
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
