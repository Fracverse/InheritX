use inheritx_backend::business_access::Role;
use inheritx_backend::business_succession::authz::{
    AuthorizationPolicy, AuthzError, SuccessionAction,
};
use inheritx_backend::business_succession::domain::{
    validate_successor_allocations, ApprovalDecision, ApprovalQuorum, AssetVerificationStatus,
    BusinessProfileStatus, DomainError, SuccessionPlanStatus, SuccessorAllocation,
    TOTAL_ALLOCATION_BPS,
};
use inheritx_backend::business_succession::events::{DomainEvent, DomainEventType, RetryPolicy};
use inheritx_backend::business_succession::soroban::{
    derive_idempotency_key, SorobanBoundaryError, SorobanInvocationRequest, SorobanOperation,
    StellarSorobanAdapter, TxLifecycleStatus,
};
use inheritx_backend::stellar_submit::StellarSubmitClient;
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;

#[test]
fn business_profile_state_machine_enforces_valid_transitions() {
    use BusinessProfileStatus::*;

    assert_eq!(Draft.transition(Pending), Ok(Pending));
    assert_eq!(Pending.transition(Verified), Ok(Verified));
    assert_eq!(Pending.transition(Rejected), Ok(Rejected));
    assert_eq!(Rejected.transition(Draft), Ok(Draft));
    assert_eq!(Verified.transition(Pending), Ok(Pending));

    assert!(matches!(
        Draft.transition(Verified),
        Err(DomainError::InvalidTransition { .. })
    ));
    assert!(matches!(
        Draft.transition(Rejected),
        Err(DomainError::InvalidTransition { .. })
    ));
}

#[test]
fn asset_verification_state_machine_enforces_valid_transitions() {
    use AssetVerificationStatus::*;

    assert!(Unverified.can_transition_to(Pending));
    assert!(!Unverified.can_transition_to(Verified));
    assert!(Pending.can_transition_to(Verified));
    assert!(Pending.can_transition_to(Rejected));
    assert!(Verified.can_transition_to(Pending));
    assert!(Rejected.can_transition_to(Pending));
}

#[test]
fn succession_plan_state_machine_covers_full_lifecycle_and_guards_terminals() {
    use SuccessionPlanStatus::*;

    let flow = [
        Draft,
        Submitted,
        PendingApproval,
        Active,
        Triggering,
        Triggered,
        Executing,
        Completed,
    ];
    for pair in flow.windows(2) {
        assert_eq!(
            pair[0].transition(pair[1]),
            Ok(pair[1]),
            "expected {:?} -> {:?} to succeed",
            pair[0],
            pair[1]
        );
    }

    // Pause / resume and failure recovery paths.
    assert_eq!(Active.transition(Paused), Ok(Paused));
    assert_eq!(Paused.transition(Active), Ok(Active));
    assert_eq!(Triggering.transition(Failed), Ok(Failed));
    assert_eq!(Failed.transition(Triggering), Ok(Triggering));
    assert_eq!(Failed.transition(Executing), Ok(Executing));
    assert_eq!(Failed.transition(Cancelled), Ok(Cancelled));

    // Terminal states cannot transition anywhere.
    assert!(Completed.is_terminal());
    assert!(Cancelled.is_terminal());
    assert!(Completed.allowed_transitions().is_empty());
    assert!(Cancelled.allowed_transitions().is_empty());
    assert!(matches!(
        Completed.transition(Active),
        Err(DomainError::InvalidTransition { .. })
    ));

    // Illegal jumps are rejected.
    assert!(matches!(
        Draft.transition(Active),
        Err(DomainError::InvalidTransition { .. })
    ));
    assert!(matches!(
        Active.transition(Completed),
        Err(DomainError::InvalidTransition { .. })
    ));

    // Asset removal guard matches plan lifecycle.
    assert!(Active.blocks_asset_removal());
    assert!(Triggered.blocks_asset_removal());
    assert!(!Completed.blocks_asset_removal());
    assert!(!Cancelled.blocks_asset_removal());
}

