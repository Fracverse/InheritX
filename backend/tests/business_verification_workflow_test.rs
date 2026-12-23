//! Unit and DB-backed integration tests for Business Ownership Verification (BE-BS-04).

use axum::http::StatusCode;
use inheritx_backend::auth::UserContext;
use inheritx_backend::business_succession::domain::BusinessProfileStatus;
use inheritx_backend::business_succession::profiles::{
    BusinessProfileRepository, CreateBusinessProfileInput,
};
use inheritx_backend::business_succession::verification::{
    require_authorized_reviewer, validate_review_decision, validate_submission,
    BusinessVerificationService, EvidenceInput, EvidenceType, ReviewDecisionAction,
    ReviewDecisionRequest, SubmitVerificationRequest, VerificationError, VerificationStatus,
};
use inheritx_backend::DbManager;
use uuid::Uuid;

fn sample_submission() -> SubmitVerificationRequest {
    SubmitVerificationRequest {
        submission_notes: "Certificate of incorporation and board resolution attached".to_string(),
        evidence: vec![EvidenceInput {
            document_id: Some(Uuid::new_v4()),
            evidence_type: EvidenceType::CertificateOfIncorporation,
            label: "Certificate of Incorporation".to_string(),
            reference_url: "".to_string(),
        }],
    }
}

#[test]
fn verification_status_state_machine_enforces_valid_transitions_and_profile_mapping() {
    use VerificationStatus::*;

    // Happy path: Draft -> Submitted -> UnderReview -> Approved
    assert_eq!(Draft.transition(Submitted).unwrap(), Submitted);
    assert_eq!(Submitted.transition(UnderReview).unwrap(), UnderReview);
    assert_eq!(UnderReview.transition(Approved).unwrap(), Approved);

    // Additional-documents correction loop: UnderReview -> AdditionalDocumentsRequired -> Submitted
    assert_eq!(
        UnderReview.transition(AdditionalDocumentsRequired).unwrap(),
        AdditionalDocumentsRequired
    );
    assert_eq!(
        AdditionalDocumentsRequired.transition(Submitted).unwrap(),
        Submitted
    );

    // Rejection and resubmission
    assert_eq!(UnderReview.transition(Rejected).unwrap(), Rejected);
    assert_eq!(Rejected.transition(Submitted).unwrap(), Submitted);

    // Terminal state Approved cannot transition further
    assert!(Approved.allowed_transitions().is_empty());
    assert!(matches!(
        Approved.transition(Rejected),
        Err(VerificationError::InvalidTransition { .. })
    ));

    // Coarse business profile status mapping
    assert_eq!(
        Draft.to_business_profile_status(),
        BusinessProfileStatus::Draft
    );
    assert_eq!(
        Submitted.to_business_profile_status(),
        BusinessProfileStatus::Pending
    );
    assert_eq!(
        AdditionalDocumentsRequired.to_business_profile_status(),
        BusinessProfileStatus::Pending
    );
    assert_eq!(
        Approved.to_business_profile_status(),
        BusinessProfileStatus::Verified
    );
    assert_eq!(
        Rejected.to_business_profile_status(),
        BusinessProfileStatus::Rejected
    );
}

#[test]
fn submission_validation_requires_evidence_labels_and_document_or_url() {
    assert!(validate_submission(&sample_submission()).is_ok());

    let empty = SubmitVerificationRequest {
        submission_notes: String::new(),
        evidence: vec![],
    };
    let err = validate_submission(&empty).unwrap_err();
    assert_eq!(err.status_code(), StatusCode::BAD_REQUEST);

    let missing_ref = SubmitVerificationRequest {
        submission_notes: String::new(),
        evidence: vec![EvidenceInput {
            document_id: None,
            evidence_type: EvidenceType::BoardResolution,
            label: "   ".to_string(),
            reference_url: "".to_string(),
        }],
    };
    match validate_submission(&missing_ref).unwrap_err() {
        VerificationError::ValidationFields(fields) => {
            assert!(fields.contains_key("evidence.0.label"));
            assert!(fields.contains_key("evidence.0"));
        }
        other => panic!("expected ValidationFields, got {other:?}"),
    }

    let bad_url = SubmitVerificationRequest {
        submission_notes: String::new(),
        evidence: vec![EvidenceInput {
            document_id: None,
            evidence_type: EvidenceType::TaxRegistration,
            label: "Tax Certificate".to_string(),
            reference_url: "ftp://insecure.example/tax.pdf".to_string(),
        }],
    };
    assert!(matches!(
        validate_submission(&bad_url),
        Err(VerificationError::ValidationFields(_))
    ));
}

#[test]
fn review_decision_validation_enforces_reasons_and_requested_documents() {
    // Approve and StartReview do not require a reason.
    assert!(validate_review_decision(&ReviewDecisionRequest {
        action: ReviewDecisionAction::StartReview,
        reason: None,
        requested_documents: vec![],
    })
    .is_ok());
    assert!(validate_review_decision(&ReviewDecisionRequest {
        action: ReviewDecisionAction::Approve,
        reason: Some("Verified against corporate registry".to_string()),
        requested_documents: vec![],
    })
    .is_ok());

    // Reject requires a non-empty reason.
    let reject_no_reason = ReviewDecisionRequest {
        action: ReviewDecisionAction::Reject,
        reason: Some("   ".to_string()),
        requested_documents: vec![],
    };
    assert!(matches!(
        validate_review_decision(&reject_no_reason),
        Err(VerificationError::ValidationFields(fields)) if fields.contains_key("reason")
    ));

    // RequestAdditionalDocuments requires both reason and requested_documents.
    let missing_docs = ReviewDecisionRequest {
        action: ReviewDecisionAction::RequestAdditionalDocuments,
        reason: None,
        requested_documents: vec![],
    };
    match validate_review_decision(&missing_docs).unwrap_err() {
        VerificationError::ValidationFields(fields) => {
            assert!(fields.contains_key("reason"));
            assert!(fields.contains_key("requested_documents"));
        }
        other => panic!("expected ValidationFields, got {other:?}"),
    }

    let valid_doc_request = ReviewDecisionRequest {
        action: ReviewDecisionAction::RequestAdditionalDocuments,
        reason: Some("Board resolution is missing director signatures".to_string()),
        requested_documents: vec!["Signed board resolution".to_string()],
    };
    assert!(validate_review_decision(&valid_doc_request).is_ok());
}

