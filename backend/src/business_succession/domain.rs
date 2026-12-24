//! Core domain model and deterministic state machines for Business Succession.
//!
//! All domain invariants — successor allocation totals (10,000 bps = 100%),
//! quorum evaluation, and legal state transitions — are enforced here so HTTP
//! handlers, background workers, and Soroban adapters share a single source of
//! truth.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use thiserror::Error;
use uuid::Uuid;

/// Total allocation across all successors in basis points (100.00%).
pub const TOTAL_ALLOCATION_BPS: u32 = 10_000;

/// Maximum number of successors allowed on a single business succession plan.
pub const MAX_SUCCESSORS_PER_PLAN: usize = 50;

/// Maximum number of required approvals on a business succession plan.
pub const MAX_REQUIRED_APPROVALS: u32 = 10;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DomainError {
    #[error("invalid state transition from '{from}' to '{to}'")]
    InvalidTransition { from: String, to: String },
    #[error("invalid successor configuration: {0}")]
    InvalidSuccessors(String),
    #[error("invalid approval threshold: {0}")]
    InvalidThreshold(String),
    #[error("invalid status value: '{0}'")]
    UnknownStatus(String),
}

// ── Business Profile Lifecycle ───────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum BusinessProfileStatus {
    Draft,
    Pending,
    Verified,
    Rejected,
}

impl BusinessProfileStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Pending => "pending",
            Self::Verified => "verified",
            Self::Rejected => "rejected",
        }
    }

    pub fn allowed_transitions(self) -> &'static [BusinessProfileStatus] {
        use BusinessProfileStatus::*;
        match self {
            Draft => &[Pending],
            Pending => &[Verified, Rejected, Draft],
            Verified => &[Pending], // re-verification when legal registration changes
            Rejected => &[Draft, Pending],
        }
    }

    pub fn can_transition_to(self, target: Self) -> bool {
        self.allowed_transitions().contains(&target)
    }

    pub fn transition(self, target: Self) -> Result<Self, DomainError> {
        if self.can_transition_to(target) {
            Ok(target)
        } else {
            Err(DomainError::InvalidTransition {
                from: self.as_str().to_string(),
                to: target.as_str().to_string(),
            })
        }
    }
}

impl fmt::Display for BusinessProfileStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ── Asset Classification & Verification ──────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum AssetLedgerType {
    OnChain,
    OffChain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum AssetVerificationStatus {
    Unverified,
    Pending,
    Verified,
    Rejected,
}

impl AssetVerificationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::Pending => "pending",
            Self::Verified => "verified",
            Self::Rejected => "rejected",
        }
    }

    pub fn allowed_transitions(self) -> &'static [AssetVerificationStatus] {
        use AssetVerificationStatus::*;
        match self {
            Unverified => &[Pending],
            Pending => &[Verified, Rejected],
            Verified => &[Pending], // re-verification upon valuation/title update
            Rejected => &[Pending],
        }
    }

    pub fn can_transition_to(self, target: Self) -> bool {
        self.allowed_transitions().contains(&target)
    }
}

// ── Succession Plan Lifecycle ────────────────────────────────────────────────

/// End-to-end lifecycle of a Business Succession plan.
///
/// Off-chain configuration and multi-party approval happen in `Draft`,
/// `Submitted`, and `PendingApproval`. Once `Active`, execution transitions
/// mirror InheritX's crash-safe on-chain trigger and payout flow
/// (`Triggering` -> `Triggered` -> `Executing` -> `Completed` / `Failed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum SuccessionPlanStatus {
    Draft,
    Submitted,
    PendingApproval,
    Active,
    Paused,
    Triggering,
    Triggered,
    Executing,
    Completed,
    Failed,
    Cancelled,
}

