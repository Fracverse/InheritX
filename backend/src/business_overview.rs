//! Read side of business succession: the dashboard and one business's profile.
//!
//!   GET /api/business-succession/dashboard — metrics, plans, pending actions, activity
//!   GET /api/businesses/{id}               — profile, documents and associated plans
//!
//! Both are scoped to businesses the signing wallet is an active collaborator
//! of. Unfinished plan drafts are only visible to the wallet that wrote them,
//! and access changes only to roles that can manage access.

use crate::api::AppState;
use crate::auth::UserContext;
use crate::business_access::{caller_wallet, AccessError, Permission, Role};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

/// Most recent events returned by the dashboard.
const ACTIVITY_LIMIT: i64 = 10;

/// Where a plan is in its life, across the two kinds of plan a business can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStage {
    Draft,
    Pending,
    Active,
    Completed,
    Cancelled,
}

impl PlanStage {
    fn from_status(status: &str) -> Self {
        match status.to_ascii_lowercase().as_str() {
            "draft" => PlanStage::Draft,
            "active" | "triggering" | "triggered" | "claimable" => PlanStage::Active,
            "completed" | "executed" | "paid_out" => PlanStage::Completed,
            "cancelled" | "deactivated" => PlanStage::Cancelled,
            // `submitted` and anything else that is not live yet.
            _ => PlanStage::Pending,
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct PlanRow {
    id: Uuid,
    business_id: Uuid,
    business_name: String,
    kind: String,
    status: String,
    configuration: Value,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanSuccessor {
    pub name: String,
    pub email: String,
    pub wallet_address: String,
    pub relationship: String,
    /// Share of the plan, when the plan defines one per successor.
    pub allocation_percent: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanView {
    pub id: Uuid,
    pub business_id: Uuid,
    pub business_name: String,
    /// `succession` for a business succession plan or its draft, `inheritance`
    /// for an inheritance plan linked to the business profile.
    pub kind: String,
    pub status: String,
    pub stage: PlanStage,
    pub successors: Vec<PlanSuccessor>,
    pub asset_ids: Vec<Uuid>,
    pub condition: Option<String>,
    pub guardian_count: Option<u64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

impl From<PlanRow> for PlanView {
    /// Drafts are free-form JSON, so every field is read leniently.
    fn from(row: PlanRow) -> Self {
        let list = |key: &str| {
            row.configuration
                .get(key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let successors = list("successors")
            .iter()
            .map(|successor| PlanSuccessor {
                name: text(successor, "name"),
                email: text(successor, "email"),
                wallet_address: text(successor, "wallet"),
                relationship: text(successor, "relationship"),
                allocation_percent: successor.get("allocation").and_then(Value::as_f64),
            })
            // The wizard starts with one blank row.
            .filter(|s| !(s.name.is_empty() && s.email.is_empty() && s.wallet_address.is_empty()))
            .collect();
        let asset_ids = list("assets")
            .iter()
            .filter_map(|id| id.as_str().and_then(|id| Uuid::parse_str(id).ok()))
            .collect();
        PlanView {
            stage: PlanStage::from_status(&row.status),
            condition: Some(text(&row.configuration, "condition")).filter(|c| !c.is_empty()),
            guardian_count: row
                .configuration
                .get("guardianCount")
                .and_then(Value::as_u64),
            successors,
            asset_ids,
            id: row.id,
            business_id: row.business_id,
            business_name: row.business_name,
            kind: row.kind,
            status: row.status.to_ascii_lowercase(),
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// Plans of the caller's businesses, or of one of them.
async fn load_plans(
    pool: &PgPool,
    wallet: &str,
    business_id: Option<Uuid>,
) -> Result<Vec<PlanView>, sqlx::Error> {
    let rows = sqlx::query_as::<_, PlanRow>(
        "WITH mine AS (
             SELECT b.id, b.name FROM business_collaborators c
             JOIN businesses b ON b.id = c.business_id
             WHERE c.wallet_address = $1 AND c.status = 'active'
               AND ($2::uuid IS NULL OR b.id = $2)
         )
         SELECT p.id, mine.id AS business_id, mine.name AS business_name,
                'succession' AS kind, p.status, p.configuration, p.created_at, p.updated_at
         FROM business_succession_plans p JOIN mine ON mine.id = p.business_id
         UNION ALL
         SELECT d.id, mine.id, mine.name, 'succession', 'draft', d.draft, d.updated_at, d.updated_at
         FROM business_succession_drafts d JOIN mine ON mine.id = d.business_id
         WHERE d.owner_wallet = $1
         UNION ALL
         SELECT p.id, mine.id, mine.name, 'inheritance', p.status::text,
                jsonb_build_object(
                    'successors', COALESCE((
                        SELECT jsonb_agg(jsonb_build_object(
                                   'email', b.email,
                                   'wallet', b.wallet_address,
                                   'allocation', b.allocation_bps / 100.0) ORDER BY b.id)
                        FROM beneficiaries b WHERE b.plan_id = p.id), '[]'::jsonb),
                    'assets', COALESCE((
                        SELECT jsonb_agg(ap.asset_id) FROM business_asset_plans ap
                        JOIN business_assets a ON a.id = ap.asset_id
                        WHERE ap.plan_id = p.id AND a.business_id = mine.id), '[]'::jsonb)),
                p.created_at, p.created_at
         FROM business_plan_links l
         JOIN mine ON mine.id = l.business_id
         JOIN plans p ON p.id = l.plan_id
         ORDER BY updated_at DESC, id",
    )
    .bind(wallet)
    .bind(business_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(PlanView::from).collect())
}

// ── Dashboard ─────────────────────────────────────────────────────────────────

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct PlanCounts {
    pub total: usize,
    pub draft: usize,
    pub pending: usize,
    pub active: usize,
    pub completed: usize,
    pub cancelled: usize,
}

#[derive(Debug, Serialize)]
pub struct Metrics {
    pub businesses: usize,
    pub plans: PlanCounts,
    /// Distinct people designated in plans that were submitted and not cancelled.
    pub successors: usize,
    pub assets: i64,
    /// Registered assets included in a plan that was submitted and not cancelled.
    pub selected_assets: usize,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct BusinessSummary {
    pub id: Uuid,
    pub name: String,
    pub industry: String,
    pub status: String,
    pub logo_url: String,
    pub logo_document_id: Option<Uuid>,
    pub your_role: Role,
    pub asset_count: i64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingActionKind {
    CompleteProfile,
    CorrectProfile,
    FinishPlanDraft,
    PlanAwaitingReview,
    PlanTriggered,
}

#[derive(Debug, Serialize)]
pub struct PendingAction {
    pub kind: PendingActionKind,
    pub business_id: Uuid,
    pub business_name: String,
    pub plan_id: Option<Uuid>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Activity {
    pub action: String,
    pub business_id: Uuid,
    pub business_name: String,
    /// What the event was about, such as an asset or collaborator name.
    pub subject: Option<String>,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct Dashboard {
    pub metrics: Metrics,
    pub businesses: Vec<BusinessSummary>,
    pub plans: Vec<PlanView>,
    pub pending_actions: Vec<PendingAction>,
    pub recent_activity: Vec<Activity>,
}

/// An inheritance plan can be linked to several businesses, but it is one plan.
fn unique_plans(plans: &[PlanView]) -> Vec<&PlanView> {
    let mut seen = HashSet::new();
    plans.iter().filter(|plan| seen.insert(plan.id)).collect()
}

fn count_plans(plans: &[PlanView]) -> PlanCounts {
    let mut counts = PlanCounts::default();
    for plan in unique_plans(plans) {
        counts.total += 1;
        match plan.stage {
            PlanStage::Draft => counts.draft += 1,
            PlanStage::Pending => counts.pending += 1,
            PlanStage::Active => counts.active += 1,
            PlanStage::Completed => counts.completed += 1,
            PlanStage::Cancelled => counts.cancelled += 1,
        }
    }
    counts
}

fn designating_plans(plans: &[PlanView]) -> impl Iterator<Item = &PlanView> {
    plans
        .iter()
        .filter(|plan| !matches!(plan.stage, PlanStage::Draft | PlanStage::Cancelled))
}

fn count_successors(plans: &[PlanView]) -> usize {
    designating_plans(plans)
        .flat_map(|plan| &plan.successors)
        .map(|successor| {
            if successor.email.is_empty() {
                successor.wallet_address.clone()
            } else {
                successor.email.to_lowercase()
            }
        })
        .collect::<HashSet<_>>()
        .len()
}

fn pending_actions(businesses: &[BusinessSummary], plans: &[PlanView]) -> Vec<PendingAction> {
    let mut actions = Vec::new();
    let roles: HashMap<Uuid, Role> = businesses.iter().map(|b| (b.id, b.your_role)).collect();

    for business in businesses {
        let kind = match business.status.as_str() {
            "draft" => PendingActionKind::CompleteProfile,
            "rejected" => PendingActionKind::CorrectProfile,
            _ => continue,
        };
        if business.your_role.can(Permission::EditSuccession) {
            actions.push(PendingAction {
                kind,
                business_id: business.id,
                business_name: business.name.clone(),
                plan_id: None,
            });
        }
    }
    for plan in plans {
        let kind = match (plan.stage, plan.status.as_str()) {
            // Only the business owner can save or submit a succession plan.
            (PlanStage::Draft, _) if roles.get(&plan.business_id) == Some(&Role::Owner) => {
                PendingActionKind::FinishPlanDraft
            }
            (PlanStage::Pending, _) => PendingActionKind::PlanAwaitingReview,
            (PlanStage::Active, "triggering" | "triggered" | "claimable") => {
                PendingActionKind::PlanTriggered
            }
            _ => continue,
        };
        actions.push(PendingAction {
            kind,
            business_id: plan.business_id,
            business_name: plan.business_name.clone(),
            plan_id: Some(plan.id),
        });
    }
    actions
}

/// GET /api/business-succession/dashboard
pub async fn get_dashboard(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
) -> Result<Json<Dashboard>, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let pool = &state.db_pool;

    let businesses = sqlx::query_as::<_, BusinessSummary>(
        "SELECT b.id, b.name, b.industry, b.status, b.logo_url, b.logo_document_id,
                c.role AS your_role, b.updated_at,
                (SELECT COUNT(*) FROM business_assets a
                 WHERE a.business_id = b.id AND a.removed_at IS NULL) AS asset_count
         FROM business_collaborators c
         JOIN businesses b ON b.id = c.business_id
         WHERE c.wallet_address = $1 AND c.status = 'active'
         ORDER BY b.updated_at DESC, b.id",
    )
    .bind(&wallet)
    .fetch_all(pool)
    .await?;
    let plans = load_plans(pool, &wallet, None).await?;

    let planned: Vec<Uuid> = designating_plans(&plans)
        .flat_map(|plan| plan.asset_ids.iter().copied())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let selected_assets: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM business_assets a
         JOIN business_collaborators c ON c.business_id = a.business_id
         WHERE a.id = ANY($1) AND a.removed_at IS NULL
           AND c.wallet_address = $2 AND c.status = 'active'",
    )
    .bind(&planned)
    .bind(&wallet)
    .fetch_one(pool)
    .await?;

    let recent_activity = sqlx::query_as::<_, Activity>(
        "WITH mine AS (
             SELECT b.id, b.name, b.status, b.created_at, b.updated_at, c.role
             FROM business_collaborators c
             JOIN businesses b ON b.id = c.business_id
             WHERE c.wallet_address = $1 AND c.status = 'active'
         ), events AS (
             SELECT 'business_registered' AS action, id, name, NULL::text AS subject, created_at AS at
             FROM mine
             UNION ALL
             SELECT CASE WHEN status = 'draft' THEN 'profile_updated' ELSE 'profile_submitted' END,
                    id, name, NULL, updated_at
             FROM mine WHERE updated_at > created_at
             UNION ALL
             SELECT e.action, mine.id, mine.name, e.target_name, e.created_at
             FROM business_access_events e JOIN mine ON mine.id = e.business_id
             WHERE e.action <> 'business_created' AND mine.role IN ('owner', 'admin')
             UNION ALL
             SELECT 'plan_draft_saved', mine.id, mine.name, NULL, d.updated_at
             FROM business_succession_drafts d JOIN mine ON mine.id = d.business_id
             WHERE d.owner_wallet = $1
             UNION ALL
             SELECT 'plan_submitted', mine.id, mine.name, NULL, p.created_at
             FROM business_succession_plans p JOIN mine ON mine.id = p.business_id
             UNION ALL
             SELECT 'plan_updated', mine.id, mine.name, p.status, p.updated_at
             FROM business_succession_plans p JOIN mine ON mine.id = p.business_id
             WHERE p.updated_at > p.created_at
             UNION ALL
             SELECT 'plan_linked', mine.id, mine.name, NULL, l.linked_at
             FROM business_plan_links l JOIN mine ON mine.id = l.business_id
             UNION ALL
             SELECT 'asset_registered', mine.id, mine.name, a.name, a.created_at
             FROM business_assets a JOIN mine ON mine.id = a.business_id
             WHERE a.removed_at IS NULL
         )
         SELECT action, id AS business_id, name AS business_name, subject, at AS occurred_at
         FROM events ORDER BY at DESC, action LIMIT $2",
    )
    .bind(&wallet)
    .bind(ACTIVITY_LIMIT)
    .fetch_all(pool)
    .await?;

    Ok(Json(Dashboard {
        metrics: Metrics {
            businesses: businesses.len(),
            plans: count_plans(&plans),
            successors: count_successors(&plans),
            assets: businesses.iter().map(|b| b.asset_count).sum(),
            selected_assets: usize::try_from(selected_assets).unwrap_or(0),
        },
        pending_actions: pending_actions(&businesses, &plans),
        businesses,
        plans,
        recent_activity,
    }))
}

// ── Profile ───────────────────────────────────────────────────────────────────

#[derive(Debug, sqlx::FromRow)]
struct ProfileRow {
    id: Uuid,
    name: String,
    description: String,
    industry: String,
    registration_number: String,
    country: String,
    address: String,
    website: String,
    logo_url: String,
    logo_document_id: Option<Uuid>,
    status: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    your_role: Role,
    owner_name: String,
    owner_wallet: String,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ProfileDocument {
    pub id: Uuid,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub uploaded_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct BusinessProfile {
    pub id: Uuid,
    pub name: String,
    pub description: String,
    pub industry: String,
    pub registration_number: String,
    pub country: String,
    pub address: String,
    pub website: String,
    pub logo_url: String,
    pub logo_document_id: Option<Uuid>,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub your_role: Role,
    pub can_edit: bool,
    /// Blank until the owner has given one.
    pub owner_name: String,
    pub documents: Vec<ProfileDocument>,
    pub plans: Vec<PlanView>,
}

/// GET /api/businesses/{id}
pub async fn get_business(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path(business_id): Path<Uuid>,
) -> Result<Json<BusinessProfile>, AccessError> {
    let wallet = caller_wallet(&ctx)?;
    let pool = &state.db_pool;

    let row = sqlx::query_as::<_, ProfileRow>(
        "SELECT b.id, b.name, b.description, b.industry, b.registration_number, b.country,
                b.address, b.website, b.logo_url, b.logo_document_id, b.status, b.created_at,
                b.updated_at, c.role AS your_role, o.name AS owner_name,
                o.wallet_address AS owner_wallet
         FROM business_collaborators c
         JOIN businesses b ON b.id = c.business_id
         JOIN business_collaborators o ON o.business_id = b.id AND o.role = 'owner'
         WHERE b.id = $1 AND c.wallet_address = $2 AND c.status = 'active'",
    )
    .bind(business_id)
    .bind(&wallet)
    .fetch_optional(pool)
    .await?
    // Same answer as an unknown id, so outsiders cannot probe for businesses.
    .ok_or(AccessError::Rejected(
        StatusCode::NOT_FOUND,
        "Business not found",
    ))?;

    let documents = sqlx::query_as::<_, ProfileDocument>(
        "SELECT d.id, d.filename, d.content_type, d.size_bytes, d.created_at AS uploaded_at
         FROM businesses b
         CROSS JOIN LATERAL jsonb_array_elements_text(b.registration_documents)
             WITH ORDINALITY AS attached(id, position)
         JOIN kyc_documents d ON d.id = attached.id::uuid
         WHERE b.id = $1 ORDER BY attached.position",
    )
    .bind(business_id)
    .fetch_all(pool)
    .await?;
    let plans = load_plans(pool, &wallet, Some(business_id)).await?;

    Ok(Json(BusinessProfile {
        can_edit: row.your_role.can(Permission::EditSuccession),
        // Drafts store the wallet until the owner's name is filled in.
        owner_name: if row.owner_name == row.owner_wallet {
            String::new()
        } else {
            row.owner_name
        },
        id: row.id,
        name: row.name,
        description: row.description,
        industry: row.industry,
        registration_number: row.registration_number,
        country: row.country,
        address: row.address,
        website: row.website,
        logo_url: row.logo_url,
        logo_document_id: row.logo_document_id,
        status: row.status,
        created_at: row.created_at,
        updated_at: row.updated_at,
        your_role: row.your_role,
        documents,
        plans,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plan(id: u128, status: &str, configuration: Value) -> PlanView {
        PlanRow {
            id: Uuid::from_u128(id),
            business_id: Uuid::from_u128(100),
            business_name: "Acme".to_string(),
            kind: "succession".to_string(),
            status: status.to_string(),
            configuration,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
        .into()
    }

    #[test]
    fn stages_cover_both_kinds_of_plan() {
        for (status, stage) in [
            ("draft", PlanStage::Draft),
            ("submitted", PlanStage::Pending),
            ("ACTIVE", PlanStage::Active),
            ("CLAIMABLE", PlanStage::Active),
            ("PAID_OUT", PlanStage::Completed),
            ("DEACTIVATED", PlanStage::Cancelled),
            ("cancelled", PlanStage::Cancelled),
        ] {
            assert_eq!(PlanStage::from_status(status), stage, "{status}");
        }
    }

    #[test]
    fn a_plan_linked_twice_is_counted_once() {
        let plans = vec![
            plan(1, "ACTIVE", json!({})),
            plan(1, "ACTIVE", json!({})),
            plan(2, "draft", json!({})),
        ];
        assert_eq!(
            count_plans(&plans),
            PlanCounts {
                total: 2,
                active: 1,
                draft: 1,
                ..PlanCounts::default()
            }
        );
    }

    #[test]
    fn successors_are_distinct_people_in_live_plans() {
        let successors = json!({ "successors": [
            { "name": "Ada", "email": "ADA@example.com", "allocation": 50 },
            { "name": "Bo", "wallet": "GBO", "allocation": 50 },
        ]});
        let plans = vec![
            plan(1, "submitted", successors.clone()),
            plan(
                2,
                "active",
                json!({ "successors": [{ "name": "Ada", "email": "ada@example.com" }] }),
            ),
            plan(
                3,
                "draft",
                json!({ "successors": [{ "name": "Cy", "email": "cy@example.com" }] }),
            ),
            plan(
                4,
                "cancelled",
                json!({ "successors": [{ "name": "Di", "email": "di@example.com" }] }),
            ),
        ];
        assert_eq!(count_successors(&plans), 2);
    }

    #[test]
    fn malformed_drafts_are_read_as_empty() {
        let view = plan(
            1,
            "draft",
            json!({
                "assets": ["not-an-id", 4],
                "successors": [{ "name": "", "email": "", "wallet": "" }, 7],
                "condition": "",
            }),
        );
        assert!(view.asset_ids.is_empty());
        assert!(view.successors.is_empty());
        assert_eq!(view.condition, None);
    }
}
