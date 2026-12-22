//! Document centre for succession plans.
//!
//! The plan owner (or an admin) uploads documents, adds versions and decides
//! which wallets may read each document. Everyone else sees and downloads only
//! what has been explicitly shared with them. Every handler authorizes against
//! the database, so hiding something in the client is never the only guard.
//!
//! Uploads are base64 inside JSON because the signature middleware can only
//! authenticate UTF-8 bodies.

use crate::api::AppState;
use crate::auth::UserContext;
use crate::kyc_documents::{
    content_type_from_filename, extension_for_content_type, persist_bytes, sanitize_filename,
};
use crate::will_documents::caller_can_access;
use axum::{
    extract::{Extension, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use uuid::Uuid;

pub const MAX_DOCUMENT_BYTES: usize = 10 * 1024 * 1024;
/// Request limit: the file as base64 (4/3) plus room for the JSON fields.
pub const MAX_UPLOAD_BODY_BYTES: usize = MAX_DOCUMENT_BYTES / 3 * 4 + 64 * 1024;

const CATEGORIES: [&str; 4] = [
    "registration",
    "ownership_evidence",
    "asset_supporting",
    "succession_agreement",
];
const MAX_TITLE_CHARS: usize = 200;
const MAX_FILENAME_CHARS: usize = 255;
const MAX_GRANTS: usize = 100;

#[derive(Debug, Deserialize)]
pub struct FileUpload {
    filename: String,
    content_base64: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateDocumentRequest {
    category: String,
    title: String,
    /// Stellar addresses allowed to read the document. Empty means owner only.
    #[serde(default)]
    shared_with: Vec<String>,
    #[serde(flatten)]
    file: FileUpload,
}

#[derive(Debug, Deserialize)]
pub struct UpdateAccessRequest {
    shared_with: Vec<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct DocumentRow {
    id: Uuid,
    category: String,
    title: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct VersionRow {
    #[serde(skip_serializing)]
    document_id: Uuid,
    version: i32,
    filename: String,
    content_type: String,
    size_bytes: i64,
    sha256: String,
    status: String,
    failure_reason: Option<String>,
    uploaded_by: String,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct DocumentView {
    id: Uuid,
    category: String,
    title: String,
    created_at: DateTime<Utc>,
    access: &'static str,
    /// Only populated for managers; viewers must not learn who else has access.
    shared_with: Vec<String>,
    /// Newest first.
    versions: Vec<VersionRow>,
}

#[derive(Debug, Clone, PartialEq)]
enum Caller {
    /// Plan owner or admin: reads everything, uploads, and sets access.
    Manager,
    /// Anyone else, identified by canonical Stellar address.
    Viewer(String),
}

#[derive(Debug)]
struct ValidFile {
    filename: String,
    content_type: &'static str,
    bytes: Vec<u8>,
    sha256: String,
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn internal_error(action: &str, err: impl std::fmt::Display) -> Response {
    tracing::error!(error = %err, "Failed to {action}");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        &format!("Failed to {action}"),
    )
}

fn storage_dir() -> String {
    std::env::var("PLAN_DOCUMENT_STORAGE_DIR").unwrap_or_else(|_| "./plan_documents".to_string())
}

/// Canonical `G...` address for a strkey or a hex-encoded ed25519 public key.
fn canonical_address(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if let Ok(key) = raw.parse::<stellar_strkey::ed25519::PublicKey>() {
        return Some(key.to_string().as_str().to_owned());
    }
    let bytes: [u8; 32] = hex::decode(raw.trim_start_matches("0x"))
        .ok()?
        .try_into()
        .ok()?;
    Some(
        stellar_strkey::ed25519::PublicKey(bytes)
            .to_string()
            .as_str()
            .to_owned(),
    )
}

/// Identifies the file type from its leading bytes; the client's claim about
/// the type is never trusted.
fn sniff_content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else {
        None
    }
}

fn validate_file(upload: &FileUpload) -> Result<ValidFile, (StatusCode, &'static str)> {
    let name = upload.filename.trim();
    if name.is_empty() || name.chars().count() > MAX_FILENAME_CHARS {
        return Err((
            StatusCode::BAD_REQUEST,
            "filename must be between 1 and 255 characters",
        ));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&upload.content_base64)
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "content_base64 must be valid base64",
            )
        })?;
    if bytes.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Uploaded file is empty"));
    }
    if bytes.len() > MAX_DOCUMENT_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "File exceeds the 10 MiB upload limit",
        ));
    }
    let filename = sanitize_filename(name);
    let content_type = sniff_content_type(&bytes)
        .filter(|sniffed| content_type_from_filename(&filename) == Some(*sniffed))
        .ok_or((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "File must be a PDF, PNG or JPEG whose contents match its extension",
        ))?;
    let sha256 = hex::encode(Sha256::digest(&bytes));

    Ok(ValidFile {
        filename,
        content_type,
        bytes,
        sha256,
    })
}

