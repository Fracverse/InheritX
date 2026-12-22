//! Business Succession backend foundation (BE-BS-01).
//!
//! Coordinates business profiles, asset records, successor allocations,
//! multi-plan configuration, multi-party approvals, Soroban contract
//! interactions, and execution tracking under a unified domain and service
//! boundary.
//!
//! See `docs/business-succession-backend-architecture.md` for the full
//! architectural specification, ER diagrams, authorization matrix, Soroban
//! separation of responsibilities, and state transition graphs.

pub mod authz;
pub mod domain;
pub mod events;
pub mod profiles;
pub mod services;
pub mod soroban;

use crate::api::AppState;
use crate::auth::UserContext;
use crate::business_access::Role;
use crate::business_succession::authz::{authorize_business_action, AuthzError, SuccessionAction};
use crate::business_succession::domain::{ApprovalDecision, ApproverRole, SuccessionPlanStatus};
use crate::business_succession::services::{BusinessSuccessionService, ServiceError};
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

pub use authz::{AuthorizationPolicy, AuthorizedCaller};
pub use domain::{
    ApprovalQuorum, ApprovalRecord, AssetLedgerType, AssetVerificationStatus,
    BusinessProfileStatus, BusinessSuccessionOverview, BusinessSuccessionPlan, DomainError,
    PlanWithTransitions, SuccessorAllocation, SuccessorRecord, TriggerCondition,
};
pub use events::{DomainEvent, DomainEventType, OutboxStatus, RetryPolicy};
pub use profiles::{
    normalize_registration_key, validate_create_profile, validate_update_profile, BusinessProfile,
    BusinessProfileError, BusinessProfileRepository, CreateBusinessProfileInput,
    UpdateBusinessProfileInput,
};
pub use soroban::{
    derive_idempotency_key, ResponsibilityOwner, SorobanBoundaryError, SorobanInvocationReceipt,
    SorobanInvocationRequest, SorobanOperation, StellarSorobanAdapter, SuccessionTransactionRecord,
    TxLifecycleStatus,
};

#[derive(Debug, Deserialize)]
pub struct TransitionPlanRequest {
    pub target_status: SuccessionPlanStatus,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RecordApprovalRequest {
    pub decision: ApprovalDecision,
    #[serde(default)]
    pub reason: Option<String>,
}

fn coordinator(state: &AppState) -> BusinessSuccessionService {
    BusinessSuccessionService::new(state.db_pool.clone(), state.stellar_submit.clone())
}

fn required_action_for_transition(target: SuccessionPlanStatus) -> SuccessionAction {
    match target {
        SuccessionPlanStatus::Submitted => SuccessionAction::SubmitPlan,
        SuccessionPlanStatus::Active => SuccessionAction::ActivatePlan,
        SuccessionPlanStatus::Triggering => SuccessionAction::TriggerExecution,
        SuccessionPlanStatus::Cancelled => SuccessionAction::CancelPlan,
        _ => SuccessionAction::EditPlanDraft,
    }
}

fn approver_role_from_business_role(role: Role) -> ApproverRole {
    match role {
        Role::Owner => ApproverRole::Owner,
        Role::Admin => ApproverRole::Admin,
        Role::Editor | Role::Viewer => ApproverRole::Guardian,
    }
}

/// `GET /api/businesses/{business_id}/succession/overview`
pub async fn get_business_succession_overview(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> Response {
    if let Err(err) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewBusiness,
    )
    .await
    {
        return err.into_response();
    }

    match coordinator(&state).get_overview(business_id).await {
        Ok(overview) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": overview })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses/{business_id}/succession-plans`
pub async fn list_business_succession_plans(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> Response {
    if let Err(err) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewBusiness,
    )
    .await
    {
        return err.into_response();
    }

    match coordinator(&state)
        .plans
        .list_for_business(business_id)
        .await
    {
        Ok(plans) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": plans })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses/{business_id}/succession-plans/{plan_id}`
pub async fn get_business_succession_plan(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(err) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewBusiness,
    )
    .await
    {
        return err.into_response();
    }

    match coordinator(&state)
        .plans
        .get_plan(business_id, plan_id)
        .await
    {
        Ok(plan) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": plan })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/businesses/{business_id}/succession-plans/{plan_id}/transition`
pub async fn transition_business_succession_plan(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<TransitionPlanRequest>,
) -> Response {
    let action = required_action_for_transition(body.target_status);
    let caller = match authorize_business_action(&state.db_pool, &ctx, business_id, action).await {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };

    match coordinator(&state)
        .plans
        .transition_status(
            business_id,
            plan_id,
            body.target_status,
            &caller.wallet,
            body.reason.as_deref(),
        )
        .await
    {
        Ok(updated) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": updated })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/businesses/{business_id}/succession-plans/{plan_id}/approvals`
pub async fn record_business_succession_approval(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<RecordApprovalRequest>,
) -> Response {
    if matches!(
        body.decision,
        ApprovalDecision::Pending | ApprovalDecision::Expired
    ) {
        return ServiceError::Conflict(
            "approval decision must be 'approved' or 'rejected'".to_string(),
        )
        .into_response();
    }

    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ApprovePlan,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };

    let approver_role = approver_role_from_business_role(caller.role);
    match coordinator(&state)
        .approvals
        .record_decision(
            business_id,
            plan_id,
            &caller.wallet,
            approver_role,
            body.decision,
            body.reason.as_deref(),
        )
        .await
    {
        Ok((approval, quorum)) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "data": {
                    "approval": approval,
                    "quorum": quorum,
                }
            })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

// Re-export error types for integration tests and downstream modules.
pub use authz::AuthzError as BusinessSuccessionAuthzError;
pub use services::ServiceError as BusinessSuccessionServiceError;

#[allow(dead_code)]
fn _assert_authz_error_send_sync() {
    fn assert_impl<T: Send + Sync>() {}
    assert_impl::<AuthzError>();
}
