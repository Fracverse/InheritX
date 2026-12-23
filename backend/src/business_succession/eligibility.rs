//! Asset Eligibility Validation Service (Issue #1343).
//!
//! Determines whether a registered asset can be included in a succession plan
//! by performing comprehensive server-side validation checks:
//!
//! 1. **Ownership Association:** Asset must belong to the business
//! 2. **Verification Status:** Asset must be verified or pending (not rejected/unverified)
//! 3. **Plan Assignments:** Asset cannot be assigned to active plans
//! 4. **Asset Availability:** Asset must not be soft-deleted (removed_at IS NULL)
//! 5. **Supported Categories:** Asset category must be in allowed list
//! 6. **Transfer Restrictions:** Contractual/legal restrictions must permit transfer
//!
//! All checks are performed server-side and enforced before plan activation.

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

/// Supported asset categories that can be included in succession plans.
/// Mirrors ASSET_CATEGORIES in frontend but enforced server-side.
pub const SUPPORTED_ASSET_CATEGORIES: &[&str] = &[
    "company_shares",
    "funds",
    "digital_assets",
    "equipment",
    "property",
    "intellectual_property",
];

/// Transfer restrictions that make an asset ineligible for succession plans.
pub const BLOCKING_TRANSFER_RESTRICTIONS: &[&str] = &[
    "non_transferable",
    "transfer_prohibited",
    "regulatory_hold",
    "court_order",
    "bankruptcy_proceedings",
];

#[derive(Debug, Error)]
pub enum EligibilityError {
    #[error("asset not found or does not belong to this business")]
    AssetNotFound,
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Result of asset eligibility check.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetEligibility {
    pub asset_id: Uuid,
    pub business_id: Uuid,
    pub is_eligible: bool,
    pub reasons: Vec<IneligibilityReason>,
    /// Detailed check results for transparency.
    pub checks: EligibilityChecks,
}

impl AssetEligibility {
    /// Returns the primary (most critical) ineligibility reason, if any.
    pub fn primary_reason(&self) -> Option<&IneligibilityReason> {
        self.reasons.first()
    }

    /// Returns all ineligibility reasons as human-readable strings.
    pub fn reason_messages(&self) -> Vec<String> {
        self.reasons.iter().map(|r| r.message()).collect()
    }
}

/// Specific reasons why an asset is ineligible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IneligibilityReason {
    /// Asset does not belong to the requesting business.
    WrongBusiness,
    /// Asset has been soft-deleted.
    AssetRemoved,
    /// Asset verification status is 'rejected'.
    VerificationRejected,
    /// Asset verification status is 'unverified' (must at least be 'pending').
    VerificationRequired,
    /// Asset is already assigned to an active/in-progress plan.
    AlreadyAssigned { plan_id: Uuid, plan_status: String },
    /// Asset category is not in the supported list.
    UnsupportedCategory { category: String },
    /// Asset has transfer restrictions that block succession.
    TransferRestricted { restrictions: Vec<String> },
}

impl IneligibilityReason {
    pub fn message(&self) -> String {
        match self {
            Self::WrongBusiness => "Asset does not belong to this business".to_string(),
            Self::AssetRemoved => "Asset has been removed and cannot be assigned".to_string(),
            Self::VerificationRejected => {
                "Asset verification was rejected; evidence must be resubmitted".to_string()
            }
            Self::VerificationRequired => {
                "Asset must be verified or pending verification before assignment".to_string()
            }
            Self::AlreadyAssigned {
                plan_id,
                plan_status,
            } => {
                format!(
                    "Asset is already assigned to plan {} with status '{}'",
                    plan_id, plan_status
                )
            }
            Self::UnsupportedCategory { category } => {
                format!(
                    "Asset category '{}' is not supported for succession plans",
                    category
                )
            }
            Self::TransferRestricted { restrictions } => {
                format!(
                    "Asset has transfer restrictions that prevent succession: {}",
                    restrictions.join(", ")
                )
            }
        }
    }
}

/// Detailed results of each eligibility check.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EligibilityChecks {
    pub ownership_check: CheckResult,
    pub availability_check: CheckResult,
    pub verification_check: CheckResult,
    pub plan_assignment_check: CheckResult,
    pub category_check: CheckResult,
    pub transfer_restrictions_check: CheckResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

impl CheckResult {
    pub fn pass() -> Self {
        Self {
            passed: true,
            details: None,
        }
    }