fn validate_grants(addresses: &[String]) -> Result<Vec<String>, (StatusCode, &'static str)> {
    if addresses.len() > MAX_GRANTS {
        return Err((
            StatusCode::BAD_REQUEST,
            "A document can be shared with at most 100 wallets",
        ));
    }
    addresses
        .iter()
        .map(|address| canonical_address(address))
        .collect::<Option<BTreeSet<_>>>()
        .map(|unique| unique.into_iter().collect())
        .ok_or((
            StatusCode::BAD_REQUEST,
            "shared_with must contain valid Stellar addresses",
        ))
}

async fn resolve_caller(
    state: &AppState,
    ctx: &UserContext,
    plan_id: Uuid,
) -> Result<Caller, Response> {
    let owner = sqlx::query_scalar::<_, String>("SELECT owner_address FROM plans WHERE id = $1")
        .bind(plan_id)
        .fetch_optional(&state.db_pool)
        .await
        .map_err(|e| internal_error("load plan", e))?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "Plan not found"))?;

    if caller_can_access(ctx, &owner) {
        return Ok(Caller::Manager);
    }
    canonical_address(&ctx.user_id)
        .map(Caller::Viewer)
        .ok_or_else(|| {
            error(
                StatusCode::FORBIDDEN,
                "You do not have access to this plan's documents",
            )
        })
}

async fn require_manager(
    state: &AppState,
    ctx: &UserContext,
    plan_id: Uuid,
) -> Result<(), Response> {
    match resolve_caller(state, ctx, plan_id).await? {
        Caller::Manager => Ok(()),
        Caller::Viewer(_) => Err(error(
            StatusCode::FORBIDDEN,
            "Only the plan owner can manage documents",
        )),
    }
}

/// Loads the documents `caller` may see, optionally narrowed to one. Viewers
/// get only documents granted to them, and only versions they can download.
async fn load_documents(
    state: &AppState,
    plan_id: Uuid,
    only: Option<Uuid>,
    caller: &Caller,
) -> Result<Vec<DocumentView>, sqlx::Error> {
    let viewer = match caller {
        Caller::Manager => None,
        Caller::Viewer(address) => Some(address.as_str()),
    };
    let documents = sqlx::query_as::<_, DocumentRow>(
        r#"
        SELECT d.id, d.category, d.title, d.created_at
        FROM plan_documents d
        WHERE d.plan_id = $1
          AND ($2::uuid IS NULL OR d.id = $2)
          AND ($3::text IS NULL OR EXISTS (
              SELECT 1 FROM plan_document_grants g
              WHERE g.document_id = d.id AND g.wallet_address = $3
          ))
        ORDER BY d.created_at DESC, d.id
        "#,
    )
    .bind(plan_id)
    .bind(only)
    .bind(viewer)
    .fetch_all(&state.db_pool)
    .await?;
    let ids: Vec<Uuid> = documents.iter().map(|document| document.id).collect();

    let mut versions: HashMap<Uuid, Vec<VersionRow>> = HashMap::new();
    for row in sqlx::query_as::<_, VersionRow>(
        r#"
        SELECT document_id, version, filename, content_type, size_bytes, sha256, status,
               failure_reason, uploaded_by, created_at
        FROM plan_document_versions
        WHERE document_id = ANY($1) AND ($2 OR status = 'available')
        ORDER BY version DESC
        "#,
    )
    .bind(&ids)
    .bind(viewer.is_none())
    .fetch_all(&state.db_pool)
    .await?
    {
        versions.entry(row.document_id).or_default().push(row);
    }

    let mut grants: HashMap<Uuid, Vec<String>> = HashMap::new();
    if viewer.is_none() {
        for (document_id, address) in sqlx::query_as::<_, (Uuid, String)>(
            "SELECT document_id, wallet_address FROM plan_document_grants \
             WHERE document_id = ANY($1) ORDER BY wallet_address",
        )
        .bind(&ids)
        .fetch_all(&state.db_pool)
        .await?
        {
            grants.entry(document_id).or_default().push(address);
        }
    }

    Ok(documents
        .into_iter()
        .filter_map(|document| {
            let versions = versions.remove(&document.id)?;
            let shared_with = grants.remove(&document.id).unwrap_or_default();
            Some(DocumentView {
                id: document.id,
                category: document.category,
                title: document.title,
                created_at: document.created_at,
                access: if viewer.is_some() || !shared_with.is_empty() {
                    "shared"
                } else {
                    "owner_only"
                },
                shared_with,
                versions,
            })
        })
        .collect())
}

