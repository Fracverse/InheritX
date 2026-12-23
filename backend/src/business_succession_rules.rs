//! Server-side rules for business succession allocations (issue #1308) and
//! conditions (issue #1309), and editing allocations before activation.
//!
//! The wizard applies the same rules for early feedback, but a plan is only
//! stored if it passes here. Mirrors
//! `frontend/app/lib/validation/successionPlan.ts`.

use crate::api::AppState;
use crate::auth::UserContext;
use crate::business_access::{caller_wallet, AccessError, Role};
use crate::business_verification::require_verified_ownership;
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use uuid::Uuid;

const MAX_INACTIVITY_DAYS: u64 = 3650;
/// The contract's MIN_GRACE_PERIOD_SECONDS and MAX_GRACE_PERIOD_SECONDS.
const GRACE_PERIOD_DAYS: std::ops::RangeInclusive<u64> = 7..=1825;
const GUARDIANS: std::ops::RangeInclusive<u64> = 1..=5;

/// A plan asset as the rules need it. `quantity` is `None` when the asset is
/// not held in units, which rules out quantity allocations.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct PlanAsset {
    pub id: String,
    pub name: String,
    pub quantity: Option<String>,
}

// ── Conditions ────────────────────────────────────────────────────────────────

/// Only conditions the inheritance contract can evaluate, or the owner can
/// start, are accepted. Settings of another condition are refused rather than
/// ignored, so a stored plan never contradicts itself.
fn check_conditions(plan: &Value, today: NaiveDate) -> Result<(), String> {
    let condition = plan.get("condition").and_then(Value::as_str);
    let is_set = |key: &str| {
        plan.get(key)
            .is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
    };
    let Some(condition @ ("inactivity" | "scheduled" | "manual")) = condition else {
        return Err("Select a supported succession condition.".into());
    };

    if condition == "inactivity" {
        if !plan
            .get("inactivityDays")
            .and_then(Value::as_u64)
            .is_some_and(|days| (1..=MAX_INACTIVITY_DAYS).contains(&days))
        {
            return Err(format!(
                "The inactivity period must be between 1 and {MAX_INACTIVITY_DAYS} days."
            ));
        }
    } else if is_set("inactivityDays") {
        return Err("An inactivity period only applies to the inactivity condition.".into());
    }

    if condition == "scheduled" {
        let date = plan
            .get("scheduledDate")
            .and_then(Value::as_str)
            .and_then(|value| NaiveDate::parse_from_str(value, "%Y-%m-%d").ok());
        if !date.is_some_and(|date| date > today) {
            return Err("The succession date must be a valid date in the future.".into());
        }
    } else if is_set("scheduledDate") {
        return Err("A succession date only applies to the scheduled condition.".into());
    }

    if !plan
        .get("gracePeriodDays")
        .and_then(Value::as_u64)
        .is_some_and(|days| GRACE_PERIOD_DAYS.contains(&days))
    {
        return Err(format!(
            "The grace period must be between {} and {} days.",
            GRACE_PERIOD_DAYS.start(),
            GRACE_PERIOD_DAYS.end()
        ));
    }
    if !plan
        .get("guardianCount")
        .and_then(Value::as_u64)
        .is_some_and(|count| GUARDIANS.contains(&count))
    {
        return Err("Between 1 and 5 guardian confirmations are required.".into());
    }
    Ok(())
}

// ── Allocations ───────────────────────────────────────────────────────────────