#[test]
fn reviewer_authorization_only_permits_authorized_reviewer_roles() {
    for role in ["admin", "super_admin", "reviewer", "compliance"] {
        let ctx = UserContext {
            user_id: "reviewer-1".to_string(),
            role: role.to_string(),
        };
        assert_eq!(
            require_authorized_reviewer(&ctx).unwrap(),
            "reviewer-1".to_string()
        );
    }

    for role in ["user", "owner", "editor", "viewer", ""] {
        let ctx = UserContext {
            user_id: "wallet-1".to_string(),
            role: role.to_string(),
        };
        let err = require_authorized_reviewer(&ctx).unwrap_err();
        assert_eq!(err.status_code(), StatusCode::FORBIDDEN);
    }
}

/// Optional PostgreSQL integration test: runs when `WATCHDOG_TEST_DATABASE_URL` is set.
#[tokio::test]
async fn verification_workflow_end_to_end_persists_evidence_decisions_and_history() {
    let Ok(url) = std::env::var("WATCHDOG_TEST_DATABASE_URL") else {
        eprintln!("skipping DB test: WATCHDOG_TEST_DATABASE_URL is not set");
        return;
    };

    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .expect("connect to test db");
    DbManager::run_migrations(&pool)
        .await
        .expect("migrations must apply");

    let profile_repo = BusinessProfileRepository::new(pool.clone());
    let owner_wallet = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";
    let business = profile_repo
        .create_with_owner(
            &CreateBusinessProfileInput {
                owner_account: owner_wallet.to_string(),
                name: "Verified Holdings Ltd".to_string(),
                description: "Treasury".to_string(),
                industry: "Finance".to_string(),
                registration_number: format!("RC-VER-{}", Uuid::new_v4()),
                jurisdiction: "US-DE".to_string(),
                country: "US".to_string(),
                address: "100 Main St".to_string(),
                website: "https://verified.example".to_string(),
                logo_url: String::new(),
                status: Some(BusinessProfileStatus::Draft),
            },
            "Founder",
        )
        .await
        .expect("create business");

    let service = BusinessVerificationService::new(pool.clone());

    // 1. Owner submits ownership verification with evidence.
    let submitted = service
        .submit(business.id, owner_wallet, &sample_submission())
        .await
        .expect("submit verification");
    assert_eq!(submitted.verification.status, VerificationStatus::Submitted);
    assert_eq!(submitted.evidence.len(), 1);
    assert_eq!(submitted.history.len(), 1);

    // 2. Reviewer requests additional documents (incomplete submission returned for correction).
    let requested = service
        .review(
            submitted.verification.id,
            "reviewer-admin-1",
            &ReviewDecisionRequest {
                action: ReviewDecisionAction::RequestAdditionalDocuments,
                reason: Some("Please upload current shareholder register".to_string()),
                requested_documents: vec!["Shareholder register".to_string()],
            },
        )
        .await
        .expect("request additional documents");
    assert_eq!(
        requested.verification.status,
        VerificationStatus::AdditionalDocumentsRequired
    );
    assert_eq!(
        requested.verification.reviewer_id.as_deref(),
        Some("reviewer-admin-1")
    );
    assert!(requested.verification.reviewed_at.is_some());

    // 3. Owner resubmits with additional evidence.
    let resubmitted = service
        .submit(
            business.id,
            owner_wallet,
            &SubmitVerificationRequest {
                submission_notes: "Attached shareholder register".to_string(),
                evidence: vec![EvidenceInput {
                    document_id: Some(Uuid::new_v4()),
                    evidence_type: EvidenceType::ShareholderRegister,
                    label: "Shareholder Register 2026".to_string(),
                    reference_url: String::new(),
                }],
            },
        )
        .await
        .expect("resubmit verification");
    assert_eq!(
        resubmitted.verification.status,
        VerificationStatus::Submitted
    );
    assert_eq!(resubmitted.evidence.len(), 2);

    // 4. Reviewer approves submission and business profile becomes verified.
    let approved = service
        .review(
            resubmitted.verification.id,
            "reviewer-admin-2",
            &ReviewDecisionRequest {
                action: ReviewDecisionAction::Approve,
                reason: Some("All ownership documents verified".to_string()),
                requested_documents: vec![],
            },
        )
        .await
        .expect("approve verification");
    assert_eq!(approved.verification.status, VerificationStatus::Approved);
    assert_eq!(
        approved.verification.reviewer_id.as_deref(),
        Some("reviewer-admin-2")
    );
    assert_eq!(approved.history.len(), 4);

    let refreshed_business = profile_repo
        .find_by_id(business.id, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(refreshed_business.status, BusinessProfileStatus::Verified);
}
