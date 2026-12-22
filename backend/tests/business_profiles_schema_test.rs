use axum::http::StatusCode;
use inheritx_backend::business_succession::domain::BusinessProfileStatus;
use inheritx_backend::business_succession::profiles::{
    normalize_registration_key, validate_create_profile, validate_update_profile,
    BusinessProfileError, BusinessProfileRepository, CreateBusinessProfileInput,
    UpdateBusinessProfileInput, MAX_BUSINESS_NAME_CHARS,
};
use sqlx::postgres::PgPoolOptions;

fn valid_create_input() -> CreateBusinessProfileInput {
    CreateBusinessProfileInput {
        owner_account: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF".to_string(),
        name: "Acme Holdings Ltd".to_string(),
        description: "Cross-border logistics and treasury".to_string(),
        industry: "Logistics".to_string(),
        registration_number: "RC-123456".to_string(),
        jurisdiction: "US-DE".to_string(),
        country: "US".to_string(),
        address: "100 Main Street, Wilmington, DE".to_string(),
        website: "https://acme.example".to_string(),
        logo_url: "https://cdn.acme.example/logo.png".to_string(),
        status: Some(BusinessProfileStatus::Draft),
    }
}

#[test]
fn accepts_valid_business_profile_input() {
    assert!(validate_create_profile(&valid_create_input()).is_ok());
}

#[test]
fn rejects_missing_owner_or_invalid_name() {
    let mut missing_owner = valid_create_input();
    missing_owner.owner_account = "   ".to_string();
    assert!(matches!(
        validate_create_profile(&missing_owner),
        Err(BusinessProfileError::Validation(_))
    ));

    let mut empty_name = valid_create_input();
    empty_name.name = "  ".to_string();
    assert!(matches!(
        validate_create_profile(&empty_name),
        Err(BusinessProfileError::Validation(_))
    ));

    let mut long_name = valid_create_input();
    long_name.name = "A".repeat(MAX_BUSINESS_NAME_CHARS + 1);
    assert!(matches!(
        validate_create_profile(&long_name),
        Err(BusinessProfileError::Validation(_))
    ));
}

#[test]
fn rejects_non_http_urls_and_invalid_initial_status() {
    let mut bad_website = valid_create_input();
    bad_website.website = "ftp://acme.example".to_string();
    assert!(matches!(
        validate_create_profile(&bad_website),
        Err(BusinessProfileError::Validation(_))
    ));

    let mut bad_status = valid_create_input();
    bad_status.status = Some(BusinessProfileStatus::Verified);
    assert!(matches!(
        validate_create_profile(&bad_status),
        Err(BusinessProfileError::Validation(_))
    ));
}

#[test]
fn update_validation_guards_partial_updates() {
    let valid_update = UpdateBusinessProfileInput {
        name: Some("Acme Global Holdings".to_string()),
        website: Some("https://global.acme.example".to_string()),
        ..Default::default()
    };
    assert!(validate_update_profile(&valid_update).is_ok());

    let bad_update = UpdateBusinessProfileInput {
        website: Some("javascript:alert(1)".to_string()),
        ..Default::default()
    };
    assert!(matches!(
        validate_update_profile(&bad_update),
        Err(BusinessProfileError::Validation(_))
    ));
}

#[test]
fn normalizes_registration_keys_and_maps_error_status_codes() {
    assert_eq!(
        normalize_registration_key(" US-DE ", " RC-123456 "),
        Some(("us-de".to_string(), "rc-123456".to_string()))
    );
    assert_eq!(normalize_registration_key("US-DE", "   "), None);
    assert_eq!(normalize_registration_key("", "RC-123456"), None);

    let dup = BusinessProfileError::DuplicateRegistration {
        registration_number: "RC-123456".to_string(),
        jurisdiction: "US-DE".to_string(),
    };
    assert_eq!(dup.status_code(), StatusCode::CONFLICT);
    assert_eq!(
        BusinessProfileError::NotFound.status_code(),
        StatusCode::NOT_FOUND
    );
}

/// Optional PostgreSQL integration test: runs when `DATABASE_URL` is configured.
#[tokio::test]
async fn business_profile_repository_crud_duplicate_and_soft_delete_flow() {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return;
    };

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("connect to DATABASE_URL");

    let repo = BusinessProfileRepository::new(pool);
    let mut input = valid_create_input();
    input.registration_number = format!("RC-TEST-{}", uuid::Uuid::new_v4());

    let created = repo.create(&input).await.expect("create business profile");
    assert_eq!(created.owner_account, input.owner_account);
    assert_eq!(created.jurisdiction, "US-DE");
    assert!(!created.is_deleted());

    // Duplicate registration in the same jurisdiction must fail with 409 Conflict.
    let dup_err = repo.create(&input).await.unwrap_err();
    assert!(matches!(
        dup_err,
        BusinessProfileError::DuplicateRegistration { .. }
    ));

    // Owner and verification status queries return the profile.
    let by_owner = repo
        .find_by_owner(&input.owner_account, false)
        .await
        .expect("find_by_owner");
    assert!(by_owner.iter().any(|b| b.id == created.id));

    let pending = repo
        .update_verification_status(created.id, BusinessProfileStatus::Pending)
        .await
        .expect("transition draft -> pending");
    assert_eq!(pending.status, BusinessProfileStatus::Pending);

    // Soft-delete hides it from active lookups and releases the registration number.
    let deleted = repo.soft_delete(created.id).await.expect("soft_delete");
    assert!(deleted.is_deleted());
    assert!(repo.find_by_id(created.id, false).await.unwrap().is_none());
    assert!(repo.find_by_id(created.id, true).await.unwrap().is_some());
}
