//! Ownership and authorization rules for Business Succession.
//!
//! Conventions aligned with [`crate::business_access`]:
//! - Every business-scoped route requires a verified Stellar wallet signature
//!   (Ed25519 or SEP-53 via `signature_auth_middleware`).
//! - Platform admin JWTs are explicitly rejected for business succession data
//!   so tenant isolation is enforced strictly by business membership.
//! - Role checks re-read `business_collaborators` from PostgreSQL on every
//!   request so revocations and demotions take effect immediately.

use crate::auth::UserContext;
use crate::business_access::{caller_wallet, Permission, Role};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

/// Domain-level actions governed by Business Succession RBAC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuccessionAction {
    ViewBusiness,
    UpdateBusinessProfile,
    ArchiveBusiness,
    ManageCollaborators,
    ManageAdmins,
    RegisterAsset,
    RemoveAsset,
    ManageSuccessors,
    ManageGuardians,
    EditPlanDraft,
    ManageProofOfLife,
    SubmitPlan,
    ApprovePlan,
    ActivatePlan,
    TriggerExecution,
    CancelPlan,
    ViewExecutionStatus,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AuthzError {
    #[error("wallet signature authentication is required")]
    WalletRequired,
    #[error("caller is not an active member of this business")]
    NotBusinessMember,
    #[error("role '{role:?}' is not permitted to perform '{action:?}'")]
    Forbidden {
        role: Role,
        action: SuccessionAction,
    },
    #[error("authorization lookup failed")]
    LookupFailed,
}

impl AuthzError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::WalletRequired => StatusCode::UNAUTHORIZED,
            Self::NotBusinessMember | Self::Forbidden { .. } => StatusCode::FORBIDDEN,
            Self::LookupFailed => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for AuthzError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let message = match self {
            Self::LookupFailed => "Unable to verify business permissions".to_string(),
            other => other.to_string(),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

/// Pure, stateless authorization policy mapping Business Succession actions
/// to the canonical [`Role`] / [`Permission`] model from [`crate::business_access`].
pub struct AuthorizationPolicy;

impl AuthorizationPolicy {
    /// Returns the minimum [`Permission`] required for an action, or `None`
    /// when the action is restricted exclusively to the business `Owner`.
    pub fn required_permission(action: SuccessionAction) -> Option<Permission> {
        use SuccessionAction::*;
        match action {
            ViewBusiness | ViewExecutionStatus => Some(Permission::ViewSuccession),
            RegisterAsset | RemoveAsset | ManageSuccessors | EditPlanDraft => {
                Some(Permission::EditSuccession)
            }
            UpdateBusinessProfile | ManageCollaborators | ApprovePlan => {
                Some(Permission::ManageAccess)
            }
            ManageAdmins => Some(Permission::ManageAdmins),
            // High-impact lifecycle actions require the business Owner.
            ArchiveBusiness | ManageGuardians | ManageProofOfLife | SubmitPlan | ActivatePlan
            | TriggerExecution | CancelPlan => None,
        }
    }

    /// Evaluates whether `role` is allowed to perform `action`.
    pub fn authorize(role: Role, action: SuccessionAction) -> Result<(), AuthzError> {
        let allowed = match Self::required_permission(action) {
            Some(permission) => role.can(permission),
            None => role == Role::Owner,
        };
        if allowed {
            Ok(())
        } else {
            Err(AuthzError::Forbidden { role, action })
        }
    }
}

/// Verified identity and active role of a caller within a specific business.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedCaller {
    pub wallet: String,
    pub business_id: Uuid,
    pub role: Role,
}

/// Extracts the authenticated Stellar wallet from [`UserContext`] (rejecting
/// admin JWTs), looks up their active role in `business_collaborators`, and
/// checks [`AuthorizationPolicy::authorize`].
pub async fn authorize_business_action(
    pool: &PgPool,
    ctx: &UserContext,
    business_id: Uuid,
    action: SuccessionAction,
) -> Result<AuthorizedCaller, AuthzError> {
    let wallet = caller_wallet(ctx).map_err(|_| AuthzError::WalletRequired)?;

    let role = sqlx::query_scalar::<_, Role>(
        "SELECT role
         FROM business_collaborators
         WHERE business_id = $1
           AND wallet_address = $2
           AND status = 'active'",
    )
    .bind(business_id)
    .bind(&wallet)
    .fetch_optional(pool)
    .await
    .map_err(|_| AuthzError::LookupFailed)?
    .ok_or(AuthzError::NotBusinessMember)?;

    AuthorizationPolicy::authorize(role, action)?;

    Ok(AuthorizedCaller {
        wallet,
        business_id,
        role,
    })
}