#[test]
fn successor_allocations_require_exact_10000_bps_and_unique_valid_emails() {
    let valid = vec![
        SuccessorAllocation {
            name: "Alice".to_string(),
            email: "alice@company.example".to_string(),
            wallet_address: None,
            allocation_bps: 6_000,
        },
        SuccessorAllocation {
            name: "Bob".to_string(),
            email: "bob@company.example".to_string(),
            wallet_address: None,
            allocation_bps: 4_000,
        },
    ];
    assert_eq!(
        valid.iter().map(|s| s.allocation_bps).sum::<u32>(),
        TOTAL_ALLOCATION_BPS
    );
    assert_eq!(validate_successor_allocations(&valid), Ok(()));

    // Empty list rejected.
    assert!(validate_successor_allocations(&[]).is_err());

    // Sum != 10_000 rejected.
    let under = vec![SuccessorAllocation {
        name: "Alice".to_string(),
        email: "alice@company.example".to_string(),
        wallet_address: None,
        allocation_bps: 9_500,
    }];
    assert!(validate_successor_allocations(&under).is_err());

    // Case-insensitive duplicate email rejected.
    let duplicate = vec![
        SuccessorAllocation {
            name: "Alice".to_string(),
            email: "Alice@Company.example".to_string(),
            wallet_address: None,
            allocation_bps: 5_000,
        },
        SuccessorAllocation {
            name: "Alice 2".to_string(),
            email: "alice@company.example".to_string(),
            wallet_address: None,
            allocation_bps: 5_000,
        },
    ];
    assert!(validate_successor_allocations(&duplicate).is_err());

    // Malformed email rejected.
    let bad_email = vec![SuccessorAllocation {
        name: "Alice".to_string(),
        email: "not-an-email".to_string(),
        wallet_address: None,
        allocation_bps: 10_000,
    }];
    assert!(validate_successor_allocations(&bad_email).is_err());
}

#[test]
fn approval_quorum_evaluates_threshold_and_rejections() {
    use ApprovalDecision::*;

    let met = ApprovalQuorum::new(2, &[Approved, Approved, Pending]).unwrap();
    assert!(met.is_satisfied());
    assert_eq!(met.remaining(), 0);

    let unmet = ApprovalQuorum::new(2, &[Approved, Pending]).unwrap();
    assert!(!unmet.is_satisfied());
    assert_eq!(unmet.remaining(), 1);

    let expired_does_not_count = ApprovalQuorum::new(2, &[Approved, Expired, Pending]).unwrap();
    assert!(!expired_does_not_count.is_satisfied());
    assert_eq!(expired_does_not_count.approved, 1);

    // Any active rejection blocks quorum even if approvals meet threshold.
    let blocked = ApprovalQuorum::new(2, &[Approved, Approved, Rejected]).unwrap();
    assert!(!blocked.is_satisfied());

    // Invalid thresholds rejected.
    assert!(ApprovalQuorum::new(0, &[]).is_err());
    assert!(ApprovalQuorum::new(99, &[]).is_err());
}

#[test]
fn authorization_policy_enforces_rbac_matrix_across_all_roles() {
    use Role::*;
    use SuccessionAction::*;

    // Owner can perform every action.
    for action in [
        ViewBusiness,
        UpdateBusinessProfile,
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
    ] {
        assert_eq!(AuthorizationPolicy::authorize(Owner, action), Ok(()));
    }

    // Admin can manage access and approve, but cannot manage other admins or submit/cancel/trigger plans.
    assert_eq!(AuthorizationPolicy::authorize(Admin, ApprovePlan), Ok(()));
    assert_eq!(
        AuthorizationPolicy::authorize(Admin, ManageCollaborators),
        Ok(())
    );
    assert!(matches!(
        AuthorizationPolicy::authorize(Admin, ManageAdmins),
        Err(AuthzError::Forbidden { .. })
    ));
    assert!(matches!(
        AuthorizationPolicy::authorize(Admin, SubmitPlan),
        Err(AuthzError::Forbidden { .. })
    ));
    assert!(matches!(
        AuthorizationPolicy::authorize(Admin, CancelPlan),
        Err(AuthzError::Forbidden { .. })
    ));
    assert!(matches!(
        AuthorizationPolicy::authorize(Admin, ManageGuardians),
        Err(AuthzError::Forbidden { .. })
    ));
    assert!(matches!(
        AuthorizationPolicy::authorize(Editor, ManageProofOfLife),
        Err(AuthzError::Forbidden { .. })
    ));

    // Editor can edit assets/successors/drafts, but cannot manage access or approve plans.
    assert_eq!(
        AuthorizationPolicy::authorize(Editor, RegisterAsset),
        Ok(())
    );
    assert_eq!(
        AuthorizationPolicy::authorize(Editor, EditPlanDraft),
        Ok(())
    );
    assert!(matches!(
        AuthorizationPolicy::authorize(Editor, ApprovePlan),
        Err(AuthzError::Forbidden { .. })
    ));

    // Viewer is strictly read-only.
    assert_eq!(AuthorizationPolicy::authorize(Viewer, ViewBusiness), Ok(()));
    assert_eq!(
        AuthorizationPolicy::authorize(Viewer, ViewExecutionStatus),
        Ok(())
    );
    assert!(matches!(
        AuthorizationPolicy::authorize(Viewer, EditPlanDraft),
        Err(AuthzError::Forbidden { .. })
    ));
}