/// What `amounts` are keyed by: the successor's id, or its email for plans
/// written without ids.
fn successor_key(successor: &Value) -> Option<String> {
    let text = |key: &str| {
        successor
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    text("id")
        .map(str::to_string)
        .or_else(|| text("email").map(str::to_lowercase))
}

/// Exact decimal from the JSON text of a number, so 33.33 is not compared as
/// a binary float. Exponents, signs and strings are refused.
fn amount(value: &Value, max_scale: u32) -> Option<Decimal> {
    if !value.is_number() {
        return None;
    }
    Decimal::from_str(&value.to_string())
        .ok()
        .map(|amount| amount.normalize())
        .filter(|amount| !amount.is_sign_negative() || amount.is_zero())
        .filter(|amount| amount.scale() <= max_scale)
}

/// Every asset in the plan must be allocated. An asset without its own entry in
/// `assetAllocations` uses the successors' default percentages.
fn check_allocations(plan: &Value, assets: &[PlanAsset]) -> Result<(), String> {
    let successors = plan
        .get("successors")
        .and_then(Value::as_array)
        .filter(|successors| !successors.is_empty())
        .ok_or("Add at least one successor.")?;
    let mut keys = HashSet::new();
    let mut default_total = 0;
    for successor in successors {
        let key = successor_key(successor).ok_or("Every successor needs an email address.")?;
        if !keys.insert(key) {
            return Err("Each successor can appear only once.".into());
        }
        default_total += successor
            .get("allocation")
            .and_then(Value::as_i64)
            .filter(|share| (1..=100).contains(share))
            .ok_or("Default percentages must be whole numbers from 1 to 100.")?;
    }
    if default_total != 100 {
        return Err(format!(
            "Default percentages must total 100% (currently {default_total}%)."
        ));
    }

    let empty = serde_json::Map::new();
    let configured = match plan.get("assetAllocations") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(configured)) => configured,
        Some(_) => return Err("Asset allocations are malformed.".into()),
    };
    if configured
        .keys()
        .any(|id| !assets.iter().any(|asset| asset.id == *id))
    {
        return Err("An allocation refers to an asset that is not in this plan.".into());
    }

    for asset in assets {
        let Some(config) = configured.get(&asset.id) else {
            continue;
        };
        let name = &asset.name;
        let mode = config.get("mode").and_then(Value::as_str);
        let scale = if mode == Some("quantity") { 7 } else { 2 };
        let amounts = config
            .get("amounts")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("{name}: assign at least one successor."))?;
        let mut total = Decimal::ZERO;
        for (key, value) in amounts {
            if !keys.contains(key) {
                return Err(format!(
                    "{name}: an allocation refers to someone who is not a successor in this plan."
                ));
            }
            let share = amount(value, scale).ok_or_else(|| {
                format!("{name}: amounts must be positive with up to {scale} decimal places.")
            })?;
            total = total
                .checked_add(share)
                .ok_or_else(|| format!("{name}: the allocated amount is too large."))?;
        }
        match mode {
            Some("percentage") => {
                if total != Decimal::ONE_HUNDRED {
                    return Err(format!(
                        "{name}: percentages must total 100% (currently {}%).",
                        total.normalize()
                    ));
                }
            }
            Some("quantity") => {
                let available = asset
                    .quantity
                    .as_deref()
                    .and_then(|quantity| Decimal::from_str(quantity).ok())
                    .filter(|quantity| *quantity > Decimal::ZERO)
                    .ok_or_else(|| {
                        format!("{name}: this asset is not held in units, so use percentages.")
                    })?;
                if total.is_zero() {
                    return Err(format!("{name}: assign at least one successor."));
                }
                if total > available {
                    return Err(format!(
                        "{name}: {} units are allocated but only {} are available.",
                        total.normalize(),
                        available.normalize()
                    ));
                }
            }
            _ => return Err(format!("{name}: choose percentage or quantity allocation.")),
        }
    }
    Ok(())
}

/// Live assets of the business among `ids`, in the order given. The quantity is
/// read through `to_jsonb` because the column is added by a separate change;
/// until then every asset reads as not held in units.
async fn load_assets(
    pool: &sqlx::PgPool,
    business_id: Uuid,
    ids: &[String],
) -> Result<Vec<PlanAsset>, sqlx::Error> {
    let rows = sqlx::query_as::<_, PlanAsset>(
        "SELECT a.id::text AS id, a.name, to_jsonb(a)->>'quantity' AS quantity \
         FROM business_assets a \
         WHERE a.business_id = $1 AND a.removed_at IS NULL AND a.id::text = ANY($2)",
    )
    .bind(business_id)
    .bind(ids)
    .fetch_all(pool)
    .await?;
    let mut by_id: HashMap<String, PlanAsset> =
        rows.into_iter().map(|row| (row.id.clone(), row)).collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

fn asset_ids(plan: &Value) -> Vec<String> {
    plan.get("assets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_lowercase)
        .collect()
}

fn unprocessable(message: impl Into<String>) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "error": message.into() })),
    )
        .into_response()
}

/// Why this plan cannot be submitted, or `None` if it may be: ownership is not
/// verified, or its allocations or conditions break the rules.
pub async fn submission_rejection(
    pool: &sqlx::PgPool,
    business_id: Uuid,
    plan: &Value,
) -> Option<Response> {
    if let Err(error) = require_verified_ownership(pool, business_id).await {
        return Some(error.into_response());
    }
    let ids = asset_ids(plan);
    if ids.is_empty() {
        return Some(unprocessable("Select at least one asset."));
    }
    let assets = match load_assets(pool, business_id, &ids).await {
        Ok(assets) => assets,
        Err(error) => return Some(AccessError::from(error).into_response()),
    };
    if assets.len() != ids.len() {
        return Some(unprocessable(
            "A selected asset is repeated or no longer belongs to this business.",
        ));
    }
    check_allocations(plan, &assets)
        .and_then(|()| check_conditions(plan, Utc::now().date_naive()))
        .err()
        .map(unprocessable)
}

