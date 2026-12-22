use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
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
    pub trigger_config_version: i32,
    pub trigger_config_updated_at: DateTime<Utc>,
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

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct SuccessionAllocation {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub asset_id: Uuid,
    pub successor_id: Uuid,
    pub allocation_type: String,
    pub basis_points: Option<i32>,
    pub quantity: Option<Decimal>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct SuccessionAllocationInput {
    pub asset_id: Uuid,
    pub successor_id: Uuid,
    pub allocation_type: String,
    pub basis_points: Option<i32>,
    pub quantity: Option<i64>,
}

pub struct SuccessionPlanRepository;

impl SuccessionPlanRepository {
    pub async fn create(
        pool: &PgPool,
        owner_account: &str,
        business_id: Uuid,
        configuration: Value,
    ) -> Result<SuccessionPlan, sqlx::Error> {
        Self::create_with_status(pool, owner_account, business_id, configuration, "submitted").await
    }

    pub async fn create_draft(
        pool: &PgPool,
        owner_account: &str,
        business_id: Uuid,
        configuration: Value,
    ) -> Result<SuccessionPlan, sqlx::Error> {
        Self::create_with_status(pool, owner_account, business_id, configuration, "draft").await
    }

    pub async fn create_with_status(
        pool: &PgPool,
        owner_account: &str,
        business_id: Uuid,
        configuration: Value,
        status: &str,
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
               VALUES ($1, $1, $2, $3, $4, $5)
               RETURNING id, owner_account, business_id, configuration, trigger_config,
                         status, contract_address, onchain_plan_id, created_at, activated_at,
                         updated_at, version, trigger_config_version, trigger_config_updated_at"#,
        )
        .bind(owner_account)
        .bind(business_id)
        .bind(&configuration)
        .bind(&trigger_config)
        .bind(status)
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
                      updated_at, version, trigger_config_version, trigger_config_updated_at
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
                      updated_at, version, trigger_config_version, trigger_config_updated_at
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
                         updated_at, version, trigger_config_version, trigger_config_updated_at"#,
        )
        .bind(plan_id)
        .bind(status)
        .fetch_optional(pool)
        .await
    }

    pub async fn update_draft(
        pool: &PgPool,
        plan_id: Uuid,
        owner_account: &str,
        configuration: Value,
        trigger_config: Value,
    ) -> Result<Option<SuccessionPlan>, sqlx::Error> {
        sqlx::query_as::<_, SuccessionPlan>(
            r#"UPDATE business_succession_plans
               SET configuration = $3,
                   trigger_config = $4,
                   trigger_config_version = CASE
                       WHEN trigger_config IS DISTINCT FROM $4 THEN trigger_config_version + 1
                       ELSE trigger_config_version
                   END,
                   trigger_config_updated_at = CASE
                       WHEN trigger_config IS DISTINCT FROM $4 THEN NOW()
                       ELSE trigger_config_updated_at
                   END,
                   updated_at = NOW(),
                   version = version + 1
               WHERE id = $1
                 AND owner_account = $2
                 AND status IN ('draft', 'submitted')
               RETURNING id, owner_account, business_id, configuration, trigger_config,
                         status, contract_address, onchain_plan_id, created_at, activated_at,
                         updated_at, version, trigger_config_version, trigger_config_updated_at"#,
        )
        .bind(plan_id)
        .bind(owner_account)
        .bind(&configuration)
        .bind(&trigger_config)
        .fetch_optional(pool)
        .await
    }

    pub async fn list_filtered(
        pool: &PgPool,
        business_id: Uuid,
        status: Option<&str>,
        owner_account: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<SuccessionPlan>, i64), sqlx::Error> {
        let total: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*)
               FROM business_succession_plans
               WHERE business_id = $1
                 AND ($2::text IS NULL OR status = $2)
                 AND ($3::text IS NULL OR owner_account = $3)"#,
        )
        .bind(business_id)
        .bind(status)
        .bind(owner_account)
        .fetch_one(pool)
        .await?;
        let rows = sqlx::query_as::<_, SuccessionPlan>(
            r#"SELECT id, owner_account, business_id, configuration, trigger_config,
                      status, contract_address, onchain_plan_id, created_at, activated_at,
                      updated_at, version, trigger_config_version, trigger_config_updated_at
               FROM business_succession_plans
               WHERE business_id = $1
                 AND ($2::text IS NULL OR status = $2)
                 AND ($3::text IS NULL OR owner_account = $3)
               ORDER BY created_at DESC, id
               LIMIT $4 OFFSET $5"#,
        )
        .bind(business_id)
        .bind(status)
        .bind(owner_account)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;
        Ok((rows, total))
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

    pub async fn replace_allocations(
        pool: &PgPool,
        plan_id: Uuid,
        allocations: &[SuccessionAllocationInput],
    ) -> Result<Vec<SuccessionAllocation>, sqlx::Error> {
        let mut tx = pool.begin().await?;
        sqlx::query("DELETE FROM business_succession_allocations WHERE plan_id = $1")
            .bind(plan_id)
            .execute(&mut *tx)
            .await?;
        for allocation in allocations {
            sqlx::query(
                r#"INSERT INTO business_succession_allocations
                   (plan_id, asset_id, successor_id, allocation_type, basis_points, quantity)
                   VALUES ($1, $2, $3, $4, $5, $6)"#,
            )
            .bind(plan_id)
            .bind(allocation.asset_id)
            .bind(allocation.successor_id)
            .bind(&allocation.allocation_type)
            .bind(allocation.basis_points)
            .bind(allocation.quantity.map(Decimal::from))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Self::list_allocations(pool, plan_id).await
    }

    pub async fn list_allocations(
        pool: &PgPool,
        plan_id: Uuid,
    ) -> Result<Vec<SuccessionAllocation>, sqlx::Error> {
        sqlx::query_as::<_, SuccessionAllocation>(
            r#"SELECT id, plan_id, asset_id, successor_id, allocation_type,
                      basis_points, quantity, created_at
               FROM business_succession_allocations
               WHERE plan_id = $1
               ORDER BY created_at, id"#,
        )
        .bind(plan_id)
        .fetch_all(pool)
        .await
    }
}