async fn document_response(
    state: &AppState,
    plan_id: Uuid,
    document_id: Uuid,
    status: StatusCode,
) -> Response {
    match load_documents(state, plan_id, Some(document_id), &Caller::Manager).await {
        Ok(mut documents) => match documents.pop() {
            Some(document) => {
                (status, Json(json!({ "status": "ok", "data": document }))).into_response()
            }
            None => error(StatusCode::NOT_FOUND, "Document not found"),
        },
        Err(e) => internal_error("load document", e),
    }
}

async fn insert_grants(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    document_id: Uuid,
    addresses: &[String],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO plan_document_grants (document_id, wallet_address) \
         SELECT $1, UNNEST($2::text[])",
    )
    .bind(document_id)
    .bind(addresses)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Records the next version as `processing`. The caller must hold a lock on
/// the document row (or have just created it) so numbers cannot collide.
async fn insert_version(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    document_id: Uuid,
    file: &ValidFile,
    uploaded_by: &str,
) -> Result<Uuid, sqlx::Error> {
    let version_id = Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO plan_document_versions (
            id, document_id, version, filename, content_type, size_bytes, sha256, uploaded_by
        )
        SELECT $1, $2, COALESCE(MAX(version), 0) + 1, $3, $4, $5, $6, $7
        FROM plan_document_versions WHERE document_id = $2
        "#,
    )
    .bind(version_id)
    .bind(document_id)
    .bind(&file.filename)
    .bind(file.content_type)
    .bind(file.bytes.len() as i64)
    .bind(&file.sha256)
    .bind(uploaded_by)
    .execute(&mut **tx)
    .await?;
    Ok(version_id)
}

/// Writes the bytes and moves the version to `available` or `failed`.
async fn process_version(
    state: &AppState,
    version_id: Uuid,
    file: &ValidFile,
) -> Result<(), Response> {
    let extension = extension_for_content_type(file.content_type).unwrap_or("bin");
    let failure = match persist_bytes(&storage_dir(), version_id, extension, &file.bytes).await {
        Ok(path) => {
            let updated = sqlx::query(
                "UPDATE plan_document_versions SET status = 'available', storage_path = $2 \
                 WHERE id = $1",
            )
            .bind(version_id)
            .bind(path.to_string_lossy().as_ref())
            .execute(&state.db_pool)
            .await;
            match updated {
                Ok(_) => return Ok(()),
                Err(e) => {
                    if let Err(e) = tokio::fs::remove_file(&path).await {
                        tracing::warn!(error = %e, path = %path.display(), "Orphaned plan document");
                    }
                    e.to_string()
                }
            }
        }
        Err(e) => e.to_string(),
    };

    if let Err(e) = sqlx::query(
        "UPDATE plan_document_versions \
         SET status = 'failed', failure_reason = 'The file could not be stored' WHERE id = $1",
    )
    .bind(version_id)
    .execute(&state.db_pool)
    .await
    {
        tracing::error!(error = %e, %version_id, "Failed to record plan document failure");
    }
    Err(internal_error("store the uploaded document", failure))
}

