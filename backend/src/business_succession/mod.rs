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
pub mod eligibility;
pub mod events;
pub mod profiles;
pub mod receipts;
pub mod services;
pub mod soroban;
pub mod verification;

use crate::api::AppState;
use crate::auth::UserContext;
use crate::business_access::caller_wallet;
use crate::business_succession::authz::{authorize_business_action, AuthzError, SuccessionAction};
use crate::business_succession::domain::{ApprovalDecision, SuccessionPlanStatus};
use crate::business_succession::profiles::DEFAULT_PAGE_SIZE;
use crate::business_succession::services::{
    BusinessSuccessionService, GuardianInput, ServiceError,
};
use axum::extract::{Extension, Path, Query, State};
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
    PlanWithTransitions, SuccessorAllocation, SuccessorRecord, TransferReceipt, TriggerCondition,
};
pub use events::{DomainEvent, DomainEventType, OutboxStatus, RetryPolicy};
pub use profiles::{
    normalize_registration_key, validate_create_profile, validate_create_profile_fields,
    validate_update_profile, validate_update_profile_fields, BusinessProfile, BusinessProfileError,
    BusinessProfileRepository, CreateBusinessProfileInput, PaginatedBusinessProfiles,
    PaginationMeta, UpdateBusinessProfileInput,
};
pub use soroban::{
    derive_idempotency_key, ResponsibilityOwner, SorobanBoundaryError, SorobanInvocationReceipt,
    SorobanInvocationRequest, SorobanOperation, StellarSorobanAdapter, SuccessionTransactionRecord,
    TxLifecycleStatus,
};
pub use verification::{
    get_business_verification_by_id, get_business_verification_status,
    list_business_verifications_for_review, require_authorized_reviewer,
    review_business_verification, submit_business_verification, validate_review_decision,
    validate_submission, BusinessVerificationDetails, BusinessVerificationRecord,
    BusinessVerificationService, EvidenceInput, EvidenceType, ReviewDecisionAction,
    ReviewDecisionRequest, SubmitVerificationRequest, VerificationError,
    VerificationEvidenceRecord, VerificationHistoryEntry, VerificationStatus,
};

pub use receipts::TransferReceiptService;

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