impl SuccessionPlanStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Submitted => "submitted",
            Self::PendingApproval => "pending_approval",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Triggering => "triggering",
            Self::Triggered => "triggered",
            Self::Executing => "executing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "draft" => Ok(Self::Draft),
            "submitted" => Ok(Self::Submitted),
            "pending_approval" => Ok(Self::PendingApproval),
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "triggering" => Ok(Self::Triggering),
            "triggered" => Ok(Self::Triggered),
            "executing" => Ok(Self::Executing),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(DomainError::UnknownStatus(other.to_string())),
        }
    }

    pub fn allowed_transitions(self) -> &'static [SuccessionPlanStatus] {
        use SuccessionPlanStatus::*;
        match self {
            Draft => &[Submitted, Cancelled],
            Submitted => &[PendingApproval, Active, Draft, Cancelled],
            PendingApproval => &[Active, Draft, Cancelled],
            Active => &[Paused, Triggering, Cancelled],
            Paused => &[Active, Cancelled],
            Triggering => &[Triggered, Failed],
            Triggered => &[Executing, Failed],
            Executing => &[Completed, Failed],
            Failed => &[Triggering, Executing, Cancelled],
            Completed => &[],
            Cancelled => &[],
        }
    }

    pub fn can_transition_to(self, target: Self) -> bool {
        self.allowed_transitions().contains(&target)
    }

    pub fn transition(self, target: Self) -> Result<Self, DomainError> {
        if self.can_transition_to(target) {
            Ok(target)
        } else {
            Err(DomainError::InvalidTransition {
                from: self.as_str().to_string(),
                to: target.as_str().to_string(),
            })
        }
    }

    /// Whether the plan is in a terminal state where no further changes are permitted.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }

    /// Whether assets linked to a plan in this status are blocked from removal.
    pub fn blocks_asset_removal(self) -> bool {
        !matches!(self, Self::Completed | Self::Cancelled)
    }
}

impl fmt::Display for SuccessionPlanStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ── Trigger Conditions & Approvals ───────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerCondition {
    Inactivity,
    OwnerDeath,
    EmergencyMultiSig,
    ScheduledDate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum ApproverRole {
    Owner,
    Admin,
    Guardian,
}

impl ApproverRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Guardian => "guardian",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum ApprovalDecision {
    Pending,
    Approved,
    Rejected,
    Expired,
}

impl ApprovalDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalQuorum {
    pub required: u32,
    pub approved: u32,
    pub rejected: u32,
    pub pending: u32,
}

impl ApprovalQuorum {
    pub fn new(required: u32, decisions: &[ApprovalDecision]) -> Result<Self, DomainError> {
        if required == 0 || required > MAX_REQUIRED_APPROVALS {
            return Err(DomainError::InvalidThreshold(format!(
                "required approvals must be between 1 and {MAX_REQUIRED_APPROVALS}"
            )));
        }
        let mut approved = 0u32;
        let mut rejected = 0u32;
        let mut pending = 0u32;
        for decision in decisions {
            match decision {
                ApprovalDecision::Approved => approved += 1,
                ApprovalDecision::Rejected => rejected += 1,
                ApprovalDecision::Pending => pending += 1,
                ApprovalDecision::Expired => {}
            }
        }
        Ok(Self {
            required,
            approved,
            rejected,
            pending,
        })
    }

    pub fn is_satisfied(&self) -> bool {
        self.approved >= self.required && self.rejected == 0
    }

    pub fn remaining(&self) -> u32 {
        self.required.saturating_sub(self.approved)
    }
}

// ── Successor Value Object & Validation ──────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuccessorAllocation {
    pub name: String,
    pub email: String,
    pub wallet_address: Option<String>,
    /// Share in basis points (`1..=10_000`). All successors in a plan must sum to `10_000`.
    pub allocation_bps: u32,
}

/// Validates a set of successor allocations for a business succession plan.
pub fn validate_successor_allocations(
    successors: &[SuccessorAllocation],
) -> Result<(), DomainError> {
    if successors.is_empty() {
        return Err(DomainError::InvalidSuccessors(
            "at least one successor is required".to_string(),
        ));
    }
    if successors.len() > MAX_SUCCESSORS_PER_PLAN {
        return Err(DomainError::InvalidSuccessors(format!(
            "at most {MAX_SUCCESSORS_PER_PLAN} successors are allowed per plan"
        )));
    }

    let mut seen_emails = HashSet::with_capacity(successors.len());
    let mut total_bps: u32 = 0;

    for successor in successors {
        if successor.name.trim().is_empty() {
            return Err(DomainError::InvalidSuccessors(
                "successor name must not be empty".to_string(),
            ));
        }
        let normalized_email = successor.email.trim().to_ascii_lowercase();
        let mut parts = normalized_email.split('@');
        let valid_email = matches!(
            (parts.next(), parts.next(), parts.next()),
            (Some(local), Some(domain), None)
                if !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
        );
        if !valid_email {
            return Err(DomainError::InvalidSuccessors(format!(
                "invalid successor email '{}'",
                successor.email
            )));
        }
        if !seen_emails.insert(normalized_email) {
            return Err(DomainError::InvalidSuccessors(format!(
                "duplicate successor email '{}'",
                successor.email
            )));
        }
        if successor.allocation_bps == 0 || successor.allocation_bps > TOTAL_ALLOCATION_BPS {
            return Err(DomainError::InvalidSuccessors(format!(
                "allocation_bps for '{}' must be between 1 and {TOTAL_ALLOCATION_BPS}",
                successor.name
            )));
        }
        total_bps = total_bps.saturating_add(successor.allocation_bps);
    }

    if total_bps != TOTAL_ALLOCATION_BPS {
        return Err(DomainError::InvalidSuccessors(format!(
            "successor allocations must sum to {TOTAL_ALLOCATION_BPS} bps (100%), got {total_bps} bps"
        )));
    }

    Ok(())
}

