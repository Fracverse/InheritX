//! Business ownership verification (issue #1310).
//!
//! The owner submits evidence of authority over the business; a platform
//! administrator approves it, rejects it or asks for more documents.
//!
//! Owner routes require a wallet signature and re-read the caller's role from
//! the database. Review routes require an admin JWT, which a wallet signature
//! can never stand in for, so an owner cannot review their own business.
//!
//! [`require_verified_ownership`] is the single check that anything submitting
//! or activating a succession plan must pass.

use crate::api::{decode_guardian_public_key, AppState};
use crate::auth::UserContext;
use crate::business_access::{caller_wallet, AccessError, Permission, Role};
use crate::business_assets::{decode_asset_document, header_safe_filename, AssetDocumentUpload};
use axum::{
    extract::{Extension, Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use std::sync::Arc;
use uuid::Uuid;

const MAX_MESSAGE_CHARS: usize = 2000;
/// Evidence is stored in the database, so one business cannot upload forever.
const MAX_DOCUMENTS: i64 = 50;
/// Oldest submissions first, so a longer queue surfaces as it is worked through.
const QUEUE_LIMIT: i64 = 100;

// ── Requirements ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum DocumentType {
    RegistrationCertificate,
    OwnershipEvidence,
    AuthorizationDocument,
    AdditionalEvidence,
}

impl DocumentType {
    const ALL: [DocumentType; 4] = [
        DocumentType::RegistrationCertificate,
        DocumentType::OwnershipEvidence,
        DocumentType::AuthorizationDocument,
        DocumentType::AdditionalEvidence,
    ];

    fn as_str(self) -> &'static str {
        match self {
            DocumentType::RegistrationCertificate => "registration_certificate",
            DocumentType::OwnershipEvidence => "ownership_evidence",
            DocumentType::AuthorizationDocument => "authorization_document",
            DocumentType::AdditionalEvidence => "additional_evidence",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    fn required(self) -> bool {
        self != DocumentType::AdditionalEvidence
    }

    fn label(self) -> &'static str {
        match self {
            DocumentType::RegistrationCertificate => "Business registration certificate",
            DocumentType::OwnershipEvidence => "Shareholding or ownership evidence",
            DocumentType::AuthorizationDocument => "Authorization document",
            DocumentType::AdditionalEvidence => "Additional evidence",
        }
    }

    fn description(self) -> &'static str {
        match self {
            DocumentType::RegistrationCertificate => {
                "The certificate issued by the registry where the business is incorporated or registered."
            }
            DocumentType::OwnershipEvidence => {
                "A share register, share certificate, partnership agreement or similar record of who owns the business."
            }
            DocumentType::AuthorizationDocument => {
                "A board resolution, power of attorney or signed statement authorizing you to set up a succession plan."
            }
            DocumentType::AdditionalEvidence => {
                "Anything else that supports your authority, or that the reviewer asked for."
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum VerificationStatus {
    NotSubmitted,
    Submitted,
    MoreInformationRequired,
    Approved,
    Rejected,
}

impl VerificationStatus {
    /// Evidence is frozen while a reviewer is reading it and once approved.
    fn accepts_evidence(self) -> bool {
        !matches!(
            self,
            VerificationStatus::Submitted | VerificationStatus::Approved
        )
    }
}

/// Document types still to be supplied: required ones never uploaded, and ones
/// the reviewer asked for that have not been uploaded since the review.
fn missing_documents(
    documents: &[(DocumentType, DateTime<Utc>)],
    requested: &[DocumentType],
    reviewed_at: Option<DateTime<Utc>>,
) -> Vec<DocumentType> {
    DocumentType::ALL
        .into_iter()
        .filter(|kind| {
            let mut uploads = documents.iter().filter(|(uploaded, _)| uploaded == kind);
            if requested.contains(kind) {
                !uploads.any(|(_, at)| reviewed_at.map_or(true, |reviewed| *at > reviewed))
            } else {
                kind.required() && uploads.next().is_none()
            }
        })
        .collect()
}

// ── Wire types ────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct Requirement {
    document_type: DocumentType,
    label: &'static str,
    description: &'static str,
    required: bool,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct DocumentRow {
    id: Uuid,
    document_type: DocumentType,
    filename: String,
    content_type: String,
    size_bytes: i64,
    uploaded_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct EventRow {
    id: i64,
    actor: String,
    action: String,
    message: Option<String>,
    requested_documents: Vec<String>,
    created_at: DateTime<Utc>,
}

#[derive(Debug, sqlx::FromRow)]
struct VerificationRow {
    business_name: String,
    registration_number: String,
    country: String,
    status: VerificationStatus,
    submitted_at: Option<DateTime<Utc>>,
    reviewed_at: Option<DateTime<Utc>>,
    feedback: Option<String>,
    requested_documents: Vec<String>,
    /// The profile no longer matches the identity the evidence was sent for.
    details_changed: bool,
}

#[derive(Debug, Serialize)]
struct VerificationView {
    business_id: Uuid,
    business_name: String,
    registration_number: String,
    country: String,
    status: VerificationStatus,
    submitted_at: Option<DateTime<Utc>>,
    reviewed_at: Option<DateTime<Utc>>,
    feedback: Option<String>,
    requested_documents: Vec<DocumentType>,
    requirements: Vec<Requirement>,
    missing_documents: Vec<DocumentType>,
    documents: Vec<DocumentRow>,
    history: Vec<EventRow>,
    /// Whether the caller may upload evidence and submit it now.
    can_submit_evidence: bool,
}

#[derive(Debug, Deserialize)]
pub struct SubmitRequest {
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approve,
    Reject,
    RequestDocuments,
}

#[derive(Debug, Deserialize)]
pub struct ReviewRequest {
    pub decision: Decision,
    #[serde(default)]
    pub feedback: String,
    #[serde(default)]
    pub requested_documents: Vec<DocumentType>,
}

#[derive(Debug, Deserialize)]
pub struct QueueQuery {
    pub status: Option<VerificationStatus>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct QueueRow {
    business_id: Uuid,
    business_name: String,
    status: VerificationStatus,
    submitted_at: Option<DateTime<Utc>>,
    reviewed_at: Option<DateTime<Utc>>,
}

fn rejected(status: StatusCode, message: &'static str) -> AccessError {
    AccessError::Rejected(status, message)
}

fn ok(data: impl Serialize) -> Response {
    Json(json!({ "status": "ok", "data": data })).into_response()
}

// ── The check other modules use ───────────────────────────────────────────────

/// Whether the business has an approval that still matches its profile.
pub async fn is_ownership_verified<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    business_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM business_ownership_verifications v \
         JOIN businesses b ON b.id = v.business_id \
         WHERE v.business_id = $1 AND v.status = 'approved' \
           AND v.submitted_name = b.name \
           AND v.submitted_registration_number = b.registration_number \
           AND v.submitted_country = b.country)",
    )
    .bind(business_id)
    .fetch_one(executor)
    .await
}

/// Refuses with 403 unless [`is_ownership_verified`]. Call this wherever a
/// succession plan is submitted or activated; saving drafts does not need it.
pub async fn require_verified_ownership<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    business_id: Uuid,
) -> Result<(), AccessError> {
    if is_ownership_verified(executor, business_id).await? {
        Ok(())
    } else {
        Err(rejected(
            StatusCode::FORBIDDEN,
            "Business ownership must be verified before a succession plan can be submitted or activated",
        ))
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// The caller's role, or the same 404 an unknown business gets.
async fn caller_role(
    conn: &mut PgConnection,
    business_id: Uuid,
    wallet: &str,
) -> Result<Role, AccessError> {
    sqlx::query_scalar::<_, Role>(
        "SELECT role FROM business_collaborators \
         WHERE business_id = $1 AND wallet_address = $2 AND status = 'active'",
    )
    .bind(business_id)
    .bind(wallet)
    .fetch_optional(conn)
    .await?
    .ok_or(rejected(StatusCode::NOT_FOUND, "Business not found"))
}

/// Serialises evidence, submission and review changes for one business.
async fn lock_business(conn: &mut PgConnection, business_id: Uuid) -> Result<(), AccessError> {
    sqlx::query("SELECT id FROM businesses WHERE id = $1 FOR UPDATE")
        .bind(business_id)
        .fetch_optional(conn)
        .await?
        .map(|_| ())
        .ok_or(rejected(StatusCode::NOT_FOUND, "Business not found"))
}

async fn lock_for_owner(
    conn: &mut PgConnection,
    business_id: Uuid,
    wallet: &str,
) -> Result<VerificationRow, AccessError> {
    lock_business(conn, business_id).await?;
    if caller_role(conn, business_id, wallet).await? != Role::Owner {
        return Err(rejected(
            StatusCode::FORBIDDEN,
            "Only the business owner can submit verification evidence",
        ));
    }
    let row = load_row(conn, business_id).await?;
    if !row.status.accepts_evidence() {
        return Err(rejected(
            StatusCode::CONFLICT,
            "Evidence cannot be changed while it is under review or after approval",
        ));
    }
    Ok(row)
}

/// An approval of details that have since changed is reported as needing
/// action, matching what [`is_ownership_verified`] enforces.
async fn load_row(
    conn: &mut PgConnection,
    business_id: Uuid,
) -> Result<VerificationRow, AccessError> {
    let mut row = sqlx::query_as::<_, VerificationRow>(
        "SELECT b.name AS business_name, b.registration_number, b.country, \
                COALESCE(v.status, 'not_submitted') AS status, v.submitted_at, v.reviewed_at, \
                v.feedback, COALESCE(v.requested_documents, '{}') AS requested_documents, \
                (v.submitted_at IS NOT NULL AND \
                 (v.submitted_name, v.submitted_registration_number, v.submitted_country) \
                 IS DISTINCT FROM (b.name, b.registration_number, b.country)) AS details_changed \
         FROM businesses b \
         LEFT JOIN business_ownership_verifications v ON v.business_id = b.id \
         WHERE b.id = $1",
    )
    .bind(business_id)
    .fetch_optional(conn)
    .await?
    .ok_or(rejected(StatusCode::NOT_FOUND, "Business not found"))?;
    if row.status == VerificationStatus::Approved && row.details_changed {
        row.status = VerificationStatus::MoreInformationRequired;
        row.feedback = Some(
            "The business name, registration number or country changed after approval. \
             Submit the evidence again so it can be reviewed for the new details."
                .to_string(),
        );
    }
    Ok(row)
}

fn requested_types(row: &VerificationRow) -> Vec<DocumentType> {
    row.requested_documents
        .iter()
        .filter_map(|value| DocumentType::parse(value))
        .collect()
}

async fn upload_times(
    conn: &mut PgConnection,
    business_id: Uuid,
) -> Result<Vec<(DocumentType, DateTime<Utc>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT document_type, uploaded_at FROM business_ownership_documents WHERE business_id = $1",
    )
    .bind(business_id)
    .fetch_all(conn)
    .await
}

/// `role` is `None` for a reviewer.
async fn load_view(
    pool: &PgPool,
    business_id: Uuid,
    role: Option<Role>,
) -> Result<VerificationView, AccessError> {
    let mut conn = pool.acquire().await?;
    let row = load_row(&mut conn, business_id).await?;
    let documents = sqlx::query_as::<_, DocumentRow>(
        "SELECT id, document_type, filename, content_type, \
                octet_length(content)::bigint AS size_bytes, uploaded_at \
         FROM business_ownership_documents WHERE business_id = $1 ORDER BY uploaded_at DESC, id",
    )
    .bind(business_id)
    .fetch_all(&mut *conn)
    .await?;
    let history = sqlx::query_as::<_, EventRow>(
        "SELECT id, actor, action, message, requested_documents, created_at \
         FROM business_ownership_events WHERE business_id = $1 ORDER BY id DESC LIMIT 100",
    )
    .bind(business_id)
    .fetch_all(&mut *conn)
    .await?;

    let requested_documents = requested_types(&row);
    let uploads: Vec<_> = documents
        .iter()
        .map(|document| (document.document_type, document.uploaded_at))
        .collect();
    Ok(VerificationView {
        business_id,
        missing_documents: missing_documents(&uploads, &requested_documents, row.reviewed_at),
        can_submit_evidence: role == Some(Role::Owner) && row.status.accepts_evidence(),
        business_name: row.business_name,
        registration_number: row.registration_number,
        country: row.country,
        status: row.status,
        submitted_at: row.submitted_at,
        reviewed_at: row.reviewed_at,
        feedback: row.feedback,
        requested_documents,
        requirements: DocumentType::ALL
            .into_iter()
            .map(|kind| Requirement {
                document_type: kind,
                label: kind.label(),
                description: kind.description(),
                required: kind.required(),
            })
            .collect(),
        documents,
        history,
    })
}

async fn record_event(
    conn: &mut PgConnection,
    business_id: Uuid,
    actor: (&str, &str),
    action: &str,
    message: Option<&str>,
    requested_documents: &[String],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO business_ownership_events \
             (business_id, actor, actor_id, action, message, requested_documents) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(business_id)
    .bind(actor.0)
    .bind(actor.1)
    .bind(action)
    .bind(message)
    .bind(requested_documents)
    .execute(conn)
    .await?;
    Ok(())
}

fn clean_message(raw: &str) -> Result<Option<&str>, AccessError> {
    let message = raw.trim();
    if message.chars().count() > MAX_MESSAGE_CHARS {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Messages must be 2000 characters or fewer",
        ));
    }
    Ok((!message.is_empty()).then_some(message))
}

async fn document_response(
    pool: &PgPool,
    business_id: Uuid,
    document_id: Uuid,
) -> Result<Response, AccessError> {
    // Scoped by business: an id from another business must not resolve.
    let (filename, content_type, content) = sqlx::query_as::<_, (String, String, Vec<u8>)>(
        "SELECT filename, content_type, content FROM business_ownership_documents \
         WHERE id = $1 AND business_id = $2",
    )
    .bind(document_id)
    .bind(business_id)
    .fetch_optional(pool)
    .await?
    .ok_or(rejected(StatusCode::NOT_FOUND, "Document not found"))?;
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

// ── Owner handlers ────────────────────────────────────────────────────────────

/// GET /api/businesses/{id}/verification
pub async fn get_verification(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> Result<Response, AccessError> {
    let role = viewer_role(&state, &ctx, business_id).await?;
    Ok(ok(load_view(&state.db_pool, business_id, Some(role)).await?))
}

async fn viewer_role(
    state: &AppState,
    ctx: &UserContext,
    business_id: Uuid,
) -> Result<Role, AccessError> {
    let wallet = caller_wallet(ctx)?;
    let mut conn = state.db_pool.acquire().await?;
    let role = caller_role(&mut conn, business_id, &wallet).await?;
    if !role.can(Permission::ViewSuccession) {
        return Err(rejected(
            StatusCode::FORBIDDEN,
            "Your role does not allow this action",
        ));
    }
    Ok(role)
}

/// POST /api/businesses/{id}/verification/documents
pub async fn upload_document(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(mut input): Json<AssetDocumentUpload>,
) -> Result<Response, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let kind = DocumentType::parse(&input.document_type).ok_or(rejected(
        StatusCode::BAD_REQUEST,
        "Unsupported verification document type",
    ))?;
    // Same size, encoding and file-signature rules as asset evidence.
    input.document_type = "supporting_evidence".to_string();
    let content = decode_asset_document(&input)?;

    let mut tx = state.db_pool.begin().await?;
    lock_for_owner(&mut tx, business_id, &wallet).await?;
    let stored: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM business_ownership_documents WHERE business_id = $1",
    )
    .bind(business_id)
    .fetch_one(&mut *tx)
    .await?;
    if stored >= MAX_DOCUMENTS {
        return Err(rejected(
            StatusCode::CONFLICT,
            "This business has reached the limit of 50 verification documents",
        ));
    }
    // clock_timestamp(): the lock may have been waited for, and an upload must
    // sort after the review it answers.
    sqlx::query(
        "INSERT INTO business_ownership_documents \
             (business_id, document_type, filename, content_type, content, uploaded_by, uploaded_at) \
         VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp())",
    )
    .bind(business_id)
    .bind(kind)
    .bind(input.filename.trim())
    .bind(&input.content_type)
    .bind(content)
    .bind(&wallet)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let view = load_view(&state.db_pool, business_id, Some(Role::Owner)).await?;
    Ok((StatusCode::CREATED, ok(view)).into_response())
}

/// POST /api/businesses/{id}/verification/submit — first submission, or the
/// owner's answer to a rejection or a request for more documents.
pub async fn submit_verification(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(input): Json<SubmitRequest>,
) -> Result<Response, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let message = clean_message(&input.message)?;

    let mut tx = state.db_pool.begin().await?;
    let row = lock_for_owner(&mut tx, business_id, &wallet).await?;
    let uploads = upload_times(&mut tx, business_id).await?;
    if !missing_documents(&uploads, &requested_types(&row), row.reviewed_at).is_empty() {
        return Err(rejected(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Upload every missing document before submitting",
        ));
    }
    if let Some(reviewed_at) = row.reviewed_at {
        let answered = message.is_some()
            || row.details_changed
            || uploads.iter().any(|(_, at)| *at > reviewed_at);
        if !answered {
            return Err(rejected(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Add a document or a message answering the reviewer before submitting again",
            ));
        }
    }

    sqlx::query(
        "INSERT INTO business_ownership_verifications \
             (business_id, status, submitted_name, submitted_registration_number, \
              submitted_country, submitted_at) \
         VALUES ($1, 'submitted', $2, $3, $4, clock_timestamp()) \
         ON CONFLICT (business_id) DO UPDATE SET \
             status = 'submitted', submitted_name = EXCLUDED.submitted_name, \
             submitted_registration_number = EXCLUDED.submitted_registration_number, \
             submitted_country = EXCLUDED.submitted_country, \
             submitted_at = EXCLUDED.submitted_at, feedback = NULL, requested_documents = '{}'",
    )
    .bind(business_id)
    .bind(&row.business_name)
    .bind(&row.registration_number)
    .bind(&row.country)
    .execute(&mut *tx)
    .await?;
    set_profile_status(&mut tx, business_id, "pending").await?;
    record_event(
        &mut tx,
        business_id,
        ("owner", &wallet),
        "submitted",
        message,
        &[],
    )
    .await?;
    tx.commit().await?;

    Ok(ok(load_view(
        &state.db_pool,
        business_id,
        Some(Role::Owner),
    )
    .await?))
}

