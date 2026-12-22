use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct SuccessionPlan {
    pub id: Uuid,
    pub owner_account: String,
    pub business_id: Uuid,
    pub configuration: Value,
    pub trigger_config: Value,
    pub status: String,
    pub contract_address: Option<String>,
    pub onchain_plan_id: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub activated_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    pub version: i32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SuccessionSuccessorInput {
    pub name: String,
    pub email: Option<String>,
    pub wallet_address: Option<String>,
    pub relationship: Option<String>,
    pub allocation_bps: i32,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct SuccessionSuccessor {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub name: String,
    pub email: Option<String>,
    pub wallet_address: Option<String>,
    pub relationship: String,
    pub allocation_bps: i32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct SuccessionApproval {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub approver_account: String,
    pub status: String,
    pub requested_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
    pub notes: Option<String>,
}

pub struct SuccessionPlanRepository;

impl SuccessionPlanRepository {
    pub async fn create(
        pool: &PgPool,
        owner_account: &str,
        business_id: Uuid,
        configuration: Value,
    ) -> Result<SuccessionPlan, sqlx::Error> {
        let trigger_config = configuration
            .get("triggerSettings")
            .or_else(|| configuration.get("trigger"))
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        let mut tx = pool.begin().await?;
        let plan = sqlx::query_as::<_, SuccessionPlan>(
            r#"INSERT INTO business_succession_plans
               (owner_wallet, owner_account, business_id, configuration, trigger_config, status)
               VALUES ($1, $1, $2, $3, $4, 'submitted')
               RETURNING id, owner_account, business_id, configuration, trigger_config,
                         status, contract_address, onchain_plan_id, created_at, activated_at,
                         updated_at, version"#,
        )
        .bind(owner_account)
        .bind(business_id)
        .bind(&configuration)
        .bind(&trigger_config)
        .fetch_one(&mut *tx)
        .await?;

        if let Some(asset_ids) = configuration.get("assets").and_then(Value::as_array) {
            for asset_id in asset_ids.iter().filter_map(Value::as_str) {
                if let Ok(asset_id) = Uuid::parse_str(asset_id) {
                    sqlx::query(
                        "INSERT INTO business_succession_plan_assets (plan_id, asset_id) VALUES ($1, $2)",
                    )
                    .bind(plan.id)
                    .bind(asset_id)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }

        if let Some(successors) = configuration.get("successors").and_then(Value::as_array) {
            for successor in successors {
                let allocation = successor
                    .get("allocation")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let email = successor
                    .get("email")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_lowercase);
                let wallet_address = successor
                    .get("walletAddress")
                    .or_else(|| successor.get("wallet_address"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                sqlx::query(
                    r#"INSERT INTO business_succession_successors
                       (plan_id, name, email, wallet_address, relationship, allocation_bps)
                       VALUES ($1, $2, $3, $4, $5, $6)"#,
                )
                .bind(plan.id)
                .bind(
                    successor
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim(),
                )
                .bind(email)
                .bind(wallet_address)
                .bind(
                    successor
                        .get("relationship")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim(),
                )
                .bind(i32::try_from(allocation.saturating_mul(100)).unwrap_or(0))
                .execute(&mut *tx)
                .await?;
            }
        }

        tx.commit().await?;
        Ok(plan)
    }

    pub async fn get(pool: &PgPool, plan_id: Uuid) -> Result<Option<SuccessionPlan>, sqlx::Error> {
        sqlx::query_as::<_, SuccessionPlan>(
            r#"SELECT id, owner_account, business_id, configuration, trigger_config,
                      status, contract_address, onchain_plan_id, created_at, activated_at,
                      updated_at, version
               FROM business_succession_plans WHERE id = $1"#,
        )
        .bind(plan_id)
        .fetch_optional(pool)
        .await
    }

    pub async fn list_by_business(
        pool: &PgPool,
        business_id: Uuid,
    ) -> Result<Vec<SuccessionPlan>, sqlx::Error> {
        sqlx::query_as::<_, SuccessionPlan>(
            r#"SELECT id, owner_account, business_id, configuration, trigger_config,
                      status, contract_address, onchain_plan_id, created_at, activated_at,
                      updated_at, version
               FROM business_succession_plans
               WHERE business_id = $1
               ORDER BY created_at DESC, id"#,
        )
        .bind(business_id)
        .fetch_all(pool)
        .await
    }

    pub async fn set_status(
        pool: &PgPool,
        plan_id: Uuid,
        status: &str,
    ) -> Result<Option<SuccessionPlan>, sqlx::Error> {
        sqlx::query_as::<_, SuccessionPlan>(
            r#"UPDATE business_succession_plans
               SET status = $2,
                   activated_at = CASE WHEN $2 = 'active' THEN COALESCE(activated_at, NOW()) ELSE activated_at END,
                   updated_at = NOW(),
                   version = version + 1
               WHERE id = $1
               RETURNING id, owner_account, business_id, configuration, trigger_config,
                         status, contract_address, onchain_plan_id, created_at, activated_at,
                         updated_at, version"#,
        )
        .bind(plan_id)
        .bind(status)
        .fetch_optional(pool)
        .await
    }

    pub async fn add_successor(
        pool: &PgPool,
        plan_id: Uuid,
        successor: SuccessionSuccessorInput,
    ) -> Result<SuccessionSuccessor, sqlx::Error> {
        sqlx::query_as::<_, SuccessionSuccessor>(
            r#"INSERT INTO business_succession_successors
               (plan_id, name, email, wallet_address, relationship, allocation_bps)
               VALUES ($1, $2, $3, $4, $5, $6)
               RETURNING id, plan_id, name, email, wallet_address, relationship,
                         allocation_bps, created_at"#,
        )
        .bind(plan_id)
        .bind(successor.name.trim())
        .bind(
            successor
                .email
                .map(|v| v.trim().to_lowercase())
                .filter(|v| !v.is_empty()),
        )
        .bind(
            successor
                .wallet_address
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
        )
        .bind(successor.relationship.unwrap_or_default())
        .bind(successor.allocation_bps)
        .fetch_one(pool)
        .await
    }

    pub async fn list_successors(
        pool: &PgPool,
        plan_id: Uuid,
    ) -> Result<Vec<SuccessionSuccessor>, sqlx::Error> {
        sqlx::query_as::<_, SuccessionSuccessor>(
            r#"SELECT id, plan_id, name, email, wallet_address, relationship,
                      allocation_bps, created_at
               FROM business_succession_successors
               WHERE plan_id = $1
               ORDER BY created_at, id"#,
        )
        .bind(plan_id)
        .fetch_all(pool)
        .await
    }

    pub async fn request_approval(
        pool: &PgPool,
        plan_id: Uuid,
        approver_account: &str,
    ) -> Result<SuccessionApproval, sqlx::Error> {
        sqlx::query_as::<_, SuccessionApproval>(
            r#"INSERT INTO business_succession_approvals
               (plan_id, approver_account, status)
               VALUES ($1, $2, 'pending')
               RETURNING id, plan_id, approver_account, status, requested_at,
                         decided_at, notes"#,
        )
        .bind(plan_id)
        .bind(approver_account)
        .fetch_one(pool)
        .await
    }

    pub async fn decide_approval(
        pool: &PgPool,
        approval_id: Uuid,
        status: &str,
        notes: Option<&str>,
    ) -> Result<Option<SuccessionApproval>, sqlx::Error> {
        sqlx::query_as::<_, SuccessionApproval>(
            r#"UPDATE business_succession_approvals
               SET status = $2, decided_at = NOW(), notes = $3
               WHERE id = $1
               RETURNING id, plan_id, approver_account, status, requested_at,
                         decided_at, notes"#,
        )
        .bind(approval_id)
        .bind(status)
        .bind(notes)
        .fetch_optional(pool)
        .await
    }

    pub async fn list_approvals(
        pool: &PgPool,
        plan_id: Uuid,
    ) -> Result<Vec<SuccessionApproval>, sqlx::Error> {
        sqlx::query_as::<_, SuccessionApproval>(
            r#"SELECT id, plan_id, approver_account, status, requested_at, decided_at, notes
               FROM business_succession_approvals
               WHERE plan_id = $1
               ORDER BY requested_at, id"#,
        )
        .bind(plan_id)
        .fetch_all(pool)
        .await
    }
}