// ── Domain Entities ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct BusinessSuccessionPlan {
    pub id: Uuid,
    pub business_id: Uuid,
    pub owner_wallet: String,
    pub linked_plan_id: Option<Uuid>,
    pub on_chain_plan_id: Option<i64>,
    pub required_approvals: i32,
    pub status: SuccessionPlanStatus,
    pub configuration: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct SuccessorRecord {
    pub id: Uuid,
    pub business_id: Uuid,
    pub plan_id: Uuid,
    pub name: String,
    pub email: String,
    pub wallet_address: Option<String>,
    pub allocation_bps: i32,
    pub kyc_status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ApprovalRecord {
    pub id: Uuid,
    pub business_id: Uuid,
    pub plan_id: Uuid,
    pub request_id: Option<Uuid>,
    pub approver_wallet: String,
    pub approver_role: ApproverRole,
    pub decision: ApprovalDecision,
    pub reason: Option<String>,
    pub signature_digest: Option<String>,
    pub decided_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct BusinessSuccessionGuardian {
    pub id: Uuid,
    pub business_id: Uuid,
    pub plan_id: Uuid,
    pub wallet_address: String,
    pub name: String,
    pub email: String,
    pub phone: Option<String>,
    pub responsibility: String,
    pub invitation_status: String,
    pub invited_at: DateTime<Utc>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ApprovalRequestRecord {
    pub id: Uuid,
    pub business_id: Uuid,
    pub plan_id: Uuid,
    pub created_by: String,
    pub required_approvals: i32,
    pub status: String,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct ProofOfLifeRecord {
    pub id: i64,
    pub business_id: Uuid,
    pub plan_id: Uuid,
    pub linked_plan_id: Uuid,
    pub owner_wallet: String,
    pub event_type: String,
    pub source_last_ping: i64,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanWithTransitions {
    #[serde(flatten)]
    pub plan: BusinessSuccessionPlan,
    pub allowed_transitions: Vec<SuccessionPlanStatus>,
    pub quorum: ApprovalQuorum,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusinessSuccessionOverview {
    pub business_id: Uuid,
    pub business_name: String,
    pub business_status: String,
    pub active_assets_count: i64,
    pub plans: Vec<BusinessSuccessionPlan>,
    pub pending_approvals_count: i64,
    pub in_flight_transactions_count: i64,
}

// ── Transfer Receipt ─────────────────────────────────────────────────────────

/// Immutable attestation that an asset transfer from business owner to successor
/// was successfully completed. Receipts are generated idempotently when:
/// - On-chain transfers reach `confirmed` status with valid `tx_hash`
/// - Off-chain transfers are manually confirmed with external reference
///
/// Failed, canceled, or incomplete transfers NEVER produce receipts.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct TransferReceipt {
    pub id: Uuid,
    pub business_id: Uuid,
    pub plan_id: Uuid,
    pub successor_id: Uuid,
    pub asset_id: Uuid,
    pub ledger_type: AssetLedgerType,
    pub transaction_id: Option<Uuid>,
    pub transaction_hash: Option<String>,
    pub external_reference: Option<String>,
    pub asset_name: String,
    pub asset_category: String,
    pub transfer_description: String,
    pub successor_name: String,
    pub successor_email: String,
    pub successor_wallet: Option<String>,
    pub allocation_bps: i32,
    pub confirmation_signature: Option<String>,
    pub confirmed_by_wallet: String,
    pub confirmed_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

impl TransferReceipt {
    /// Returns the cryptographic or external proof of transfer completion.
    pub fn proof(&self) -> String {
        match self.ledger_type {
            AssetLedgerType::OnChain => self
                .transaction_hash
                .clone()
                .unwrap_or_else(|| "<missing tx_hash>".to_string()),
            AssetLedgerType::OffChain => self
                .external_reference
                .clone()
                .unwrap_or_else(|| "<missing reference>".to_string()),
        }
    }

    /// Returns true if the receipt has valid cryptographic/external proof.
    pub fn has_valid_proof(&self) -> bool {
        match self.ledger_type {
            AssetLedgerType::OnChain => {
                self.transaction_id.is_some() && self.transaction_hash.is_some()
            }
            AssetLedgerType::OffChain => self.external_reference.is_some(),
        }
    }
}