/// GET /api/businesses/{id}/verification/documents/{document_id}/download
pub async fn download_document(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, document_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AccessError> {
    viewer_role(&state, &ctx, business_id).await?;
    document_response(&state.db_pool, business_id, document_id).await
}

/// Keeps the badge on the business profile in step. Display only: the gate
/// reads the verification itself, because profile edits also write this column.
async fn set_profile_status(
    conn: &mut PgConnection,
    business_id: Uuid,
    status: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE businesses SET status = $2 WHERE id = $1")
        .bind(business_id)
        .bind(status)
        .execute(conn)
        .await?;
    Ok(())
}

// ── Reviewer handlers (admin JWT) ─────────────────────────────────────────────

/// Defence in depth behind the admin-only route layer.
fn require_reviewer(ctx: &UserContext) -> Result<(), AccessError> {
    if ctx.role == "admin" {
        Ok(())
    } else {
        Err(rejected(
            StatusCode::FORBIDDEN,
            "Only platform administrators can review business verification",
        ))
    }
}

/// GET /api/admin/business-verifications?status=submitted
pub async fn list_for_review(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Query(query): Query<QueueQuery>,
) -> Result<Response, AccessError> {
    require_reviewer(&ctx)?;
    let rows = sqlx::query_as::<_, QueueRow>(
        "SELECT v.business_id, b.name AS business_name, v.status, v.submitted_at, v.reviewed_at \
         FROM business_ownership_verifications v JOIN businesses b ON b.id = v.business_id \
         WHERE v.status = $1 ORDER BY v.submitted_at, v.business_id LIMIT $2",
    )
    .bind(query.status.unwrap_or(VerificationStatus::Submitted))
    .bind(QUEUE_LIMIT)
    .fetch_all(&state.db_pool)
    .await?;
    Ok(ok(rows))
}

/// GET /api/admin/business-verifications/{business_id}
pub async fn get_for_review(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> Result<Response, AccessError> {
    require_reviewer(&ctx)?;
    Ok(ok(load_view(&state.db_pool, business_id, None).await?))
}

/// GET /api/admin/business-verifications/{business_id}/documents/{document_id}/download
pub async fn download_for_review(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, document_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AccessError> {
    require_reviewer(&ctx)?;
    document_response(&state.db_pool, business_id, document_id).await
}

/// POST /api/admin/business-verifications/{business_id}/review
pub async fn review_verification(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
    Json(input): Json<ReviewRequest>,
) -> Result<Response, AccessError> {
    require_reviewer(&ctx)?;
    let feedback = clean_message(&input.feedback)?;
    if input.decision != Decision::Approve && feedback.is_none() {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Feedback is required when rejecting or requesting documents",
        ));
    }
    if input.decision != Decision::RequestDocuments && !input.requested_documents.is_empty() {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Documents can only be requested with the request_documents decision",
        ));
    }

    let mut tx = state.db_pool.begin().await?;
    lock_business(&mut tx, business_id).await?;
    refuse_own_business(&mut tx, business_id, &ctx.user_id).await?;
    let row = load_row(&mut tx, business_id).await?;
    if row.status != VerificationStatus::Submitted {
        return Err(rejected(
            StatusCode::CONFLICT,
            "This verification is not waiting for review",
        ));
    }
    if input.decision == Decision::Approve {
        if row.details_changed {
            return Err(rejected(
                StatusCode::CONFLICT,
                "The business details changed after this evidence was submitted",
            ));
        }
        let uploads = upload_times(&mut tx, business_id).await?;
        if !missing_documents(&uploads, &[], None).is_empty() {
            return Err(rejected(
                StatusCode::CONFLICT,
                "Required documents are missing",
            ));
        }
    }

    let (status, action, profile_status) = match input.decision {
        Decision::Approve => (VerificationStatus::Approved, "approved", "verified"),
        Decision::Reject => (VerificationStatus::Rejected, "rejected", "rejected"),
        Decision::RequestDocuments => (
            VerificationStatus::MoreInformationRequired,
            "documents_requested",
            "pending",
        ),
    };
    let requested: Vec<String> = DocumentType::ALL
        .into_iter()
        .filter(|kind| input.requested_documents.contains(kind))
        .map(|kind| kind.as_str().to_string())
        .collect();
    sqlx::query(
        "UPDATE business_ownership_verifications \
         SET status = $2, feedback = $3, requested_documents = $4, reviewed_by = $5, \
             reviewed_at = clock_timestamp() \
         WHERE business_id = $1",
    )
    .bind(business_id)
    .bind(status)
    .bind(feedback)
    .bind(&requested)
    .bind(&ctx.user_id)
    .execute(&mut *tx)
    .await?;
    set_profile_status(&mut tx, business_id, profile_status).await?;
    record_event(
        &mut tx,
        business_id,
        ("reviewer", &ctx.user_id),
        action,
        feedback,
        &requested,
    )
    .await?;
    sqlx::query(
        "INSERT INTO audit_logs (admin_id, action, entity_id, entity_type, metadata) \
         VALUES ($1, $2, $3, 'business_verification', $4)",
    )
    .bind(&ctx.user_id)
    .bind(format!("business_verification_{action}"))
    .bind(business_id.to_string())
    .bind(json!({ "feedback": feedback, "requested_documents": requested }))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(ok(load_view(&state.db_pool, business_id, None).await?))
}