/// GET /api/plans/{id}/documents
pub async fn list_documents(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(plan_id): Path<Uuid>,
) -> Response {
    let caller = match resolve_caller(&state, &ctx, plan_id).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let documents = match load_documents(&state, plan_id, None, &caller).await {
        Ok(documents) => documents,
        Err(e) => return internal_error("load documents", e),
    };
    let can_manage = caller == Caller::Manager;
    if !can_manage && documents.is_empty() {
        return error(
            StatusCode::FORBIDDEN,
            "No documents on this plan are shared with you",
        );
    }

    (
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(json!({
            "status": "ok",
            "data": { "can_manage": can_manage, "documents": documents }
        })),
    )
        .into_response()
}

/// POST /api/plans/{id}/documents
pub async fn create_document(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(plan_id): Path<Uuid>,
    Json(payload): Json<CreateDocumentRequest>,
) -> Response {
    if let Err(response) = require_manager(&state, &ctx, plan_id).await {
        return response;
    }
    if !CATEGORIES.contains(&payload.category.as_str()) {
        return error(StatusCode::BAD_REQUEST, "Unknown document category");
    }
    let title = payload.title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
        return error(
            StatusCode::BAD_REQUEST,
            "title must be between 1 and 200 characters",
        );
    }
    let shared_with = match validate_grants(&payload.shared_with) {
        Ok(addresses) => addresses,
        Err((status, message)) => return error(status, message),
    };
    let file = match validate_file(&payload.file) {
        Ok(file) => file,
        Err((status, message)) => return error(status, message),
    };

    let document_id = Uuid::new_v4();
    let recorded = async {
        let mut tx = state.db_pool.begin().await?;
        sqlx::query(
            "INSERT INTO plan_documents (id, plan_id, category, title) VALUES ($1, $2, $3, $4)",
        )
        .bind(document_id)
        .bind(plan_id)
        .bind(&payload.category)
        .bind(title)
        .execute(&mut *tx)
        .await?;
        insert_grants(&mut tx, document_id, &shared_with).await?;
        let version_id = insert_version(&mut tx, document_id, &file, &ctx.user_id).await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(version_id)
    }
    .await;

    let version_id = match recorded {
        Ok(id) => id,
        Err(e) => return internal_error("save document", e),
    };
    if let Err(response) = process_version(&state, version_id, &file).await {
        return response;
    }
    document_response(&state, plan_id, document_id, StatusCode::CREATED).await
}