    pub fn fail(details: impl Into<String>) -> Self {
        Self {
            passed: false,
            details: Some(details.into()),
        }
    }
}

/// Asset eligibility validation service.
#[derive(Clone)]
pub struct AssetEligibilityService {
    pool: PgPool,
}

impl AssetEligibilityService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Checks if a single asset is eligible for inclusion in a succession plan.
    ///
    /// Performs all 6 validation checks and returns detailed eligibility result.
    pub async fn check_asset_eligibility(
        &self,
        business_id: Uuid,
        asset_id: Uuid,
    ) -> Result<AssetEligibility, EligibilityError> {
        // Fetch asset with plan assignments
        let asset = sqlx::query!(
            r#"
            SELECT 
                ba.id, ba.business_id, ba.name, ba.category,
                ba.verification_status, ba.transfer_restrictions,
                ba.removed_at,
                COALESCE(
                    json_agg(
                        json_build_object(
                            'plan_id', bsp.id,
                            'plan_status', bsp.status
                        )
                    ) FILTER (WHERE bap.plan_id IS NOT NULL),
                    '[]'::json
                ) as plan_assignments
            FROM business_assets ba
            LEFT JOIN business_asset_plans bap ON ba.id = bap.asset_id
            LEFT JOIN business_succession_plans bsp ON bap.plan_id = bsp.id
            WHERE ba.id = $1 AND ba.business_id = $2
            GROUP BY ba.id
            "#,
            asset_id,
            business_id
        )
        .fetch_optional(&self.pool)
        .await?
        .ok_or(EligibilityError::AssetNotFound)?;

        let mut reasons = Vec::new();

        // 1. Ownership Association Check (already enforced by query)
        let ownership_check = CheckResult::pass();

        // 2. Availability Check
        let availability_check = if asset.removed_at.is_some() {
            reasons.push(IneligibilityReason::AssetRemoved);
            CheckResult::fail("Asset has been soft-deleted")
        } else {
            CheckResult::pass()
        };

        // 3. Verification Status Check
        let verification_check = match asset.verification_status.as_str() {
            "rejected" => {
                reasons.push(IneligibilityReason::VerificationRejected);
                CheckResult::fail("Verification status is 'rejected'")
            }
            "unverified" => {
                reasons.push(IneligibilityReason::VerificationRequired);
                CheckResult::fail("Verification status is 'unverified'")
            }
            "pending" | "verified" => CheckResult::pass(),
            other => CheckResult::fail(format!("Unknown verification status: {}", other)),
        };

        // 4. Plan Assignment Check
        let plan_assignments: Vec<serde_json::Value> =
            serde_json::from_value(asset.plan_assignments.clone()).unwrap_or_default();

        let active_assignments: Vec<_> = plan_assignments
            .iter()
            .filter(|p| {
                // Plans that block assignment: not in terminal states
                let status = p["plan_status"].as_str().unwrap_or("");
                !matches!(status, "completed" | "cancelled" | "failed")
            })
            .collect();

        let plan_assignment_check = if !active_assignments.is_empty() {
            for assignment in &active_assignments {
                if let (Some(plan_id), Some(status)) = (
                    assignment["plan_id"].as_str(),
                    assignment["plan_status"].as_str(),
                ) {
                    if let Ok(plan_uuid) = Uuid::parse_str(plan_id) {
                        reasons.push(IneligibilityReason::AlreadyAssigned {
                            plan_id: plan_uuid,
                            plan_status: status.to_string(),
                        });
                    }
                }
            }
            CheckResult::fail(format!(
                "Asset is assigned to {} active plan(s)",
                active_assignments.len()
            ))
        } else {
            CheckResult::pass()
        };

        // 5. Supported Category Check
        let category_check = if SUPPORTED_ASSET_CATEGORIES.contains(&asset.category.as_str()) {
            CheckResult::pass()
        } else {
            reasons.push(IneligibilityReason::UnsupportedCategory {
                category: asset.category.clone(),
            });
            CheckResult::fail(format!(
                "Category '{}' not in supported list",
                asset.category
            ))
        };

        // 6. Transfer Restrictions Check
        let blocking_restrictions: Vec<String> = asset
            .transfer_restrictions
            .iter()
            .filter(|r| BLOCKING_TRANSFER_RESTRICTIONS.contains(&r.as_str()))
            .cloned()
            .collect();

        let transfer_restrictions_check = if blocking_restrictions.is_empty() {
            CheckResult::pass()
        } else {
            reasons.push(IneligibilityReason::TransferRestricted {
                restrictions: blocking_restrictions.clone(),
            });
            CheckResult::fail(format!(
                "Blocking restrictions: {}",
                blocking_restrictions.join(", ")
            ))
        };

        let is_eligible = reasons.is_empty();

        Ok(AssetEligibility {
            asset_id,
            business_id,
            is_eligible,
            reasons,
            checks: EligibilityChecks {
                ownership_check,
                availability_check,
                verification_check,
                plan_assignment_check,
                category_check,
                transfer_restrictions_check,
            },
        })
    }

    /// Checks eligibility for multiple assets in a single batch query.
    /// Returns map of asset_id -> eligibility result.
    pub async fn check_multiple_assets(
        &self,
        business_id: Uuid,
        asset_ids: &[Uuid],
    ) -> Result<Vec<AssetEligibility>, EligibilityError> {
        let mut results = Vec::with_capacity(asset_ids.len());

        for asset_id in asset_ids {
            match self.check_asset_eligibility(business_id, *asset_id).await {
                Ok(eligibility) => results.push(eligibility),
                Err(EligibilityError::AssetNotFound) => {
                    // Skip assets not found (may have been deleted)
                    continue;
                }
                Err(e) => return Err(e),
            }
        }

        Ok(results)
    }

    /// Revalidates asset eligibility before plan activation.
    /// Returns list of assets that are NOW ineligible (eligibility may have changed).
    pub async fn revalidate_plan_assets(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
    ) -> Result<Vec<AssetEligibility>, EligibilityError> {
        // Fetch all assets assigned to this plan
        let asset_ids: Vec<Uuid> = sqlx::query_scalar!(
            r#"
            SELECT asset_id
            FROM business_asset_plans
            WHERE plan_id = $1
            "#,
            plan_id
        )
        .fetch_all(&self.pool)
        .await?;

        // Check eligibility for each asset
        let eligibilities = self.check_multiple_assets(business_id, &asset_ids).await?;

        // Return only ineligible assets
        Ok(eligibilities
            .into_iter()
            .filter(|e| !e.is_eligible)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_supported_categories() {
        assert!(SUPPORTED_ASSET_CATEGORIES.contains(&"company_shares"));
        assert!(SUPPORTED_ASSET_CATEGORIES.contains(&"digital_assets"));
        assert!(!SUPPORTED_ASSET_CATEGORIES.contains(&"unsupported"));
    }

    #[test]
    fn test_blocking_restrictions() {
        assert!(BLOCKING_TRANSFER_RESTRICTIONS.contains(&"non_transferable"));
        assert!(BLOCKING_TRANSFER_RESTRICTIONS.contains(&"court_order"));
        assert!(!BLOCKING_TRANSFER_RESTRICTIONS.contains(&"tax_lien"));
    }

    #[test]
    fn test_ineligibility_reason_messages() {
        let reason = IneligibilityReason::VerificationRejected;
        assert!(reason.message().contains("rejected"));

        let reason = IneligibilityReason::UnsupportedCategory {
            category: "test".to_string(),
        };
        assert!(reason.message().contains("test"));
    }

    #[test]
    fn test_check_result_pass() {
        let result = CheckResult::pass();
        assert!(result.passed);
        assert!(result.details.is_none());
    }

    #[test]
    fn test_check_result_fail() {
        let result = CheckResult::fail("Test failure");
        assert!(!result.passed);
        assert_eq!(result.details.as_deref(), Some("Test failure"));
    }

    #[test]
    fn test_asset_eligibility_primary_reason() {
        let eligibility = AssetEligibility {
            asset_id: Uuid::new_v4(),
            business_id: Uuid::new_v4(),
            is_eligible: false,
            reasons: vec![
                IneligibilityReason::VerificationRejected,
                IneligibilityReason::AssetRemoved,
            ],
            checks: EligibilityChecks {
                ownership_check: CheckResult::pass(),
                availability_check: CheckResult::fail("removed"),
                verification_check: CheckResult::fail("rejected"),
                plan_assignment_check: CheckResult::pass(),
                category_check: CheckResult::pass(),
                transfer_restrictions_check: CheckResult::pass(),
            },
        };

        assert_eq!(
            eligibility.primary_reason(),
            Some(&IneligibilityReason::VerificationRejected)
        );
        assert_eq!(eligibility.reason_messages().len(), 2);
    }
}
