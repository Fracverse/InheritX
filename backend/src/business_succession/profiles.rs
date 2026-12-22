//! Persistent business profile models, validation, and repository (BE-BS-02).
//!
//! Provides typed CRUD, owner/verification queries, soft-delete/restore, and
//! deterministic duplicate-registration handling backed by the `businesses`
//! PostgreSQL table.

use crate::business_succession::domain::{BusinessProfileStatus, DomainError};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

pub const MAX_BUSINESS_NAME_CHARS: usize = 120;
pub const MAX_DESCRIPTION_CHARS: usize = 2_000;
pub const MAX_INDUSTRY_CHARS: usize = 120;
pub const MAX_REGISTRATION_NUMBER_CHARS: usize = 120;
pub const MAX_JURISDICTION_CHARS: usize = 120;
pub const MAX_ADDRESS_CHARS: usize = 500;
pub const MAX_WEBSITE_CHARS: usize = 300;

const PG_UNIQUE_VIOLATION: &str = "23505";

#[derive(Debug, Error)]
pub enum BusinessProfileError {
    #[error("invalid business profile: {0}")]
    Validation(String),
    #[error("a business with registration number '{registration_number}' in '{jurisdiction}' is already registered")]
    DuplicateRegistration {
        registration_number: String,
        jurisdiction: String,
    },
    #[error("business profile not found")]
    NotFound,
    #[error("{0}")]
    InvalidStatusTransition(#[from] DomainError),
    #[error("database error: {0}")]
    Database(sqlx::Error),
}

impl BusinessProfileError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::Validation(_) => StatusCode::BAD_REQUEST,
            Self::DuplicateRegistration { .. } | Self::InvalidStatusTransition(_) => {
                StatusCode::CONFLICT
            }
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Database(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Maps PostgreSQL `23505` unique constraint violations on the business
    /// registration indexes into [`BusinessProfileError::DuplicateRegistration`].
    pub fn from_db_error(err: sqlx::Error, registration_number: &str, jurisdiction: &str) -> Self {
        if let sqlx::Error::Database(ref db_err) = err {
            if db_err.code().as_deref() == Some(PG_UNIQUE_VIOLATION) {
                let constraint = db_err.constraint().unwrap_or_default();
                if constraint.contains("unique_registration") {
                    return Self::DuplicateRegistration {
                        registration_number: registration_number.trim().to_string(),
                        jurisdiction: jurisdiction.trim().to_string(),
                    };
                }
            }
        }
        Self::Database(err)
    }
}

impl From<sqlx::Error> for BusinessProfileError {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err)
    }
}

impl IntoResponse for BusinessProfileError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let message = match &self {
            Self::Database(_) => "An internal database error occurred".to_string(),
            other => other.to_string(),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

/// Persistent row in the `businesses` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct BusinessProfile {
    pub id: Uuid,
    pub owner_account: String,
    pub name: String,
    pub description: String,
    pub industry: String,
    pub registration_number: String,
    pub jurisdiction: String,
    pub country: String,
    pub address: String,
    pub website: String,
    pub logo_url: String,
    pub registration_documents: serde_json::Value,
    pub status: BusinessProfileStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
}

impl BusinessProfile {
    pub fn is_deleted(&self) -> bool {
        self.deleted_at.is_some()
    }
}

/// Input payload for creating a business profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateBusinessProfileInput {
    pub owner_account: String,
    pub name: String,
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

/// Input payload for updating mutable business profile attributes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateBusinessProfileInput {
    pub name: Option<String>,
    pub description: Option<String>,
    pub industry: Option<String>,
    pub registration_number: Option<String>,
    pub jurisdiction: Option<String>,
    pub country: Option<String>,
    pub address: Option<String>,
    pub website: Option<String>,
    pub logo_url: Option<String>,
}

/// Normalized `(jurisdiction, registration_number)` key matching the SQL
/// partial unique indexes for duplicate registration detection.
pub fn normalize_registration_key(
    jurisdiction: &str,
    registration_number: &str,
) -> Option<(String, String)> {
    let j = jurisdiction.trim().to_ascii_lowercase();
    let r = registration_number.trim().to_ascii_lowercase();
    if j.is_empty() || r.is_empty() {
        None
    } else {
        Some((j, r))
    }
}