// ── Editing allocations before activation ─────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllocationUpdate {
    /// Default percentage per successor, keyed like `amounts`.
    pub default_allocations: HashMap<String, i64>,
    pub asset_allocations: Value,
}

async fn load_plan(
    conn: &mut sqlx::PgConnection,
    business_id: Uuid,
    plan_id: Uuid,
    wallet: &str,
) -> Result<(String, Value), AccessError> {
    // Locked so an activation cannot slip in between the check and the write.
    sqlx::query_as::<_, (String, Value)>(
        "SELECT p.status, p.configuration FROM business_succession_plans p \
         JOIN business_collaborators c ON c.business_id = p.business_id \
         WHERE p.id = $1 AND p.business_id = $2 AND c.wallet_address = $3 \
           AND c.role = $4 AND c.status = 'active' \
         FOR UPDATE OF p",
    )
    .bind(plan_id)
    .bind(business_id)
    .bind(wallet)
    .bind(Role::Owner)
    .fetch_optional(conn)
    .await?
    .ok_or(AccessError::Rejected(
        StatusCode::NOT_FOUND,
        "Succession plan not found",
    ))
}

fn allocations_view(status: &str, plan: &Value, assets: Vec<PlanAsset>) -> Response {
    let successors: Vec<Value> = plan
        .get("successors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|successor| {
            let mut successor = successor.clone();
            if let Some(key) = successor_key(&successor) {
                successor["id"] = json!(key);
            }
            successor
        })
        .collect();
    Json(json!({ "status": "ok", "data": {
        "plan_status": status,
        "can_edit": status == "submitted",
        "assets": assets,
        "successors": successors,
        "assetAllocations": plan.get("assetAllocations").cloned().unwrap_or(json!({})),
    }}))
    .into_response()
}

/// GET /api/businesses/{business_id}/succession-plans/{plan_id}/allocations
pub async fn get_allocations(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let mut tx = state.db_pool.begin().await?;
    let (status, plan) = load_plan(&mut tx, business_id, plan_id, &wallet).await?;
    tx.commit().await?;
    let assets = load_assets(&state.db_pool, business_id, &asset_ids(&plan)).await?;
    Ok(allocations_view(&status, &plan, assets))
}

