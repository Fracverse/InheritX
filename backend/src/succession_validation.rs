use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FieldValidationError {
    pub field: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AllocationValidationResult {
    pub valid: bool,
    pub errors: Vec<FieldValidationError>,
}

#[derive(Debug, Clone)]
pub struct AvailableAsset {
    pub id: Uuid,
    pub name: String,
    pub quantity: Option<i128>,
}

pub fn percentage_to_basis_points(value: &str) -> Option<i32> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let parts: Vec<&str> = value.split('.').collect();
    if parts.len() > 2
        || parts[0].is_empty()
        || parts[1..]
            .iter()
            .any(|part| part.is_empty() || part.len() > 2)
        || !parts
            .iter()
            .all(|part| part.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let whole: i64 = parts[0].parse().ok()?;
    let fraction = match parts.get(1) {
        Some(fraction) => {
            if fraction.len() == 1 {
                fraction.parse::<i32>().ok()?.checked_mul(10)?
            } else {
                fraction.parse::<i32>().ok()?
            }
        }
        None => 0,
    };
    i32::try_from(whole)
        .ok()?
        .checked_mul(100)?
        .checked_add(fraction)
}

pub struct AllocationValidator;

impl AllocationValidator {
    pub fn validate(
        payload: &Value,
        assets: &[AvailableAsset],
        successor_ids: &[Uuid],
    ) -> AllocationValidationResult {
        let mut errors = Vec::new();
        let asset_map: HashMap<Uuid, &AvailableAsset> =
            assets.iter().map(|asset| (asset.id, asset)).collect();
        let successor_set: HashSet<Uuid> = successor_ids.iter().copied().collect();
        let mut percentage_totals: HashMap<Uuid, i64> = HashMap::new();
        let mut quantity_totals: HashMap<Uuid, i128> = HashMap::new();
        let mut seen_pairs = HashSet::new();

        let allocations = payload
            .get("allocations")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        for (index, allocation) in allocations.iter().enumerate() {
            let asset_id = allocation
                .get("assetId")
                .or_else(|| allocation.get("asset_id"))
                .and_then(Value::as_str)
                .and_then(|value| Uuid::parse_str(value).ok());
            let successor_id = allocation
                .get("successorId")
                .or_else(|| allocation.get("successor_id"))
                .and_then(Value::as_str)
                .and_then(|value| Uuid::parse_str(value).ok());

            let Some(asset_id) = asset_id else {
                errors.push(FieldValidationError {
                    field: format!("allocations.{index}.assetId"),
                    message: "This asset is invalid or no longer part of the plan.".into(),
                });
                continue;
            };
            if !asset_map.contains_key(&asset_id) {
                errors.push(FieldValidationError {
                    field: format!("allocations.{index}.assetId"),
                    message: "This asset is no longer part of the plan.".into(),
                });
                continue;
            }
            let Some(successor_id) = successor_id else {
                errors.push(FieldValidationError {
                    field: format!("allocations.{index}.successorId"),
                    message: "Select a successor from this plan.".into(),
                });
                continue;
            };
            if !successor_set.contains(&successor_id) {
                errors.push(FieldValidationError {
                    field: format!("allocations.{index}.successorId"),
                    message: "Select a successor from this plan.".into(),
                });
                continue;
            }
            if !seen_pairs.insert((asset_id, successor_id)) {
                errors.push(FieldValidationError {
                    field: format!("allocations.{index}.successorId"),
                    message: "This successor already has an allocation for this asset.".into(),
                });
                continue;
            }

            if let Some(percentage) = allocation
                .get("percentage")
                .and_then(Value::as_str)
                .or_else(|| allocation.get("percentage").and_then(Value::as_str))
            {
                match percentage_to_basis_points(percentage) {
                    Some(bps) if (1..=10_000).contains(&bps) => {
                        let total = percentage_totals.entry(asset_id).or_insert(0);
                        *total = total.saturating_add(i64::from(bps));
                    }
                    _ => errors.push(FieldValidationError {
                        field: format!("allocations.{index}.percentage"),
                        message: "Enter a percentage greater than 0 and no more than 100.".into(),
                    }),
                }
            } else if let Some(quantity) = allocation
                .get("quantity")
                .and_then(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()))
            {
                if quantity <= 0 {
                    errors.push(FieldValidationError {
                        field: format!("allocations.{index}.quantity"),
                        message: "Quantity must be a positive whole number.".into(),
                    });
                } else {
                    let total = quantity_totals.entry(asset_id).or_insert(0);
                    *total = total.saturating_add(i128::from(quantity));
                }
            } else {
                errors.push(FieldValidationError {
                    field: format!("allocations.{index}.percentage"),
                    message: "Provide a percentage or quantity allocation.".into(),
                });
            }
        }

        for asset in assets {
            if let Some(available) = asset.quantity {
                let allocated = quantity_totals.get(&asset.id).copied().unwrap_or(0);
                if allocated > available {
                    errors.push(FieldValidationError {
                        field: format!("allocationTotals.{}", asset.id),
                        message: format!(
                            "Allocations for {} cannot exceed the available quantity.",
                            asset.name
                        ),
                    });
                }
            } else if percentage_totals.contains_key(&asset.id)
                && percentage_totals.get(&asset.id).copied().unwrap_or(0) != 10_000
            {
                errors.push(FieldValidationError {
                    field: format!("allocationTotals.{}", asset.id),
                    message: format!("Allocations for {} must total exactly 100%.", asset.name),
                });
            }
        }

        for asset in assets {
            let has_row = allocations.iter().any(|row| {
                row.get("assetId")
                    .or_else(|| row.get("asset_id"))
                    .and_then(Value::as_str)
                    .and_then(|value| Uuid::parse_str(value).ok())
                    == Some(asset.id)
            });
            if !has_row {
                errors.push(FieldValidationError {
                    field: format!("allocationTotals.{}", asset.id),
                    message: format!("Allocations for {} are missing.", asset.name),
                });
            }
        }

        AllocationValidationResult {
            valid: errors.is_empty(),
            errors,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TriggerSettingsInput {
    pub conditions: Vec<String>,
    pub inactivity_days: Option<i64>,
    pub trigger_date: Option<String>,
    pub grace_period_days: i64,
    pub guardians: Vec<String>,
    pub guardian_threshold: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TriggerValidationResult {
    pub valid: bool,
    pub errors: Vec<FieldValidationError>,
}

pub struct TriggerConfigService;

impl TriggerConfigService {
    pub fn validate(payload: &Value, contract_supports_scheduled: bool) -> TriggerValidationResult {
        let mut errors = Vec::new();
        let settings = payload
            .get("triggerSettings")
            .or_else(|| payload.get("trigger"))
            .unwrap_or(payload);
        let conditions = settings
            .get("conditions")
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        if conditions.is_empty() {
            errors.push(FieldValidationError {
                field: "triggerSettings.conditions".into(),
                message: "Select at least one succession condition.".into(),
            });
        }
        for condition in &conditions {
            if !matches!(*condition, "inactivity" | "time" | "manual") {
                errors.push(FieldValidationError {
                    field: "triggerSettings.conditions".into(),
                    message: format!("Unsupported trigger type: {condition}."),
                });
            }
            if *condition == "time" && !contract_supports_scheduled {
                errors.push(FieldValidationError {
                    field: "triggerSettings.conditions".into(),
                    message: "The contract does not support scheduled triggers.".into(),
                });
            }
        }
        if conditions
            .iter()
            .any(|condition| *condition == "inactivity")
        {
            let inactivity = settings
                .get("inactivityDays")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if !(1..=3650).contains(&inactivity) {
                errors.push(FieldValidationError {
                    field: "triggerSettings.inactivityDays".into(),
                    message: "Inactivity period must be between 1 and 3650 days.".into(),
                });
            }
        }
        let grace = settings
            .get("gracePeriodDays")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if !(1..=365).contains(&grace) {
            errors.push(FieldValidationError {
                field: "triggerSettings.gracePeriodDays".into(),
                message: "Grace period must be between 1 and 365 days.".into(),
            });
        }
        if conditions.iter().any(|condition| *condition == "time") {
            let date = settings
                .get("triggerDate")
                .and_then(Value::as_str)
                .unwrap_or("");
            let parsed = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok();
            if parsed.map_or(true, |value| value <= chrono::Utc::now().date_naive()) {
                errors.push(FieldValidationError {
                    field: "triggerSettings.triggerDate".into(),
                    message: "Succession date must be a valid future date.".into(),
                });
            }
        }
        let guardians = settings
            .get("guardians")
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        if guardians.len() > 5 {
            errors.push(FieldValidationError {
                field: "triggerSettings.guardians".into(),
                message: "A plan can have at most 5 guardians.".into(),
            });
        }
        if !guardians.is_empty() {
            let threshold = settings
                .get("guardianThreshold")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if !(1..=guardians.len() as i64).contains(&threshold) {
                errors.push(FieldValidationError {
                    field: "triggerSettings.guardianThreshold".into(),
                    message: "Required guardian confirmations must be within the guardian count."
                        .into(),
                });
            }
        }
        TriggerValidationResult {
            valid: errors.is_empty(),
            errors,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn percentage_allocations_convert_to_exact_basis_points() {
        assert_eq!(percentage_to_basis_points("50"), Some(5000));
        assert_eq!(percentage_to_basis_points("33.33"), Some(3333));
        assert_eq!(percentage_to_basis_points("33.333"), None);
        assert_eq!(percentage_to_basis_points(""), None);
    }

    #[test]
    fn allocations_require_exact_percentage_totals_and_valid_successors() {
        let asset_id = Uuid::new_v4();
        let successor = Uuid::new_v4();
        let result = AllocationValidator::validate(
            &json!({"allocations": [
                {"assetId": asset_id.to_string(), "successorId": successor.to_string(), "percentage": "40"},
                {"assetId": asset_id.to_string(), "successorId": successor.to_string(), "percentage": "60"}
            ]}),
            &[AvailableAsset {
                id: asset_id,
                name: "Factory".into(),
                quantity: None,
            }],
            &[successor],
        );
        assert!(!result.valid);
        assert!(result
            .errors
            .iter()
            .any(|error| error.field.ends_with(".successorId")));
    }

    #[test]
    fn quantity_allocations_reject_overallocation() {
        let asset_id = Uuid::new_v4();
        let successor = Uuid::new_v4();
        let result = AllocationValidator::validate(
            &json!({"allocations": [
                {"assetId": asset_id.to_string(), "successorId": successor.to_string(), "quantity": 11}
            ]}),
            &[AvailableAsset {
                id: asset_id,
                name: "Shares".into(),
                quantity: Some(10),
            }],
            &[successor],
        );
        assert!(!result.valid);
        assert!(result
            .errors
            .iter()
            .any(|error| error.message.contains("cannot exceed")));
    }

    #[test]
    fn trigger_validation_rejects_unknown_types_and_invalid_durations() {
        let result = TriggerConfigService::validate(
            &json!({"triggerSettings": {
                "conditions": ["oracle"],
                "inactivityDays": 0,
                "gracePeriodDays": 0,
                "guardians": [],
                "guardianThreshold": 0
            }}),
            true,
        );
        assert!(!result.valid);
        assert!(result
            .errors
            .iter()
            .any(|error| error.field.contains("conditions")));
        assert!(result
            .errors
            .iter()
            .any(|error| error.field.contains("grace")));
    }
}