fn validate_url(field: &str, raw: &str) -> Result<(), BusinessProfileError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.chars().count() > MAX_WEBSITE_CHARS {
        return Err(BusinessProfileError::Validation(format!(
            "{field} must be {MAX_WEBSITE_CHARS} characters or fewer"
        )));
    }
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(BusinessProfileError::Validation(format!(
            "{field} must start with http:// or https://"
        )));
    }
    Ok(())
}

/// Validates a [`CreateBusinessProfileInput`] before database persistence.
pub fn validate_create_profile(
    input: &CreateBusinessProfileInput,
) -> Result<(), BusinessProfileError> {
    if input.owner_account.trim().is_empty() {
        return Err(BusinessProfileError::Validation(
            "owner_account is required".to_string(),
        ));
    }
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > MAX_BUSINESS_NAME_CHARS {
        return Err(BusinessProfileError::Validation(format!(
            "name must be between 1 and {MAX_BUSINESS_NAME_CHARS} characters"
        )));
    }
    if input.description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(BusinessProfileError::Validation(format!(
            "description must be {MAX_DESCRIPTION_CHARS} characters or fewer"
        )));
    }
    if input.industry.chars().count() > MAX_INDUSTRY_CHARS {
        return Err(BusinessProfileError::Validation(format!(
            "industry must be {MAX_INDUSTRY_CHARS} characters or fewer"
        )));
    }
    if input.registration_number.chars().count() > MAX_REGISTRATION_NUMBER_CHARS {
        return Err(BusinessProfileError::Validation(format!(
            "registration_number must be {MAX_REGISTRATION_NUMBER_CHARS} characters or fewer"
        )));
    }
    if input.jurisdiction.chars().count() > MAX_JURISDICTION_CHARS {
        return Err(BusinessProfileError::Validation(format!(
            "jurisdiction must be {MAX_JURISDICTION_CHARS} characters or fewer"
        )));
    }
    if input.address.chars().count() > MAX_ADDRESS_CHARS {
        return Err(BusinessProfileError::Validation(format!(
            "address must be {MAX_ADDRESS_CHARS} characters or fewer"
        )));
    }
    validate_url("website", &input.website)?;
    validate_url("logo_url", &input.logo_url)?;

    if let Some(status) = input.status {
        if !matches!(
            status,
            BusinessProfileStatus::Draft | BusinessProfileStatus::Pending
        ) {
            return Err(BusinessProfileError::Validation(
                "initial business profile status must be 'draft' or 'pending'".to_string(),
            ));
        }
    }

    Ok(())
}

/// Validates an [`UpdateBusinessProfileInput`] before applying changes.
pub fn validate_update_profile(
    input: &UpdateBusinessProfileInput,
) -> Result<(), BusinessProfileError> {
    if let Some(name) = &input.name {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.chars().count() > MAX_BUSINESS_NAME_CHARS {
            return Err(BusinessProfileError::Validation(format!(
                "name must be between 1 and {MAX_BUSINESS_NAME_CHARS} characters"
            )));
        }
    }
    if let Some(desc) = &input.description {
        if desc.chars().count() > MAX_DESCRIPTION_CHARS {
            return Err(BusinessProfileError::Validation(format!(
                "description must be {MAX_DESCRIPTION_CHARS} characters or fewer"
            )));
        }
    }
    if let Some(industry) = &input.industry {
        if industry.chars().count() > MAX_INDUSTRY_CHARS {
            return Err(BusinessProfileError::Validation(format!(
                "industry must be {MAX_INDUSTRY_CHARS} characters or fewer"
            )));
        }
    }
    if let Some(reg) = &input.registration_number {
        if reg.chars().count() > MAX_REGISTRATION_NUMBER_CHARS {
            return Err(BusinessProfileError::Validation(format!(
                "registration_number must be {MAX_REGISTRATION_NUMBER_CHARS} characters or fewer"
            )));
        }
    }
    if let Some(jurisdiction) = &input.jurisdiction {
        if jurisdiction.chars().count() > MAX_JURISDICTION_CHARS {
            return Err(BusinessProfileError::Validation(format!(
                "jurisdiction must be {MAX_JURISDICTION_CHARS} characters or fewer"
            )));
        }
    }
    if let Some(address) = &input.address {
        if address.chars().count() > MAX_ADDRESS_CHARS {
            return Err(BusinessProfileError::Validation(format!(
                "address must be {MAX_ADDRESS_CHARS} characters or fewer"
            )));
        }
    }
    if let Some(website) = &input.website {
        validate_url("website", website)?;
    }
    if let Some(logo_url) = &input.logo_url {
        validate_url("logo_url", logo_url)?;
    }
    Ok(())
}

