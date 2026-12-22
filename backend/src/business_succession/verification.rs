//! Business ownership verification workflow (BE-BS-04).
//!
//! Coordinates verification submissions by business owners/admins, evidence
//! attachment, manual reviewer decisions (approve, reject, request additional
//! documents), reviewer identity/timestamp recording, and append-only
//! verification history.

use crate::api::AppState;
use crate::auth::UserContext;
use crate::business_succession::authz::{authorize_business_action, SuccessionAction};
use crate::business_succession::domain::BusinessProfileStatus;
use crate::business_succession::events::{record_event_in_tx, DomainEvent, DomainEventType};
use crate::business_succession::profiles::{PaginationMeta, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE};
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::Arc;
use thiserror::Error;
use uuid::Uuid;

pub const MAX_EVIDENCE_ITEMS_PER_SUBMISSION: usize = 20;
pub const MAX_NOTES_CHARS: usize = 2_000;
pub const MAX_LABEL_CHARS: usize = 200;
pub const MAX_REASON_CHARS: usize = 2_000;

// ── Verification States & Decisions ──────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum VerificationStatus {
    Draft,
    Submitted,
    UnderReview,
    AdditionalDocumentsRequired,
    Approved,
    Rejected,
}

impl VerificationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Submitted => "submitted",
            Self::UnderReview => "under_review",
            Self::AdditionalDocumentsRequired => "additional_documents_required",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }

    pub fn allowed_transitions(self) -> &'static [VerificationStatus] {
        use VerificationStatus::*;
        match self {
            Draft => &[Submitted],
            Submitted => &[UnderReview, AdditionalDocumentsRequired, Approved, Rejected],
            UnderReview => &[AdditionalDocumentsRequired, Approved, Rejected],
            AdditionalDocumentsRequired => &[Submitted, Rejected],
            Rejected => &[Submitted], // owner may resubmit with corrected evidence
            Approved => &[],
        }
    }

    pub fn can_transition_to(self, target: Self) -> bool {
        self.allowed_transitions().contains(&target)
    }

    pub fn transition(self, target: Self) -> Result<Self, VerificationError> {
        if self.can_transition_to(target) {
            Ok(target)
        } else {
            Err(VerificationError::InvalidTransition {
                from: self.as_str().to_string(),
                to: target.as_str().to_string(),
            })
        }
    }

    /// Maps the verification workflow status to the coarse `businesses.status`
    /// column so profile queries reflect verification progress.
    pub fn to_business_profile_status(self) -> BusinessProfileStatus {
        match self {
            Self::Draft => BusinessProfileStatus::Draft,
            Self::Submitted | Self::UnderReview | Self::AdditionalDocumentsRequired => {
                BusinessProfileStatus::Pending
            }
            Self::Approved => BusinessProfileStatus::Verified,
            Self::Rejected => BusinessProfileStatus::Rejected,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum EvidenceType {
    CertificateOfIncorporation,
    ShareholderRegister,
    BoardResolution,
    TaxRegistration,
    GovernmentId,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecisionAction {
    StartReview,
    Approve,
    Reject,
    RequestAdditionalDocuments,
}

impl ReviewDecisionAction {
    pub fn target_status(self) -> VerificationStatus {
        match self {
            Self::StartReview => VerificationStatus::UnderReview,
            Self::Approve => VerificationStatus::Approved,
            Self::Reject => VerificationStatus::Rejected,
            Self::RequestAdditionalDocuments => VerificationStatus::AdditionalDocumentsRequired,
        }
    }

    pub fn history_action(self) -> &'static str {
        match self {
            Self::StartReview => "review_started",
            Self::Approve => "approved",
            Self::Reject => "rejected",
            Self::RequestAdditionalDocuments => "additional_documents_requested",
        }
    }

    pub fn requires_reason(self) -> bool {
        matches!(self, Self::Reject | Self::RequestAdditionalDocuments)
    }
}

// ── Errors ───────────────────────────────────────────────────────────────────

#[derive(Debug, Error)]
pub enum VerificationError {
    #[error("invalid verification request")]
    ValidationFields(BTreeMap<String, String>),
    #[error("only authorized reviewers may perform this action")]
    ReviewerForbidden,
    #[error("verification record not found")]
    NotFound,
    #[error("invalid verification state transition from '{from}' to '{to}'")]
    InvalidTransition { from: String, to: String },
    #[error("verification conflict: {0}")]
    Conflict(String),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

impl VerificationError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::ValidationFields(_) => StatusCode::BAD_REQUEST,
            Self::ReviewerForbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::InvalidTransition { .. } | Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Database(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for VerificationError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        match self {
            Self::ValidationFields(errors) => (
                status,
                Json(json!({
                    "error": "Invalid verification payload",
                    "errors": errors,
                })),
            )
                .into_response(),
            Self::Database(_) => (
                status,
                Json(json!({ "error": "An internal database error occurred" })),
            )
                .into_response(),
            other => (status, Json(json!({ "error": other.to_string() }))).into_response(),
        }
    }
}

// ── Database Models & Wire Types ─────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct BusinessVerificationRecord {
    pub id: Uuid,
    pub business_id: Uuid,
    pub submitted_by: String,
    pub status: VerificationStatus,
    pub submission_notes: String,
    pub reviewer_id: Option<String>,
    pub decision_reason: Option<String>,
    pub requested_documents: serde_json::Value,
    pub submitted_at: DateTime<Utc>,
    pub reviewed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct VerificationEvidenceRecord {
    pub id: Uuid,
    pub verification_id: Uuid,
    pub business_id: Uuid,
    pub document_id: Option<Uuid>,
    pub evidence_type: EvidenceType,
    pub label: String,
    pub reference_url: String,
    pub submitted_by: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct VerificationHistoryEntry {
    pub id: i64,
    pub verification_id: Uuid,
    pub business_id: Uuid,
    pub action: String,
    pub actor_id: String,
    pub actor_type: String,
    pub from_status: Option<String>,
    pub to_status: String,
    pub reason: Option<String>,
    pub requested_documents: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusinessVerificationDetails {
    #[serde(flatten)]
    pub verification: BusinessVerificationRecord,
    pub allowed_transitions: Vec<VerificationStatus>,
    pub evidence: Vec<VerificationEvidenceRecord>,
    pub history: Vec<VerificationHistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceInput {
    pub document_id: Option<Uuid>,
    pub evidence_type: EvidenceType,
    pub label: String,
    #[serde(default)]
    pub reference_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitVerificationRequest {
    #[serde(default)]
    pub submission_notes: String,
    pub evidence: Vec<EvidenceInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewDecisionRequest {
    pub action: ReviewDecisionAction,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub requested_documents: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct ListVerificationsQuery {
    pub status: Option<VerificationStatus>,
    pub page: Option<u32>,
    pub limit: Option<u32>,
}

// ── Validation & Reviewer Authorization ──────────────────────────────────────

/// Validates a business ownership verification submission payload.
pub fn validate_submission(req: &SubmitVerificationRequest) -> Result<(), VerificationError> {
    let mut errors = BTreeMap::new();

    if req.submission_notes.chars().count() > MAX_NOTES_CHARS {
        errors.insert(
            "submission_notes".to_string(),
            format!("Submission notes must be {MAX_NOTES_CHARS} characters or fewer"),
        );
    }

    if req.evidence.is_empty() {
        errors.insert(
            "evidence".to_string(),
            "At least one ownership evidence item is required".to_string(),
        );
    } else if req.evidence.len() > MAX_EVIDENCE_ITEMS_PER_SUBMISSION {
        errors.insert(
            "evidence".to_string(),
            format!("At most {MAX_EVIDENCE_ITEMS_PER_SUBMISSION} evidence items may be attached"),
        );
    }

    for (idx, item) in req.evidence.iter().enumerate() {
        let label = item.label.trim();
        if label.is_empty() || label.chars().count() > MAX_LABEL_CHARS {
            errors.insert(
                format!("evidence.{idx}.label"),
                format!("Evidence label must be between 1 and {MAX_LABEL_CHARS} characters"),
            );
        }
        let url = item.reference_url.trim();
        if !url.is_empty() && !(url.starts_with("https://") || url.starts_with("http://")) {
            errors.insert(
                format!("evidence.{idx}.reference_url"),
                "Evidence reference_url must start with http:// or https://".to_string(),
            );
        }
        if item.document_id.is_none() && url.is_empty() {
            errors.insert(
                format!("evidence.{idx}"),
                "Each evidence item must include either document_id or reference_url".to_string(),
            );
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(VerificationError::ValidationFields(errors))
    }
}

/// Validates a reviewer decision payload (enforcing required reasons and
/// requested document descriptions where applicable).
pub fn validate_review_decision(req: &ReviewDecisionRequest) -> Result<(), VerificationError> {
    let mut errors = BTreeMap::new();

    let reason = req.reason.as_deref().unwrap_or("").trim();
    if req.action.requires_reason() && reason.is_empty() {
        errors.insert(
            "reason".to_string(),
            "A decision reason is required when rejecting or requesting additional documents"
                .to_string(),
        );
    }
    if reason.chars().count() > MAX_REASON_CHARS {
        errors.insert(
            "reason".to_string(),
            format!("Reason must be {MAX_REASON_CHARS} characters or fewer"),
        );
    }

    if req.action == ReviewDecisionAction::RequestAdditionalDocuments {
        let valid_docs: Vec<&str> = req
            .requested_documents
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if valid_docs.is_empty() {
            errors.insert(
                "requested_documents".to_string(),
                "At least one requested document item is required".to_string(),
            );
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(VerificationError::ValidationFields(errors))
    }
}

/// Verifies that the authenticated caller holds an authorized reviewer role
/// (`admin`, `super_admin`, `reviewer`, or `compliance`).
pub fn require_authorized_reviewer(ctx: &UserContext) -> Result<String, VerificationError> {
    let role = ctx.role.trim().to_ascii_lowercase();
    if matches!(
        role.as_str(),
        "admin" | "super_admin" | "reviewer" | "compliance"
    ) && !ctx.user_id.trim().is_empty()
    {
        Ok(ctx.user_id.clone())
    } else {
        Err(VerificationError::ReviewerForbidden)
    }
}

// ── Service ──────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct BusinessVerificationService {
    pool: PgPool,
}

impl BusinessVerificationService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Submits (or resubmits after `additional_documents_required` / `rejected`)
    /// a business ownership verification request and associates evidence.
    pub async fn submit(
        &self,
        business_id: Uuid,
        submitted_by: &str,
        req: &SubmitVerificationRequest,
    ) -> Result<BusinessVerificationDetails, VerificationError> {
        validate_submission(req)?;

        let mut tx = self.pool.begin().await?;

        let business_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM businesses WHERE id = $1 AND deleted_at IS NULL FOR UPDATE)",
        )
        .bind(business_id)
        .fetch_one(&mut *tx)
        .await?;
        if !business_exists {
            return Err(VerificationError::NotFound);
        }

        let latest = sqlx::query_as::<_, BusinessVerificationRecord>(
            "SELECT id, business_id, submitted_by, status, submission_notes,
                    reviewer_id, decision_reason, requested_documents,
                    submitted_at, reviewed_at, created_at, updated_at
             FROM business_verifications
             WHERE business_id = $1
             ORDER BY created_at DESC
             LIMIT 1
             FOR UPDATE",
        )
        .bind(business_id)
        .fetch_optional(&mut *tx)
        .await?;

        let (record, history_action, from_status) = match latest {
            Some(existing)
                if matches!(
                    existing.status,
                    VerificationStatus::Submitted | VerificationStatus::UnderReview
                ) =>
            {
                return Err(VerificationError::Conflict(format!(
                    "a verification submission is already '{}'",
                    existing.status.as_str()
                )));
            }
            Some(existing)
                if matches!(
                    existing.status,
                    VerificationStatus::Draft
                        | VerificationStatus::AdditionalDocumentsRequired
                        | VerificationStatus::Rejected
                ) =>
            {
                let next = existing.status.transition(VerificationStatus::Submitted)?;
                let updated = sqlx::query_as::<_, BusinessVerificationRecord>(
                    "UPDATE business_verifications
                     SET status = $1,
                         submitted_by = $2,
                         submission_notes = $3,
                         requested_documents = '[]'::jsonb,
                         submitted_at = NOW(),
                         updated_at = NOW()
                     WHERE id = $4
                     RETURNING id, business_id, submitted_by, status, submission_notes,
                               reviewer_id, decision_reason, requested_documents,
                               submitted_at, reviewed_at, created_at, updated_at",
                )
                .bind(next)
                .bind(submitted_by)
                .bind(req.submission_notes.trim())
                .bind(existing.id)
                .fetch_one(&mut *tx)
                .await?;
                (
                    updated,
                    "resubmitted",
                    Some(existing.status.as_str().to_string()),
                )
            }
            _ => {
                let inserted = sqlx::query_as::<_, BusinessVerificationRecord>(
                    "INSERT INTO business_verifications
                        (business_id, submitted_by, status, submission_notes)
                     VALUES ($1, $2, $3, $4)
                     RETURNING id, business_id, submitted_by, status, submission_notes,
                               reviewer_id, decision_reason, requested_documents,
                               submitted_at, reviewed_at, created_at, updated_at",
                )
                .bind(business_id)
                .bind(submitted_by)
                .bind(VerificationStatus::Submitted)
                .bind(req.submission_notes.trim())
                .fetch_one(&mut *tx)
                .await?;
                (inserted, "submitted", None)
            }
        };

        for item in &req.evidence {
            sqlx::query(
                "INSERT INTO business_verification_evidence
                    (verification_id, business_id, document_id, evidence_type, label, reference_url, submitted_by)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(record.id)
            .bind(business_id)
            .bind(item.document_id)
            .bind(item.evidence_type)
            .bind(item.label.trim())
            .bind(item.reference_url.trim())
            .bind(submitted_by)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query("UPDATE businesses SET status = $1, updated_at = NOW() WHERE id = $2")
            .bind(record.status.to_business_profile_status())
            .bind(business_id)
            .execute(&mut *tx)
            .await?;

        sqlx::query(
            "INSERT INTO business_verification_history
                (verification_id, business_id, action, actor_id, actor_type, from_status, to_status, reason)
             VALUES ($1, $2, $3, $4, 'business_member', $5, $6, $7)",
        )
        .bind(record.id)
        .bind(business_id)
        .bind(history_action)
        .bind(submitted_by)
        .bind(&from_status)
        .bind(record.status.as_str())
        .bind(if req.submission_notes.trim().is_empty() {
            None
        } else {
            Some(req.submission_notes.trim())
        })
        .execute(&mut *tx)
        .await?;

        let event = DomainEvent::new(
            business_id,
            "business_verification",
            record.id,
            DomainEventType::BusinessProfileUpdated,
            submitted_by,
            json!({
                "verification_id": record.id,
                "action": history_action,
                "status": record.status.as_str(),
                "evidence_count": req.evidence.len(),
            }),
        );
        record_event_in_tx(&mut tx, &event).await?;

        tx.commit().await?;
        self.get_by_id(record.id).await
    }

    /// Applies an authorized reviewer's decision to a verification submission,
    /// recording reviewer identity, timestamp, reason, requested documents, and
    /// append-only history.
    pub async fn review(
        &self,
        verification_id: Uuid,
        reviewer_id: &str,
        req: &ReviewDecisionRequest,
    ) -> Result<BusinessVerificationDetails, VerificationError> {
        validate_review_decision(req)?;

        let mut tx = self.pool.begin().await?;

        let current = sqlx::query_as::<_, BusinessVerificationRecord>(
            "SELECT id, business_id, submitted_by, status, submission_notes,
                    reviewer_id, decision_reason, requested_documents,
                    submitted_at, reviewed_at, created_at, updated_at
             FROM business_verifications
             WHERE id = $1
             FOR UPDATE",
        )
        .bind(verification_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(VerificationError::NotFound)?;

        let target = req.action.target_status();
        let next = current.status.transition(target)?;
        let cleaned_reason = req
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let cleaned_docs: Vec<String> = req
            .requested_documents
            .iter()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .collect();
        let requested_docs_json = serde_json::to_value(&cleaned_docs).unwrap_or_else(|_| json!([]));

        let updated = sqlx::query_as::<_, BusinessVerificationRecord>(
            "UPDATE business_verifications
             SET status = $1,
                 reviewer_id = $2,
                 decision_reason = $3,
                 requested_documents = $4,
                 reviewed_at = NOW(),
                 updated_at = NOW()
             WHERE id = $5
             RETURNING id, business_id, submitted_by, status, submission_notes,
                       reviewer_id, decision_reason, requested_documents,
                       submitted_at, reviewed_at, created_at, updated_at",
        )
        .bind(next)
        .bind(reviewer_id)
        .bind(cleaned_reason)
        .bind(&requested_docs_json)
        .bind(verification_id)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query("UPDATE businesses SET status = $1, updated_at = NOW() WHERE id = $2")
            .bind(next.to_business_profile_status())
            .bind(updated.business_id)
            .execute(&mut *tx)
            .await?;

        sqlx::query(
            "INSERT INTO business_verification_history
                (verification_id, business_id, action, actor_id, actor_type, from_status, to_status, reason, requested_documents)
             VALUES ($1, $2, $3, $4, 'reviewer', $5, $6, $7, $8)",
        )
        .bind(verification_id)
        .bind(updated.business_id)
        .bind(req.action.history_action())
        .bind(reviewer_id)
        .bind(current.status.as_str())
        .bind(next.as_str())
        .bind(cleaned_reason)
        .bind(&requested_docs_json)
        .execute(&mut *tx)
        .await?;

        let event_type = if next == VerificationStatus::Approved {
            DomainEventType::BusinessVerified
        } else {
            DomainEventType::BusinessProfileUpdated
        };
        let event = DomainEvent::new(
            updated.business_id,
            "business_verification",
            verification_id,
            event_type,
            reviewer_id,
            json!({
                "verification_id": verification_id,
                "action": req.action.history_action(),
                "from": current.status.as_str(),
                "to": next.as_str(),
                "reason": cleaned_reason,
                "requested_documents": cleaned_docs,
            }),
        );
        record_event_in_tx(&mut tx, &event).await?;

        tx.commit().await?;
        self.get_by_id(verification_id).await
    }

    pub async fn get_by_id(
        &self,
        verification_id: Uuid,
    ) -> Result<BusinessVerificationDetails, VerificationError> {
        let verification = sqlx::query_as::<_, BusinessVerificationRecord>(
            "SELECT id, business_id, submitted_by, status, submission_notes,
                    reviewer_id, decision_reason, requested_documents,
                    submitted_at, reviewed_at, created_at, updated_at
             FROM business_verifications
             WHERE id = $1",
        )
        .bind(verification_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(VerificationError::NotFound)?;

        self.hydrate_details(verification).await
    }

    pub async fn get_latest_for_business(
        &self,
        business_id: Uuid,
    ) -> Result<Option<BusinessVerificationDetails>, VerificationError> {
        let verification = sqlx::query_as::<_, BusinessVerificationRecord>(
            "SELECT id, business_id, submitted_by, status, submission_notes,
                    reviewer_id, decision_reason, requested_documents,
                    submitted_at, reviewed_at, created_at, updated_at
             FROM business_verifications
             WHERE business_id = $1
             ORDER BY created_at DESC
             LIMIT 1",
        )
        .bind(business_id)
        .fetch_optional(&self.pool)
        .await?;

        match verification {
            Some(record) => Ok(Some(self.hydrate_details(record).await?)),
            None => Ok(None),
        }
    }

    pub async fn list_for_review(
        &self,
        status: Option<VerificationStatus>,
        page: u32,
        limit: u32,
    ) -> Result<(Vec<BusinessVerificationRecord>, PaginationMeta), VerificationError> {
        let safe_page = page.max(1);
        let safe_limit = limit.clamp(1, MAX_PAGE_SIZE);
        let offset = i64::from(safe_page - 1) * i64::from(safe_limit);

        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM business_verifications
             WHERE ($1::text IS NULL OR status = $1)",
        )
        .bind(status.map(VerificationStatus::as_str))
        .fetch_one(&self.pool)
        .await?;

        let rows = sqlx::query_as::<_, BusinessVerificationRecord>(
            "SELECT id, business_id, submitted_by, status, submission_notes,
                    reviewer_id, decision_reason, requested_documents,
                    submitted_at, reviewed_at, created_at, updated_at
             FROM business_verifications
             WHERE ($1::text IS NULL OR status = $1)
             ORDER BY updated_at DESC, created_at DESC
             LIMIT $2 OFFSET $3",
        )
        .bind(status.map(VerificationStatus::as_str))
        .bind(i64::from(safe_limit))
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;

        Ok((rows, PaginationMeta::new(safe_page, safe_limit, total)))
    }

    async fn hydrate_details(
        &self,
        verification: BusinessVerificationRecord,
    ) -> Result<BusinessVerificationDetails, VerificationError> {
        let evidence = sqlx::query_as::<_, VerificationEvidenceRecord>(
            "SELECT id, verification_id, business_id, document_id, evidence_type,
                    label, reference_url, submitted_by, created_at
             FROM business_verification_evidence
             WHERE verification_id = $1
             ORDER BY created_at ASC",
        )
        .bind(verification.id)
        .fetch_all(&self.pool)
        .await?;

        let history = sqlx::query_as::<_, VerificationHistoryEntry>(
            "SELECT id, verification_id, business_id, action, actor_id, actor_type,
                    from_status, to_status, reason, requested_documents, created_at
             FROM business_verification_history
             WHERE verification_id = $1
             ORDER BY id DESC",
        )
        .bind(verification.id)
        .fetch_all(&self.pool)
        .await?;

        let allowed_transitions = verification.status.allowed_transitions().to_vec();
        Ok(BusinessVerificationDetails {
            verification,
            allowed_transitions,
            evidence,
            history,
        })
    }
}

// ── HTTP Handlers ────────────────────────────────────────────────────────────

/// `POST /api/businesses/{id}/verification/submit`
pub async fn submit_business_verification(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(body): Json<SubmitVerificationRequest>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::UpdateBusinessProfile,
    )
    .await
    {
        Ok(caller) => caller,
        Err(err) => return err.into_response(),
    };

    let service = BusinessVerificationService::new(state.db_pool.clone());
    match service.submit(business_id, &caller.wallet, &body).await {
        Ok(details) => (
            StatusCode::CREATED,
            Json(json!({ "status": "ok", "data": details })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/businesses/{id}/verification`
pub async fn get_business_verification_status(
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

    let service = BusinessVerificationService::new(state.db_pool.clone());
    match service.get_latest_for_business(business_id).await {
        Ok(Some(details)) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": details })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "data": {
                    "business_id": business_id,
                    "status": "draft",
                    "evidence": [],
                    "history": [],
                }
            })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/admin/business-verifications`
pub async fn list_business_verifications_for_review(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Query(query): Query<ListVerificationsQuery>,
) -> Response {
    if let Err(err) = require_authorized_reviewer(&ctx) {
        return err.into_response();
    }

    let service = BusinessVerificationService::new(state.db_pool.clone());
    match service
        .list_for_review(
            query.status,
            query.page.unwrap_or(1),
            query.limit.unwrap_or(DEFAULT_PAGE_SIZE),
        )
        .await
    {
        Ok((items, pagination)) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "data": items,
                "pagination": pagination,
            })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `GET /api/admin/business-verifications/{id}`
pub async fn get_business_verification_by_id(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(verification_id): Path<Uuid>,
) -> Response {
    if let Err(err) = require_authorized_reviewer(&ctx) {
        return err.into_response();
    }

    let service = BusinessVerificationService::new(state.db_pool.clone());
    match service.get_by_id(verification_id).await {
        Ok(details) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": details })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/admin/business-verifications/{id}/review`
pub async fn review_business_verification(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(verification_id): Path<Uuid>,
    Json(body): Json<ReviewDecisionRequest>,
) -> Response {
    let reviewer_id = match require_authorized_reviewer(&ctx) {
        Ok(id) => id,
        Err(err) => return err.into_response(),
    };

    let service = BusinessVerificationService::new(state.db_pool.clone());
    match service.review(verification_id, &reviewer_id, &body).await {
        Ok(details) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "data": details })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}