/// Password admins have no wallet, but a token may name one. Nobody who
/// belongs to the business, or supplied its evidence, may decide on it.
async fn refuse_own_business(
    conn: &mut PgConnection,
    business_id: Uuid,
    reviewer: &str,
) -> Result<(), AccessError> {
    let Ok((_, wallet)) = decode_guardian_public_key(reviewer) else {
        return Ok(());
    };
    let involved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM business_collaborators \
                       WHERE business_id = $1 AND wallet_address = $2) \
             OR EXISTS(SELECT 1 FROM business_ownership_documents \
                       WHERE business_id = $1 AND uploaded_by = $2)",
    )
    .bind(business_id)
    .bind(wallet)
    .fetch_one(conn)
    .await?;
    if involved {
        return Err(rejected(
            StatusCode::FORBIDDEN,
            "You cannot review a business you belong to",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use DocumentType::*;

    fn at(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, hour, 0, 0).unwrap()
    }

    #[test]
    fn missing_lists_required_types_without_an_upload() {
        assert_eq!(
            missing_documents(&[], &[], None),
            [
                RegistrationCertificate,
                OwnershipEvidence,
                AuthorizationDocument
            ]
        );
        assert_eq!(
            missing_documents(
                &[
                    (RegistrationCertificate, at(1)),
                    (AuthorizationDocument, at(1))
                ],
                &[],
                None
            ),
            [OwnershipEvidence]
        );
    }

    #[test]
    fn requested_types_need_an_upload_newer_than_the_review() {
        let mut uploads = vec![
            (RegistrationCertificate, at(1)),
            (OwnershipEvidence, at(1)),
            (AuthorizationDocument, at(1)),
        ];
        let requested = [OwnershipEvidence, AdditionalEvidence];
        assert_eq!(
            missing_documents(&uploads, &requested, Some(at(2))),
            requested
        );
        uploads.push((OwnershipEvidence, at(3)));
        assert_eq!(
            missing_documents(&uploads, &requested, Some(at(2))),
            [AdditionalEvidence]
        );
        uploads.push((AdditionalEvidence, at(3)));
        assert!(missing_documents(&uploads, &requested, Some(at(2))).is_empty());
    }

    #[test]
    fn evidence_is_frozen_during_review_and_after_approval() {
        use VerificationStatus::*;
        for (status, open) in [
            (NotSubmitted, true),
            (MoreInformationRequired, true),
            (Rejected, true),
            (Submitted, false),
            (Approved, false),
        ] {
            assert_eq!(status.accepts_evidence(), open, "{status:?}");
        }
    }
}