// ── Repository ───────────────────────────────────────────────────────────────

const PROFILE_COLUMNS: &str = "id, owner_account, name, description, industry, \
    registration_number, jurisdiction, country, address, website, logo_url, \
    registration_documents, status, created_at, updated_at, deleted_at";

/// PostgreSQL repository for `businesses` records.
#[derive(Clone)]
pub struct BusinessProfileRepository {
    pool: PgPool,
}

impl BusinessProfileRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Creates a new business profile, enforcing validation and duplicate
    /// registration uniqueness within the same jurisdiction.
    pub async fn create(
        &self,
        input: &CreateBusinessProfileInput,
    ) -> Result<BusinessProfile, BusinessProfileError> {
        validate_create_profile(input)?;

        let status = input.status.unwrap_or(BusinessProfileStatus::Draft);
        let jurisdiction = if input.jurisdiction.trim().is_empty() {
            input.country.trim()
        } else {
            input.jurisdiction.trim()
        };
        let country = if input.country.trim().is_empty() {
            jurisdiction
        } else {
            input.country.trim()
        };

        let query = format!(
            "INSERT INTO businesses (
                owner_account, name, description, industry, registration_number,
                jurisdiction, country, address, website, logo_url, status
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             RETURNING {PROFILE_COLUMNS}"
        );

        sqlx::query_as::<_, BusinessProfile>(&query)
            .bind(input.owner_account.trim())
            .bind(input.name.trim())
            .bind(input.description.trim())
            .bind(input.industry.trim())
            .bind(input.registration_number.trim())
            .bind(jurisdiction)
            .bind(country)
            .bind(input.address.trim())
            .bind(input.website.trim())
            .bind(input.logo_url.trim())
            .bind(status)
            .fetch_one(&self.pool)
            .await
            .map_err(|err| {
                BusinessProfileError::from_db_error(err, &input.registration_number, jurisdiction)
            })
    }

    /// Finds a business profile by ID. Excludes soft-deleted rows unless
    /// `include_deleted` is `true`.
    pub async fn find_by_id(
        &self,
        id: Uuid,
        include_deleted: bool,
    ) -> Result<Option<BusinessProfile>, BusinessProfileError> {
        let query = if include_deleted {
            format!("SELECT {PROFILE_COLUMNS} FROM businesses WHERE id = $1")
        } else {
            format!("SELECT {PROFILE_COLUMNS} FROM businesses WHERE id = $1 AND deleted_at IS NULL")
        };

        let row = sqlx::query_as::<_, BusinessProfile>(&query)
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// Lists all business profiles owned by `owner_account` (uses
    /// `businesses_owner_account_active_idx` when `include_deleted` is `false`).
    pub async fn find_by_owner(
        &self,
        owner_account: &str,
        include_deleted: bool,
    ) -> Result<Vec<BusinessProfile>, BusinessProfileError> {
        let query = if include_deleted {
            format!(
                "SELECT {PROFILE_COLUMNS} FROM businesses
                 WHERE owner_account = $1
                 ORDER BY created_at DESC"
            )
        } else {
            format!(
                "SELECT {PROFILE_COLUMNS} FROM businesses
                 WHERE owner_account = $1 AND deleted_at IS NULL
                 ORDER BY created_at DESC"
            )
        };

        let rows = sqlx::query_as::<_, BusinessProfile>(&query)
            .bind(owner_account.trim())
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Queries active business profiles by verification status (uses
    /// `businesses_verification_status_active_idx`).
    pub async fn find_by_verification_status(
        &self,
        status: BusinessProfileStatus,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<BusinessProfile>, BusinessProfileError> {
        let query = format!(
            "SELECT {PROFILE_COLUMNS} FROM businesses
             WHERE status = $1 AND deleted_at IS NULL
             ORDER BY updated_at DESC
             LIMIT $2 OFFSET $3"
        );

        let rows = sqlx::query_as::<_, BusinessProfile>(&query)
            .bind(status)
            .bind(limit.clamp(1, 200))
            .bind(offset.max(0))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Looks up an active business by normalized `(jurisdiction, registration_number)`.
    pub async fn find_by_registration(
        &self,
        jurisdiction: &str,
        registration_number: &str,
    ) -> Result<Option<BusinessProfile>, BusinessProfileError> {
        let Some((norm_jurisdiction, norm_reg)) =
            normalize_registration_key(jurisdiction, registration_number)
        else {
            return Ok(None);
        };

        let query = format!(
            "SELECT {PROFILE_COLUMNS} FROM businesses
             WHERE deleted_at IS NULL
               AND lower(trim(jurisdiction)) = $1
               AND lower(trim(registration_number)) = $2"
        );

        let row = sqlx::query_as::<_, BusinessProfile>(&query)
            .bind(norm_jurisdiction)
            .bind(norm_reg)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// Updates mutable fields on an active business profile.
    pub async fn update(
        &self,
        id: Uuid,
        input: &UpdateBusinessProfileInput,
    ) -> Result<BusinessProfile, BusinessProfileError> {
        validate_update_profile(input)?;

        let existing = self
            .find_by_id(id, false)
            .await?
            .ok_or(BusinessProfileError::NotFound)?;

        let name = input
            .name
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.name);
        let description = input
            .description
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.description);
        let industry = input
            .industry
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.industry);
        let registration_number = input
            .registration_number
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.registration_number);
        let jurisdiction = input
            .jurisdiction
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.jurisdiction);
        let country = input
            .country
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.country);
        let address = input
            .address
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.address);
        let website = input
            .website
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.website);
        let logo_url = input
            .logo_url
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.logo_url);

        let query = format!(
            "UPDATE businesses
             SET name = $1,
                 description = $2,
                 industry = $3,
                 registration_number = $4,
                 jurisdiction = $5,
                 country = $6,
                 address = $7,
                 website = $8,
                 logo_url = $9,
                 updated_at = NOW()
             WHERE id = $10 AND deleted_at IS NULL
             RETURNING {PROFILE_COLUMNS}"
        );

        sqlx::query_as::<_, BusinessProfile>(&query)
            .bind(name)
            .bind(description)
            .bind(industry)
            .bind(registration_number)
            .bind(jurisdiction)
            .bind(country)
            .bind(address)
            .bind(website)
            .bind(logo_url)
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|err| {
                BusinessProfileError::from_db_error(err, registration_number, jurisdiction)
            })?
            .ok_or(BusinessProfileError::NotFound)
    }

    /// Transitions a business profile's verification status using
    /// [`BusinessProfileStatus::transition`].
    pub async fn update_verification_status(
        &self,
        id: Uuid,
        target: BusinessProfileStatus,
    ) -> Result<BusinessProfile, BusinessProfileError> {
        let mut tx = self.pool.begin().await?;
        let current = sqlx::query_scalar::<_, BusinessProfileStatus>(
            "SELECT status FROM businesses WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(BusinessProfileError::NotFound)?;

        let next = current.transition(target)?;
        let query = format!(
            "UPDATE businesses
             SET status = $1, updated_at = NOW()
             WHERE id = $2 AND deleted_at IS NULL
             RETURNING {PROFILE_COLUMNS}"
        );

        let updated = sqlx::query_as::<_, BusinessProfile>(&query)
            .bind(next)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(updated)
    }

    /// Soft-deletes a business profile by setting `deleted_at = NOW()`.
    pub async fn soft_delete(&self, id: Uuid) -> Result<BusinessProfile, BusinessProfileError> {
        let query = format!(
            "UPDATE businesses
             SET deleted_at = NOW(), updated_at = NOW()
             WHERE id = $1 AND deleted_at IS NULL
             RETURNING {PROFILE_COLUMNS}"
        );

        sqlx::query_as::<_, BusinessProfile>(&query)
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(BusinessProfileError::NotFound)
    }

    /// Restores a previously soft-deleted business profile, checking duplicate
    /// registration uniqueness again on restore.
    pub async fn restore(&self, id: Uuid) -> Result<BusinessProfile, BusinessProfileError> {
        let existing = self
            .find_by_id(id, true)
            .await?
            .ok_or(BusinessProfileError::NotFound)?;

        let query = format!(
            "UPDATE businesses
             SET deleted_at = NULL, updated_at = NOW()
             WHERE id = $1 AND deleted_at IS NOT NULL
             RETURNING {PROFILE_COLUMNS}"
        );

        sqlx::query_as::<_, BusinessProfile>(&query)
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|err| {
                BusinessProfileError::from_db_error(
                    err,
                    &existing.registration_number,
                    &existing.jurisdiction,
                )
            })?
            .ok_or(BusinessProfileError::NotFound)
    }
}