/// POST /api/plans/{id}/documents/{document_id}/versions
pub async fn create_version(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((plan_id, document_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<FileUpload>,
) -> Response {
    if let Err(response) = require_manager(&state, &ctx, plan_id).await {
        return response;
    }
    let file = match validate_file(&payload) {
        Ok(file) => file,
        Err((status, message)) => return error(status, message),
    };

    let recorded = async {
        let mut tx = state.db_pool.begin().await?;
        if !lock_document(&mut tx, plan_id, document_id).await? {
            return Ok(None);
        }
        let version_id = insert_version(&mut tx, document_id, &file, &ctx.user_id).await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(Some(version_id))
    }
    .await;

    let version_id = match recorded {
        Ok(Some(id)) => id,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Document not found"),
        Err(e) => return internal_error("save document version", e),
    };
    if let Err(response) = process_version(&state, version_id, &file).await {
        return response;
    }
    document_response(&state, plan_id, document_id, StatusCode::CREATED).await
}

async fn lock_document(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    plan_id: Uuid,
    document_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM plan_documents WHERE id = $1 AND plan_id = $2 FOR UPDATE",
    )
    .bind(document_id)
    .bind(plan_id)
    .fetch_optional(&mut **tx)
    .await
    .map(|row| row.is_some())
}

/// PUT /api/plans/{id}/documents/{document_id}/access
///
/// Replaces the set of wallets the document is shared with.
pub async fn update_access(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((plan_id, document_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<UpdateAccessRequest>,
) -> Response {
    if let Err(response) = require_manager(&state, &ctx, plan_id).await {
        return response;
    }
    let shared_with = match validate_grants(&payload.shared_with) {
        Ok(addresses) => addresses,
        Err((status, message)) => return error(status, message),
    };

    let updated = async {
        let mut tx = state.db_pool.begin().await?;
        if !lock_document(&mut tx, plan_id, document_id).await? {
            return Ok(false);
        }
        sqlx::query("DELETE FROM plan_document_grants WHERE document_id = $1")
            .bind(document_id)
            .execute(&mut *tx)
            .await?;
        insert_grants(&mut tx, document_id, &shared_with).await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(true)
    }
    .await;

    match updated {
        Ok(true) => document_response(&state, plan_id, document_id, StatusCode::OK).await,
        Ok(false) => error(StatusCode::NOT_FOUND, "Document not found"),
        Err(e) => internal_error("update document access", e),
    }
}

/// GET /api/plans/{id}/documents/{document_id}/versions/{version}/download
pub async fn download_version(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((plan_id, document_id, version)): Path<(Uuid, Uuid, i32)>,
) -> Response {
    let caller = match resolve_caller(&state, &ctx, plan_id).await {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    if let Caller::Viewer(address) = &caller {
        // Joined through the plan so a grant can't be used via another plan's
        // URL. Missing and unshared documents are indistinguishable.
        let granted = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM plan_document_grants g \
             JOIN plan_documents d ON d.id = g.document_id \
             WHERE d.id = $1 AND d.plan_id = $2 AND g.wallet_address = $3)",
        )
        .bind(document_id)
        .bind(plan_id)
        .bind(address)
        .fetch_one(&state.db_pool)
        .await;
        match granted {
            Ok(true) => {}
            Ok(false) => {
                return error(
                    StatusCode::FORBIDDEN,
                    "You do not have access to this document",
                )
            }
            Err(e) => return internal_error("check document access", e),
        }
    }

    let row = sqlx::query_as::<_, (String, String, String)>(
        "SELECT v.filename, v.content_type, v.storage_path \
         FROM plan_document_versions v JOIN plan_documents d ON d.id = v.document_id \
         WHERE d.id = $1 AND d.plan_id = $2 AND v.version = $3 AND v.status = 'available'",
    )
    .bind(document_id)
    .bind(plan_id)
    .bind(version)
    .fetch_optional(&state.db_pool)
    .await;
    let (filename, content_type, storage_path) = match row {
        Ok(Some(row)) => row,
        Ok(None) => return error(StatusCode::NOT_FOUND, "Document version not available"),
        Err(e) => return internal_error("load document version", e),
    };

    match tokio::fs::read(&storage_path).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, content_type),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{filename}\""),
                ),
                (header::CACHE_CONTROL, "private, no-store".to_string()),
            ],
            bytes,
        )
            .into_response(),
        Err(e) => internal_error("read document", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload(filename: &str, bytes: &[u8]) -> FileUpload {
        FileUpload {
            filename: filename.to_string(),
            content_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    #[test]
    fn accepts_files_whose_contents_match_the_extension() {
        let file = validate_file(&upload("../deed one.pdf", b"%PDF-1.7 x")).unwrap();
        assert_eq!(file.filename, "deed_one.pdf");
        assert_eq!(file.content_type, "application/pdf");
    }

    #[test]
    fn rejects_disguised_empty_oversized_and_malformed_files() {
        let status = |file: &FileUpload| validate_file(file).unwrap_err().0;
        assert_eq!(
            status(&upload("a.pdf", b"MZ executable")),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        assert_eq!(
            status(&upload("a.exe", b"%PDF-1.7")),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        assert_eq!(status(&upload("a.pdf", b"")), StatusCode::BAD_REQUEST);
        let mut big = b"%PDF-".to_vec();
        big.resize(MAX_DOCUMENT_BYTES, 0);
        assert!(validate_file(&upload("a.pdf", &big)).is_ok());
        big.push(0);
        assert_eq!(
            status(&upload("a.pdf", &big)),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            status(&FileUpload {
                filename: "a.pdf".into(),
                content_base64: "not base64!".into()
            }),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn grants_are_canonical_and_deduplicated() {
        let key = [7u8; 32];
        let address = stellar_strkey::ed25519::PublicKey(key).to_string();
        let grants = validate_grants(&[
            address.as_str().to_owned(),
            format!("0x{}", hex::encode(key)),
        ])
        .unwrap();
        assert_eq!(grants, vec![address.as_str().to_owned()]);
        assert!(validate_grants(&["not-an-address".to_string()]).is_err());
    }
}