#[test]
fn soroban_boundary_enforces_tx_transitions_idempotency_and_unconfigured_guard() {
    use TxLifecycleStatus::*;

    assert!(Prepared.can_transition_to(Simulated));
    assert!(Simulated.can_transition_to(Submitted));
    assert!(Submitted.can_transition_to(Confirmed));
    assert!(Submitted.can_transition_to(TimedOut));
    assert!(TimedOut.can_transition_to(Confirmed));
    assert!(Failed.can_transition_to(Prepared));
    assert!(!Confirmed.can_transition_to(Submitted));
    assert!(!Prepared.can_transition_to(Confirmed));

    let business_id = Uuid::new_v4();
    let plan_id = Uuid::new_v4();
    let k1 = derive_idempotency_key(
        business_id,
        plan_id,
        SorobanOperation::TriggerSuccession,
        "attempt-1",
    );
    let k2 = derive_idempotency_key(
        business_id,
        plan_id,
        SorobanOperation::TriggerSuccession,
        "attempt-1",
    );
    let k3 = derive_idempotency_key(
        business_id,
        plan_id,
        SorobanOperation::CancelPlan,
        "attempt-1",
    );
    assert_eq!(k1, k2);
    assert_ne!(k1, k3);
    assert!(k1.starts_with("bs-tx-"));

    let adapter = StellarSorobanAdapter::new(StellarSubmitClient::new(
        "https://horizon-testnet.stellar.org".to_string(),
    ));
    assert!(!adapter.is_configured());
    let req = SorobanInvocationRequest {
        business_id,
        plan_id,
        on_chain_plan_id: Some(42),
        operation: SorobanOperation::TriggerSuccession,
        idempotency_key: k1,
        payload: json!({}),
    };
    assert!(matches!(
        adapter.prepare_invocation(&req),
        Err(SorobanBoundaryError::NotConfigured)
    ));
}

#[test]
fn outbox_retry_policy_uses_bounded_exponential_backoff() {
    let policy = RetryPolicy {
        max_attempts: 4,
        initial_backoff: Duration::from_secs(2),
        max_backoff: Duration::from_secs(10),
    };

    assert_eq!(policy.backoff_for(1), Duration::from_secs(2));
    assert_eq!(policy.backoff_for(2), Duration::from_secs(4));
    assert_eq!(policy.backoff_for(3), Duration::from_secs(8));
    assert_eq!(policy.backoff_for(4), Duration::from_secs(10));
    assert!(policy.should_retry(1));
    assert!(policy.should_retry(3));
    assert!(!policy.should_retry(4));

    let event = DomainEvent::new(
        Uuid::new_v4(),
        "business_succession_plan",
        Uuid::new_v4(),
        DomainEventType::PlanSubmitted,
        "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
        json!({ "status": "submitted" }),
    )
    .with_idempotency_key("key-123");
    assert_eq!(event.event_type.as_str(), "succession.plan_submitted");
    assert_eq!(event.idempotency_key.as_deref(), Some("key-123"));
}