/// PUT /api/businesses/{business_id}/succession-plans/{plan_id}/allocations
///
/// Only the allocations of a submitted plan can change; its assets, successors
/// and conditions cannot, and nothing can once the plan is active.
pub async fn update_allocations(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
    Json(input): Json<AllocationUpdate>,
) -> Result<Response, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let mut tx = state.db_pool.begin().await?;
    let (status, mut plan) = load_plan(&mut tx, business_id, plan_id, &wallet).await?;
    if status != "submitted" {
        return Err(AccessError::Rejected(
            StatusCode::CONFLICT,
            "Allocations can only be edited before the plan is activated",
        ));
    }
    let successors = plan.get_mut("successors").and_then(Value::as_array_mut);
    let mut assigned = 0;
    for successor in successors.into_iter().flatten() {
        let share = successor_key(successor).and_then(|key| input.default_allocations.get(&key));
        if let Some(share) = share {
            successor["allocation"] = json!(share);
            assigned += 1;
        }
    }
    if assigned != input.default_allocations.len() {
        return Ok(unprocessable(
            "An allocation refers to someone who is not a successor in this plan.",
        ));
    }
    plan["assetAllocations"] = input.asset_allocations;
    if plan.to_string().len() > 100_000 {
        return Ok(unprocessable("This plan is too large."));
    }

    let assets = load_assets(&state.db_pool, business_id, &asset_ids(&plan)).await?;
    if let Err(message) = check_allocations(&plan, &assets) {
        return Ok(unprocessable(message));
    }
    sqlx::query(
        "UPDATE business_succession_plans SET configuration = $2, updated_at = now() WHERE id = $1",
    )
    .bind(plan_id)
    .bind(&plan)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(allocations_view(&status, &plan, assets))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assets() -> Vec<PlanAsset> {
        vec![
            PlanAsset {
                id: "shares".into(),
                name: "Shares".into(),
                quantity: Some("10.0000000".into()),
            },
            PlanAsset {
                id: "office".into(),
                name: "Office".into(),
                quantity: None,
            },
        ]
    }

    fn plan(allocations: Value) -> Value {
        json!({
            "successors": [
                {"id": "a", "email": "a@x.test", "allocation": 60},
                {"id": "b", "email": "b@x.test", "allocation": 40}
            ],
            "assetAllocations": allocations,
        })
    }

    fn check(allocations: Value) -> Result<(), String> {
        check_allocations(&plan(allocations), &assets())
    }

    #[test]
    fn valid_allocations_are_accepted() {
        for allocations in [
            Value::Null,
            json!({}),
            json!({"office": {"mode": "percentage", "amounts": {"a": 33.33, "b": 66.67}}}),
            json!({"office": {"mode": "percentage", "amounts": {"a": 100}}}),
            json!({"shares": {"mode": "quantity", "amounts": {"a": 7.5, "b": 2.5}}}),
            json!({"shares": {"mode": "quantity", "amounts": {"a": 3, "b": 0}}}),
        ] {
            assert_eq!(check(allocations.clone()), Ok(()), "{allocations}");
        }
    }

    #[test]
    fn invalid_allocations_are_refused() {
        for (allocations, expected) in [
            (json!([]), "malformed"),
            (
                json!({"other": {"mode": "percentage", "amounts": {"a": 100}}}),
                "not in this plan",
            ),
            (
                json!({"office": {"mode": "percentage", "amounts": {"a": 99.99}}}),
                "total 100%",
            ),
            (
                json!({"office": {"mode": "percentage", "amounts": {"a": 60, "b": 60}}}),
                "currently 120%",
            ),
            (
                json!({"office": {"mode": "percentage", "amounts": {"a": 150, "b": -50}}}),
                "positive",
            ),
            (
                json!({"office": {"mode": "percentage", "amounts": {"a": "100"}}}),
                "positive",
            ),
            (
                json!({"office": {"mode": "percentage", "amounts": {"a": 50, "z": 50}}}),
                "not a successor",
            ),
            (
                json!({"office": {"mode": "quantity", "amounts": {"a": 1}}}),
                "not held in units",
            ),
            (
                json!({"shares": {"mode": "quantity", "amounts": {"a": 8, "b": 2.0000001}}}),
                "only 10 are available",
            ),
            (
                json!({"shares": {"mode": "quantity", "amounts": {"a": 0}}}),
                "at least one successor",
            ),
            (
                json!({"shares": {"mode": "units", "amounts": {"a": 1}}}),
                "choose percentage or quantity",
            ),
            (json!({"shares": {"mode": "percentage"}}), "at least one"),
        ] {
            let error = check(allocations.clone()).expect_err(&allocations.to_string());
            assert!(error.contains(expected), "{allocations}: {error}");
        }
    }

    #[test]
    fn default_percentages_must_cover_every_successor_and_total_100() {
        for (first, second) in [(100, 0), (60, 60), (50, 49)] {
            let mut plan = plan(Value::Null);
            plan["successors"][0]["allocation"] = json!(first);
            plan["successors"][1]["allocation"] = json!(second);
            assert!(check_allocations(&plan, &assets()).is_err());
        }
        let mut repeated = plan(Value::Null);
        repeated["successors"][1]["id"] = json!("a");
        assert!(check_allocations(&repeated, &assets()).is_err());
    }

    fn conditions(changes: Value) -> Result<(), String> {
        let mut plan = json!({"gracePeriodDays": 30, "guardianCount": 2});
        for (key, value) in changes.as_object().unwrap() {
            plan[key] = value.clone();
        }
        check_conditions(&plan, NaiveDate::from_ymd_opt(2026, 6, 15).unwrap())
    }

    #[test]
    fn supported_conditions_are_accepted() {
        for changes in [
            json!({"condition": "manual"}),
            json!({"condition": "manual", "scheduledDate": "", "inactivityDays": null}),
            json!({"condition": "inactivity", "inactivityDays": 90}),
            json!({"condition": "scheduled", "scheduledDate": "2026-06-16"}),
            json!({"condition": "manual", "gracePeriodDays": 7, "guardianCount": 5}),
        ] {
            assert_eq!(conditions(changes.clone()), Ok(()), "{changes}");
        }
    }

    #[test]
    fn unsupported_or_contradictory_conditions_are_refused() {
        for changes in [
            json!({}),
            json!({"condition": "owner_death"}),
            json!({"condition": "oracle"}),
            json!({"condition": "inactivity"}),
            json!({"condition": "inactivity", "inactivityDays": 0}),
            json!({"condition": "inactivity", "inactivityDays": 3651}),
            json!({"condition": "inactivity", "inactivityDays": 90, "scheduledDate": "2027-01-01"}),
            json!({"condition": "manual", "inactivityDays": 90}),
            json!({"condition": "scheduled"}),
            json!({"condition": "scheduled", "scheduledDate": "2026-06-15"}),
            json!({"condition": "scheduled", "scheduledDate": "2027-02-30"}),
            json!({"condition": "manual", "gracePeriodDays": 6}),
            json!({"condition": "manual", "gracePeriodDays": 1826}),
            json!({"condition": "manual", "gracePeriodDays": null}),
            json!({"condition": "manual", "guardianCount": 0}),
            json!({"condition": "manual", "guardianCount": 6}),
        ] {
            assert!(conditions(changes.clone()).is_err(), "{changes}");
        }
    }
}