#[derive(Debug, Deserialize)]
pub struct GenerateOnChainReceiptRequest {
    pub transaction_id: Uuid,
    #[serde(default)]
    pub confirmation_signature: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct GenerateOffChainReceiptRequest {
    pub plan_id: Uuid,
    pub asset_id: Uuid,
    pub successor_id: Uuid,
    pub external_reference: String,
    #[serde(default)]
    pub transfer_description: Option<String>,
    #[serde(default)]
    pub confirmation_signature: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ListTransactionsQuery {
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct CheckAssetsEligibilityRequest {
    pub asset_ids: Vec<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct CreateBusinessProfileHttpRequest {
    pub name: String,
    #[serde(default)]
    pub owner_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub industry: String,
    #[serde(default)]
    pub registration_number: String,
    #[serde(default)]
    pub jurisdiction: String,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub website: String,
    #[serde(default)]
    pub logo_url: String,
    #[serde(default)]
    pub status: Option<BusinessProfileStatus>,
}

#[derive(Debug, Deserialize, Default)]
pub struct ListBusinessProfilesQuery {
    pub page: Option<u32>,
    pub limit: Option<u32>,
    pub status: Option<BusinessProfileStatus>,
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

    let wallet = match caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return AuthzError::WalletRequired.into_response(),
    };
    match coordinator(&state)
        .approvals
        .record_decision(
            business_id,
            plan_id,
            &wallet,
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

/// `GET /api/businesses/{business_id}/succession-plans/{plan_id}/guardians`
pub async fn list_business_succession_guardians(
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
        .guardians
        .list_for_plan(business_id, plan_id)
        .await
    {
        Ok(guardians) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": guardians })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/businesses/{business_id}/succession-plans/{plan_id}/guardians`
pub async fn add_business_succession_guardian(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<CreateGuardianHttpRequest>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ManageGuardians,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };
    let wallet_address =
        match stellar_strkey::ed25519::PublicKey::from_string(body.wallet_address.trim()) {
            Ok(wallet) => wallet.to_string(),
            Err(_) => {
                return ServiceError::Conflict("guardian wallet address is invalid".to_string())
                    .into_response()
            }
        };
    let input = GuardianInput {
        wallet_address,
        name: body.name,
        email: body.email,
        phone: body.phone,
        responsibility: body.responsibility,
    };
    match coordinator(&state)
        .guardians
        .add(business_id, plan_id, &caller.wallet, &input)
        .await
    {
        Ok(guardian) => (
            StatusCode::CREATED,
            Json(json!({ "status": "ok", "data": guardian })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `PUT /api/businesses/{business_id}/succession-plans/{plan_id}/guardians/{guardian_id}`
pub async fn update_business_succession_guardian(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id, guardian_id)): Path<(Uuid, Uuid, Uuid)>,
    Json(body): Json<CreateGuardianHttpRequest>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ManageGuardians,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };
    let wallet_address =
        match stellar_strkey::ed25519::PublicKey::from_string(body.wallet_address.trim()) {
            Ok(wallet) => wallet.to_string(),
            Err(_) => {
                return ServiceError::Conflict("guardian wallet address is invalid".to_string())
                    .into_response()
            }
        };
    let input = GuardianInput {
        wallet_address,
        name: body.name,
        email: body.email,
        phone: body.phone,
        responsibility: body.responsibility,
    };
    match coordinator(&state)
        .guardians
        .update(business_id, plan_id, guardian_id, &caller.wallet, &input)
        .await
    {
        Ok(guardian) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": guardian })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `DELETE /api/businesses/{business_id}/succession-plans/{plan_id}/guardians/{guardian_id}`
pub async fn remove_business_succession_guardian(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id, guardian_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ManageGuardians,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };
    match coordinator(&state)
        .guardians
        .remove(business_id, plan_id, guardian_id, &caller.wallet)
        .await
    {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "removed": true })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/businesses/{business_id}/succession-plans/{plan_id}/approval-requests`
pub async fn create_business_succession_approval_request(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<CreateApprovalRequestHttpRequest>,
) -> Response {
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
    match coordinator(&state)
        .approvals
        .create_request(
            business_id,
            plan_id,
            &caller.wallet,
            body.expires_in_seconds.unwrap_or(604_800),
        )
        .await
    {
        Ok(request) => {
            let guardians = match coordinator(&state)
                .guardians
                .list_for_plan(business_id, plan_id)
                .await
            {
                Ok(guardians) => guardians,
                Err(err) => {
                    tracing::error!(%err, %plan_id, %request.id, "Approval request was created but guardian recipients could not be loaded");
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({
                            "error": "Approval request was created, but guardian notifications could not be prepared",
                            "request_id": request.id,
                        })),
                    )
                        .into_response();
                }
            };
            let mut notified = 0usize;
            let mut notification_failures = Vec::new();
            for guardian in guardians.iter().filter(|guardian| {
                !matches!(guardian.invitation_status.as_str(), "revoked" | "declined")
            }) {
                match crate::email::send_guardian_approval_request(
                    &guardian.email,
                    &guardian.name,
                    plan_id,
                    request.id,
                    request.expires_at,
                )
                .await
                {
                    Ok(()) => notified += 1,
                    Err(error) => {
                        tracing::error!(
                            %error,
                            guardian_id = %guardian.id,
                            %request.id,
                            "Failed to notify assigned guardian"
                        );
                        notification_failures.push(guardian.id);
                    }
                }
            }
            (
                StatusCode::CREATED,
                Json(json!({
                    "status": "ok",
                    "data": request,
                    "notifications": {
                        "sent": notified,
                        "failed_guardian_ids": notification_failures,
                    }
                })),
            )
                .into_response()
        }
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses/{business_id}/succession-plans/{plan_id}/approvals`
pub async fn list_business_succession_approvals(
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
        .approvals
        .list_for_plan(business_id, plan_id)
        .await
    {
        Ok(approvals) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": approvals })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `PUT /api/businesses/{business_id}/succession-plans/{plan_id}/proof-of-life`
pub async fn link_business_succession_proof_of_life(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<LinkProofOfLifeHttpRequest>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ManageProofOfLife,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };
    match coordinator(&state)
        .proof_of_life
        .link_core_plan(business_id, plan_id, body.linked_plan_id, &caller.wallet)
        .await
    {
        Ok(linked_plan_id) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "linked_plan_id": linked_plan_id })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/businesses/{business_id}/succession-plans/{plan_id}/check-ins`
pub async fn record_business_succession_check_in(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ManageProofOfLife,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };
    match coordinator(&state)
        .proof_of_life
        .record_check_in(business_id, plan_id, &caller.wallet)
        .await
    {
        Ok(check_in) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": check_in })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses/{business_id}/succession-plans/{plan_id}/check-ins`
pub async fn list_business_succession_check_ins(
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
        .proof_of_life
        .list_check_ins(business_id, plan_id)
        .await
    {
        Ok(events) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": events })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

// Re-export error types for integration tests and downstream modules.
pub use authz::AuthzError as BusinessSuccessionAuthzError;
pub use services::ServiceError as BusinessSuccessionServiceError;

// ── Business Profile CRUD Handlers (BE-BS-03) ────────────────────────────────

/// `POST /api/business-profiles`
pub async fn create_business_profile(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Json(body): Json<CreateBusinessProfileHttpRequest>,
) -> Response {
    let wallet = match caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return AuthzError::WalletRequired.into_response(),
    };

    let input = CreateBusinessProfileInput {
        owner_account: wallet,
        name: body.name,
        description: body.description,
        industry: body.industry,
        registration_number: body.registration_number,
        jurisdiction: body.jurisdiction,
        country: body.country,
        address: body.address,
        website: body.website,
        logo_url: body.logo_url,
        status: body.status,
    };

    let repo = BusinessProfileRepository::new(state.db_pool.clone());
    match repo.create_with_owner(&input, &body.owner_name).await {
        Ok(profile) => (
            StatusCode::CREATED,
            Json(json!({ "status": "ok", "data": profile })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses` and `GET /api/business-profiles`
pub async fn list_business_profiles(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Query(query): Query<ListBusinessProfilesQuery>,
) -> Response {
    let wallet = match caller_wallet(&ctx) {
        Ok(wallet) => wallet,
        Err(_) => return AuthzError::WalletRequired.into_response(),
    };

    let page = query.page.unwrap_or(1);
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE);
    let repo = BusinessProfileRepository::new(state.db_pool.clone());

    match repo
        .list_for_member_paginated(&wallet, query.status, page, limit)
        .await
    {
        Ok(result) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "data": result.items,
                "pagination": result.pagination,
            })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses/{id}` and `GET /api/business-profiles/{id}`
pub async fn get_business_profile(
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

    let repo = BusinessProfileRepository::new(state.db_pool.clone());
    match repo.find_by_id(business_id, false).await {
        Ok(Some(profile)) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": profile })),
        )
            .into_response(),
        Ok(None) => BusinessProfileError::NotFound.into_response(),
        Err(err) => err.into_response(),
    }
}

/// `PATCH /api/businesses/{id}`, `PUT /api/business-profiles/{id}`, `PATCH /api/business-profiles/{id}`
pub async fn update_business_profile(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(body): Json<UpdateBusinessProfileInput>,
) -> Response {
    if let Err(err) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::UpdateBusinessProfile,
    )
    .await
    {
        return err.into_response();
    }

    if let Err(err) = validate_update_profile_fields(&body) {
        return err.into_response();
    }

    let repo = BusinessProfileRepository::new(state.db_pool.clone());
    match repo.update(business_id, &body).await {
        Ok(profile) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": profile })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `DELETE /api/businesses/{id}` and `DELETE /api/business-profiles/{id}`
pub async fn archive_business_profile(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ArchiveBusiness,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };

    let repo = BusinessProfileRepository::new(state.db_pool.clone());
    match repo.archive_if_eligible(business_id, &caller.wallet).await {
        Ok(profile) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "data": profile,
                "archived": true,
            })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

// ── Transfer Receipt Handlers (BE-BS-23 / Issue #1358) ───────────────────────

/// `POST /api/businesses/{business_id}/succession/receipts/on-chain`
///
/// Generates a receipt for a confirmed on-chain transfer. Idempotent: returns
/// existing receipt if already generated for the given transaction_id.
pub async fn generate_onchain_receipt(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(body): Json<GenerateOnChainReceiptRequest>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewExecutionStatus,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };

    match coordinator(&state)
        .receipts
        .generate_onchain_receipt(
            body.transaction_id,
            &caller.wallet,
            body.confirmation_signature.as_deref(),
        )
        .await
    {
        Ok(receipt) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": receipt })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/businesses/{business_id}/succession/receipts/off-chain`
///
/// Generates a receipt for a confirmed off-chain transfer. Idempotent: returns
/// existing receipt if already generated for the given asset_id + successor_id.
pub async fn generate_offchain_receipt(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(body): Json<GenerateOffChainReceiptRequest>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewExecutionStatus,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };

    match coordinator(&state)
        .receipts
        .generate_offchain_receipt(
            business_id,
            body.plan_id,
            body.asset_id,
            body.successor_id,
            &body.external_reference,
            body.transfer_description.as_deref(),
            &caller.wallet,
            body.confirmation_signature.as_deref(),
        )
        .await
    {
        Ok(receipt) => (
            StatusCode::CREATED,
            Json(json!({ "status": "ok", "data": receipt })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses/{business_id}/succession-plans/{plan_id}/receipts`
///
/// Lists all transfer receipts for a succession plan, ordered by confirmation
/// time (newest first). Requires ViewExecutionStatus permission.
pub async fn list_plan_receipts(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(err) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewExecutionStatus,
    )
    .await
    {
        return err.into_response();
    }

    match coordinator(&state)
        .receipts
        .list_receipts_for_plan(business_id, plan_id)
        .await
    {
        Ok(receipts) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": receipts })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses/{business_id}/succession/receipts/{receipt_id}`
///
/// Retrieves a single transfer receipt by ID. Enforces authorization via
/// business_id membership check.
pub async fn get_receipt(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, receipt_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(err) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewExecutionStatus,
    )
    .await
    {
        return err.into_response();
    }

    match coordinator(&state)
        .receipts
        .get_receipt(business_id, receipt_id)
        .await
    {
        Ok(receipt) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": receipt })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

// ── Transaction Tracking Handlers (BE-BS-22 / Issue #1357) ───────────────────

/// `GET /api/businesses/{business_id}/succession/transactions`
///
/// Lists all Soroban contract transactions for a business, ordered by created_at DESC.
/// Supports optional `limit` query parameter (default 100, max 1000).
pub async fn list_business_transactions(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Query(query): Query<ListTransactionsQuery>,
) -> Response {
    if let Err(err) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewExecutionStatus,
    )
    .await
    {
        return err.into_response();
    }

    match coordinator(&state)
        .execution
        .list_transactions_for_business(business_id, query.limit)
        .await
    {
        Ok(transactions) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": transactions })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses/{business_id}/succession-plans/{plan_id}/transactions`
///
/// Lists all Soroban contract transactions for a succession plan, ordered by created_at DESC.
pub async fn list_plan_transactions(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(err) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewExecutionStatus,
    )
    .await
    {
        return err.into_response();
    }

    match coordinator(&state)
        .execution
        .list_transactions_for_plan(business_id, plan_id)
        .await
    {
        Ok(transactions) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": transactions })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses/{business_id}/succession/transactions/{transaction_id}`
///
/// Retrieves a single Soroban contract transaction by ID.
/// Enforces business authorization via business_id check.
pub async fn get_transaction(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, transaction_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(err) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewExecutionStatus,
    )
    .await
    {
        return err.into_response();
    }

    match coordinator(&state)
        .execution
        .get_transaction(business_id, transaction_id)
        .await
    {
        Ok(transaction) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": transaction })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/businesses/{business_id}/succession/transactions/{transaction_id}/reconcile`
///
/// Manually triggers transaction status reconciliation by polling Stellar RPC.
/// Useful for debugging or forcing status updates after network issues.
pub async fn reconcile_transaction(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, transaction_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewExecutionStatus,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };

    // Verify transaction belongs to business
    match coordinator(&state)
        .execution
        .get_transaction(business_id, transaction_id)
        .await
    {
        Ok(_) => {} // Transaction exists and belongs to business
        Err(err) => return err.into_response(),
    }

    match coordinator(&state)
        .execution
        .reconcile_transaction_status(transaction_id)
        .await
    {
        Ok(updated_transaction) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "data": updated_transaction,
                "reconciled_by": caller.wallet,
            })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

// ── Asset Eligibility Handlers (Issue #1343) ─────────────────────────────────

/// `GET /api/businesses/{business_id}/assets/{asset_id}/eligibility`
///
/// Checks if a single asset is eligible for inclusion in a succession plan.
/// Performs all 6 validation checks and returns detailed eligibility result.
pub async fn check_asset_eligibility(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, asset_id)): Path<(Uuid, Uuid)>,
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

    let eligibility_service = crate::business_succession::eligibility::AssetEligibilityService::new(
        state.db_pool.clone(),
    );

    match eligibility_service
        .check_asset_eligibility(business_id, asset_id)
        .await
    {
        Ok(eligibility) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": eligibility })),
        )
            .into_response(),
        Err(crate::business_succession::eligibility::EligibilityError::AssetNotFound) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Asset not found or does not belong to this business" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Eligibility check failed: {}", e) })),
        )
            .into_response(),
    }
}

/// `POST /api/businesses/{business_id}/assets/eligibility/batch`
///
/// Checks eligibility for multiple assets in a single request.
/// Returns array of eligibility results, one per asset.
pub async fn check_multiple_assets_eligibility(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(body): Json<CheckAssetsEligibilityRequest>,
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

    let eligibility_service = crate::business_succession::eligibility::AssetEligibilityService::new(
        state.db_pool.clone(),
    );

    match eligibility_service
        .check_multiple_assets(business_id, &body.asset_ids)
        .await
    {
        Ok(eligibilities) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": eligibilities })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Batch eligibility check failed: {}", e) })),
        )
            .into_response(),
    }
}

/// `GET /api/businesses/{business_id}/succession-plans/{plan_id}/assets/eligibility`
///
/// Revalidates eligibility for all assets assigned to a plan.
/// Returns only assets that are NOW ineligible (eligibility may have changed since assignment).
/// Used before plan activation to ensure all assets are still valid.
pub async fn revalidate_plan_assets(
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

    let eligibility_service = crate::business_succession::eligibility::AssetEligibilityService::new(
        state.db_pool.clone(),
    );

    match eligibility_service
        .revalidate_plan_assets(business_id, plan_id)
        .await
    {
        Ok(ineligible_assets) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "data": {
                    "ineligible_count": ineligible_assets.len(),
                    "ineligible_assets": ineligible_assets,
                }
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Revalidation failed: {}", e) })),
        )
            .into_response(),
    }
}

#[allow(dead_code)]
fn _assert_authz_error_send_sync() {
    fn assert_impl<T: Send + Sync>() {}
    assert_impl::<AuthzError>();
}
