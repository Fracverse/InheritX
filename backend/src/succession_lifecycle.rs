//! Controlled lifecycle operations for Business Succession plans.
use crate::api::AppState;
use crate::auth::UserContext;
use crate::business_succession::authz::{authorize_business_action, SuccessionAction};
use crate::business_succession::domain::SuccessionPlanStatus;
use crate::business_succession::events::{record_event_in_tx, DomainEvent, DomainEventType};
use crate::business_succession::services::ServiceError;
use crate::business_succession::soroban::{
    derive_idempotency_key, SorobanOperation, SuccessionTransactionRecord, TxLifecycleStatus,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum ValuationVerificationStatus {
    OwnerDeclared,
    IndependentlyVerified,
}
impl Default for ValuationVerificationStatus {
    fn default() -> Self {
        Self::OwnerDeclared
    }
}
impl ValuationVerificationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OwnerDeclared => "owner_declared",
            Self::IndependentlyVerified => "independently_verified",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct AssetValuation {
    pub id: Uuid,
    pub business_id: Uuid,
    pub asset_id: Uuid,
    pub amount: Decimal,
    pub currency: String,
    pub valuation_date: DateTime<Utc>,
    pub source: String,
    pub verification_status: ValuationVerificationStatus,
    pub supporting_document_ids: Value,
    pub recorded_by: String,
    pub created_at: DateTime<Utc>,
}
#[derive(Debug, Deserialize)]
pub struct RecordValuationRequest {
    pub amount: Decimal,
    pub currency: String,
    pub source: String,
    #[serde(default)]
    pub valuation_date: Option<DateTime<Utc>>,
    #[serde(default)]
    pub verification_status: ValuationVerificationStatus,
    #[serde(default)]
    pub supporting_document_ids: Vec<Uuid>,
}
pub fn validate_valuation(
    amount: Decimal,
    currency: &str,
    source: &str,
) -> Result<String, ServiceError> {
    if amount < Decimal::ZERO {
        return Err(ServiceError::Conflict(
            "valuation amount cannot be negative".into(),
        ));
    }
    let currency = currency.trim().to_ascii_uppercase();
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(ServiceError::Conflict(
            "currency must be a three-letter ISO code".into(),
        ));
    }
    if source.trim().is_empty() {
        return Err(ServiceError::Conflict(
            "valuation source is required".into(),
        ));
    }
    Ok(currency)
}
#[derive(Clone)]
pub struct ValuationService {
    pool: PgPool,
}
impl ValuationService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    pub async fn record(
        &self,
        business_id: Uuid,
        asset_id: Uuid,
        actor: &str,
        request: RecordValuationRequest,
    ) -> Result<AssetValuation, ServiceError> {
        let currency = validate_valuation(request.amount, &request.currency, &request.source)?;
        let mut tx = self.pool.begin().await?;
        let exists=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM business_assets WHERE id=$1 AND business_id=$2 AND removed_at IS NULL)")
   .bind(asset_id).bind(business_id).fetch_one(&mut *tx).await?;
        if !exists {
            return Err(ServiceError::NotFound("business asset not found"));
        }
        let documents =
            serde_json::to_value(request.supporting_document_ids).unwrap_or_else(|_| json!([]));
        let row=sqlx::query_as::<_,AssetValuation>(
   "INSERT INTO business_asset_valuations (business_id,asset_id,amount,currency,valuation_date,source,verification_status,supporting_document_ids,recorded_by)
    VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)
    RETURNING id,business_id,asset_id,amount,currency,valuation_date,source,verification_status,supporting_document_ids,recorded_by,created_at")
   .bind(business_id).bind(asset_id).bind(request.amount).bind(currency)
   .bind(request.valuation_date.unwrap_or_else(Utc::now)).bind(request.source.trim())
   .bind(request.verification_status).bind(documents).bind(actor).fetch_one(&mut *tx).await?;
        record_event_in_tx(&mut tx,&DomainEvent::new(business_id,"business_asset",asset_id,DomainEventType::AssetRegistered,actor,
   json!({"valuation_id":row.id,"verification_status":row.verification_status.as_str()}))).await?;
        tx.commit().await?;
        Ok(row)
    }
    pub async fn history(
        &self,
        business_id: Uuid,
        asset_id: Uuid,
    ) -> Result<Vec<AssetValuation>, ServiceError> {
        Ok(sqlx::query_as::<_,AssetValuation>("SELECT id,business_id,asset_id,amount,currency,valuation_date,source,verification_status,supporting_document_ids,recorded_by,created_at FROM business_asset_valuations WHERE business_id=$1 AND asset_id=$2 ORDER BY valuation_date DESC,created_at DESC")
   .bind(business_id).bind(asset_id).fetch_all(&self.pool).await?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct CancellationRecord {
    pub id: Uuid,
    pub business_id: Uuid,
    pub plan_id: Uuid,
    pub reason: String,
    pub actor_wallet: String,
    pub transaction_id: Option<Uuid>,
    pub tx_hash: Option<String>,
    pub status: String,
    pub confirmed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
#[derive(Clone)]
pub struct CancellationService {
    pool: PgPool,
}
impl CancellationService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    pub async fn request(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        actor: &str,
        reason: &str,
    ) -> Result<(CancellationRecord, SuccessionTransactionRecord), ServiceError> {
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(ServiceError::Conflict(
                "cancellation reason is required".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let plan=sqlx::query_as::<_,(String,SuccessionPlanStatus)>("SELECT owner_wallet,status FROM business_succession_plans WHERE id=$1 AND business_id=$2 FOR UPDATE")
   .bind(plan_id).bind(business_id).fetch_optional(&mut *tx).await?.ok_or(ServiceError::NotFound("business succession plan not found"))?;
        if plan.0 != actor {
            return Err(ServiceError::Conflict(
                "only the plan owner can cancel this plan".into(),
            ));
        }
        if !matches!(
            plan.1,
            SuccessionPlanStatus::Draft
                | SuccessionPlanStatus::Submitted
                | SuccessionPlanStatus::PendingApproval
                | SuccessionPlanStatus::Active
                | SuccessionPlanStatus::Paused
                | SuccessionPlanStatus::Failed
        ) {
            return Err(ServiceError::Conflict(format!(
                "plan cannot be cancelled from status '{}'",
                plan.1.as_str()
            )));
        }
        let key = derive_idempotency_key(
            business_id,
            plan_id,
            SorobanOperation::CancelPlan,
            &Uuid::new_v4().to_string(),
        );
        let transaction=sqlx::query_as::<_,SuccessionTransactionRecord>(
   "INSERT INTO business_succession_transactions (business_id,plan_id,idempotency_key,operation,status) VALUES($1,$2,$3,'cancel_plan','prepared')
    RETURNING id,business_id,plan_id,idempotency_key,operation,contract_id,tx_hash,status,attempts,last_error,submitted_at,confirmed_at,created_at,updated_at")
   .bind(business_id).bind(plan_id).bind(key).fetch_one(&mut *tx).await?;
        let cancellation=sqlx::query_as::<_,CancellationRecord>(
   "INSERT INTO business_succession_cancellations (business_id,plan_id,reason,actor_wallet,transaction_id,status) VALUES($1,$2,$3,$4,$5,'prepared')
    RETURNING id,business_id,plan_id,reason,actor_wallet,transaction_id,tx_hash,status,confirmed_at,created_at,updated_at")
   .bind(business_id).bind(plan_id).bind(reason).bind(actor).bind(transaction.id).fetch_one(&mut *tx).await?;
        record_event_in_tx(
            &mut tx,
            &DomainEvent::new(
                business_id,
                "business_succession_plan",
                plan_id,
                DomainEventType::ContractTxPrepared,
                actor,
                json!({"reason":reason,"transaction_id":transaction.id}),
            )
            .with_idempotency_key(transaction.idempotency_key.clone()),
        )
        .await?;
        tx.commit().await?;
        Ok((cancellation, transaction))
    }
    pub async fn confirm(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        transaction_id: Uuid,
        tx_hash: &str,
        actor: &str,
    ) -> Result<CancellationRecord, ServiceError> {
        if tx_hash.trim().is_empty() {
            return Err(ServiceError::Conflict(
                "transaction hash is required".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let transaction=sqlx::query_as::<_,SuccessionTransactionRecord>(
   "SELECT id,business_id,plan_id,idempotency_key,operation,contract_id,tx_hash,status,attempts,last_error,submitted_at,confirmed_at,created_at,updated_at
    FROM business_succession_transactions WHERE id=$1 AND business_id=$2 AND plan_id=$3 AND operation='cancel_plan' FOR UPDATE")
   .bind(transaction_id).bind(business_id).bind(plan_id).fetch_optional(&mut *tx).await?.ok_or(ServiceError::NotFound("cancellation transaction not found"))?;
        if transaction.status == TxLifecycleStatus::Failed {
            return Err(ServiceError::Conflict(
                "failed cancellation transaction cannot be confirmed".into(),
            ));
        }
        if transaction.status == TxLifecycleStatus::Confirmed {
            return sqlx::query_as::<_,CancellationRecord>("SELECT id,business_id,plan_id,reason,actor_wallet,transaction_id,tx_hash,status,confirmed_at,created_at,updated_at FROM business_succession_cancellations WHERE transaction_id=$1")
    .bind(transaction_id).fetch_optional(&mut *tx).await?.ok_or(ServiceError::NotFound("cancellation record not found"));
        }
        sqlx::query("UPDATE business_succession_transactions SET status='confirmed',tx_hash=$2,confirmed_at=NOW(),updated_at=NOW() WHERE id=$1")
   .bind(transaction_id).bind(tx_hash.trim()).execute(&mut *tx).await?;
        let cancellation=sqlx::query_as::<_,CancellationRecord>(
   "UPDATE business_succession_cancellations SET status='confirmed',tx_hash=$3,confirmed_at=NOW(),updated_at=NOW()
    WHERE transaction_id=$1 AND business_id=$2 AND status IN ('prepared','submitted')
    RETURNING id,business_id,plan_id,reason,actor_wallet,transaction_id,tx_hash,status,confirmed_at,created_at,updated_at")
   .bind(transaction_id).bind(business_id).bind(tx_hash.trim()).fetch_optional(&mut *tx).await?.ok_or(ServiceError::NotFound("cancellation record not found"))?;
        sqlx::query("UPDATE business_succession_plans SET status='cancelled',updated_at=NOW() WHERE id=$1 AND business_id=$2")
   .bind(plan_id).bind(business_id).execute(&mut *tx).await?;
        record_event_in_tx(&mut tx,&DomainEvent::new(business_id,"business_succession_plan",plan_id,DomainEventType::PlanCancelled,actor,
   json!({"reason":cancellation.reason,"tx_hash":tx_hash.trim(),"transaction_id":transaction_id})).with_idempotency_key(transaction.idempotency_key)).await?;
        tx.commit().await?;
        Ok(cancellation)
    }
    pub async fn fail(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        transaction_id: Uuid,
        error: &str,
    ) -> Result<CancellationRecord, ServiceError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE business_succession_transactions SET status='failed',last_error=$2,updated_at=NOW() WHERE id=$1")
   .bind(transaction_id).bind(error).execute(&mut *tx).await?;
        let row=sqlx::query_as::<_,CancellationRecord>(
   "UPDATE business_succession_cancellations SET status='failed',updated_at=NOW()
    WHERE business_id=$1 AND plan_id=$2 AND transaction_id=$3
    RETURNING id,business_id,plan_id,reason,actor_wallet,transaction_id,tx_hash,status,confirmed_at,created_at,updated_at")
   .bind(business_id).bind(plan_id).bind(transaction_id).fetch_optional(&mut *tx).await?.ok_or(ServiceError::NotFound("cancellation record not found"))?;
        tx.commit().await?;
        Ok(row)
    }
    pub async fn history(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
    ) -> Result<Vec<CancellationRecord>, ServiceError> {
        Ok(sqlx::query_as::<_,CancellationRecord>("SELECT id,business_id,plan_id,reason,actor_wallet,transaction_id,tx_hash,status,confirmed_at,created_at,updated_at FROM business_succession_cancellations WHERE business_id=$1 AND plan_id=$2 ORDER BY created_at DESC")
   .bind(business_id).bind(plan_id).fetch_all(&self.pool).await?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct PlanAmendment {
    pub id: Uuid,
    pub business_id: Uuid,
    pub plan_id: Uuid,
    pub version: i32,
    pub previous_configuration: Value,
    pub proposed_configuration: Value,
    pub changed_fields: Value,
    pub status: String,
    pub requires_owner_signature: bool,
    pub required_approvals: i32,
    pub transaction_id: Option<Uuid>,
    pub actor_wallet: String,
    pub reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
#[derive(Debug, Deserialize)]
pub struct ProposeAmendmentRequest {
    pub proposed_configuration: Value,
    #[serde(default)]
    pub reason: Option<String>,
}
#[derive(Debug, Deserialize)]
pub struct ConfirmAmendmentRequest {
    pub transaction_id: Uuid,
    pub tx_hash: String,
}
#[derive(Clone)]
pub struct AmendmentService {
    pool: PgPool,
}
impl AmendmentService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    fn changed_fields(previous: &Value, proposed: &Value) -> Vec<String> {
        let mut fields = BTreeSet::new();
        match (previous.as_object(), proposed.as_object()) {
            (Some(old), Some(new)) => {
                let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
                for key in keys {
                    if old.get(key) != new.get(key) {
                        fields.insert(key.clone());
                    }
                }
            }
            _ if previous != proposed => {
                fields.insert("*".into());
            }
            _ => {}
        }
        fields.into_iter().collect()
    }
    pub async fn propose(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        actor: &str,
        request: ProposeAmendmentRequest,
    ) -> Result<PlanAmendment, ServiceError> {
        let mut tx = self.pool.begin().await?;
        let plan=sqlx::query_as::<_,(SuccessionPlanStatus,Value,i32)>("SELECT status,configuration,required_approvals FROM business_succession_plans WHERE id=$1 AND business_id=$2 FOR UPDATE")
   .bind(plan_id).bind(business_id).fetch_optional(&mut *tx).await?.ok_or(ServiceError::NotFound("business succession plan not found"))?;
        if !matches!(
            plan.0,
            SuccessionPlanStatus::Draft
                | SuccessionPlanStatus::Submitted
                | SuccessionPlanStatus::PendingApproval
                | SuccessionPlanStatus::Active
                | SuccessionPlanStatus::Paused
        ) {
            return Err(ServiceError::Conflict(format!(
                "plan amendments are not permitted from status '{}'",
                plan.0.as_str()
            )));
        }
        let changed = Self::changed_fields(&plan.1, &request.proposed_configuration);
        if changed.is_empty() {
            return Err(ServiceError::Conflict(
                "amendment contains no configuration changes".into(),
            ));
        }
        let version:i32=sqlx::query_scalar("SELECT COALESCE(MAX(version),0)+1 FROM business_succession_amendments WHERE business_id=$1 AND plan_id=$2").bind(business_id).bind(plan_id).fetch_one(&mut *tx).await?;
        let owner_signature = matches!(
            plan.0,
            SuccessionPlanStatus::Active | SuccessionPlanStatus::Paused
        );
        let required = if owner_signature { plan.2.max(1) } else { 0 };
        let status = if owner_signature {
            "pending_approval"
        } else {
            "proposed"
        };
        let changed_json = serde_json::to_value(&changed).unwrap_or_else(|_| json!([]));
        let amendment=sqlx::query_as::<_,PlanAmendment>(
   "INSERT INTO business_succession_amendments (business_id,plan_id,version,previous_configuration,proposed_configuration,changed_fields,status,requires_owner_signature,required_approvals,actor_wallet,reason)
    VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
    RETURNING id,business_id,plan_id,version,previous_configuration,proposed_configuration,changed_fields,status,requires_owner_signature,required_approvals,transaction_id,actor_wallet,reason,created_at,updated_at")
   .bind(business_id).bind(plan_id).bind(version).bind(&plan.1).bind(&request.proposed_configuration).bind(changed_json).bind(status).bind(owner_signature).bind(required).bind(actor).bind(request.reason).fetch_one(&mut *tx).await?;
        record_event_in_tx(
            &mut tx,
            &DomainEvent::new(
                business_id,
                "business_succession_plan",
                plan_id,
                DomainEventType::PlanStateTransitioned,
                actor,
                json!({"amendment_id":amendment.id,"version":version,"changed_fields":changed}),
            ),
        )
        .await?;
        tx.commit().await?;
        Ok(amendment)
    }
    pub async fn submit(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        amendment_id: Uuid,
        actor: &str,
    ) -> Result<(PlanAmendment, SuccessionTransactionRecord), ServiceError> {
        let mut tx = self.pool.begin().await?;
        let amendment=sqlx::query_as::<_,PlanAmendment>(
   "SELECT id,business_id,plan_id,version,previous_configuration,proposed_configuration,changed_fields,status,requires_owner_signature,required_approvals,transaction_id,actor_wallet,reason,created_at,updated_at
    FROM business_succession_amendments WHERE id=$1 AND business_id=$2 AND plan_id=$3 FOR UPDATE")
   .bind(amendment_id).bind(business_id).bind(plan_id).fetch_optional(&mut *tx).await?.ok_or(ServiceError::NotFound("amendment not found"))?;
        if !matches!(amendment.status.as_str(), "proposed" | "pending_approval") {
            return Err(ServiceError::Conflict(
                "amendment cannot be submitted in its current state".into(),
            ));
        }
        if amendment.requires_owner_signature {
            let owner: String = sqlx::query_scalar(
                "SELECT owner_wallet FROM business_succession_plans WHERE id=$1",
            )
            .bind(plan_id)
            .fetch_one(&mut *tx)
            .await?;
            if owner != actor {
                return Err(ServiceError::Conflict(
                    "owner signature is required for this amendment".into(),
                ));
            }
        }
        let key = derive_idempotency_key(
            business_id,
            plan_id,
            SorobanOperation::UpdatePlan,
            &amendment.id.to_string(),
        );
        let transaction=sqlx::query_as::<_,SuccessionTransactionRecord>(
   "INSERT INTO business_succession_transactions (business_id,plan_id,idempotency_key,operation,status) VALUES($1,$2,$3,'update_plan','prepared')
    RETURNING id,business_id,plan_id,idempotency_key,operation,contract_id,tx_hash,status,attempts,last_error,submitted_at,confirmed_at,created_at,updated_at")
   .bind(business_id).bind(plan_id).bind(key).fetch_one(&mut *tx).await?;
        let updated=sqlx::query_as::<_,PlanAmendment>(
   "UPDATE business_succession_amendments SET status='submitted',transaction_id=$4,updated_at=NOW() WHERE id=$1
    RETURNING id,business_id,plan_id,version,previous_configuration,proposed_configuration,changed_fields,status,requires_owner_signature,required_approvals,transaction_id,actor_wallet,reason,created_at,updated_at")
   .bind(amendment_id).bind(business_id).bind(plan_id).bind(transaction.id).fetch_one(&mut *tx).await?;
        record_event_in_tx(&mut tx,&DomainEvent::new(business_id,"business_succession_amendment",amendment_id,DomainEventType::ContractTxPrepared,actor,
   json!({"plan_id":plan_id,"version":updated.version,"transaction_id":transaction.id})).with_idempotency_key(transaction.idempotency_key.clone())).await?;
        tx.commit().await?;
        Ok((updated, transaction))
    }
    pub async fn confirm(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        amendment_id: Uuid,
        transaction_id: Uuid,
        tx_hash: &str,
    ) -> Result<PlanAmendment, ServiceError> {
        if tx_hash.trim().is_empty() {
            return Err(ServiceError::Conflict(
                "transaction hash is required".into(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let amendment=sqlx::query_as::<_,PlanAmendment>(
   "SELECT id,business_id,plan_id,version,previous_configuration,proposed_configuration,changed_fields,status,requires_owner_signature,required_approvals,transaction_id,actor_wallet,reason,created_at,updated_at
    FROM business_succession_amendments WHERE id=$1 AND business_id=$2 AND plan_id=$3 FOR UPDATE")
   .bind(amendment_id).bind(business_id).bind(plan_id).fetch_optional(&mut *tx).await?.ok_or(ServiceError::NotFound("amendment not found"))?;
        if amendment.status == "applied" {
            return Ok(amendment);
        }
        if amendment.transaction_id != Some(transaction_id) || amendment.status != "submitted" {
            return Err(ServiceError::Conflict(
                "amendment transaction is not pending confirmation".into(),
            ));
        }
        let status:TxLifecycleStatus=sqlx::query_scalar("SELECT status FROM business_succession_transactions WHERE id=$1 AND operation='update_plan'").bind(transaction_id).fetch_one(&mut *tx).await?;
        if status == TxLifecycleStatus::Failed {
            return Err(ServiceError::Conflict(
                "failed amendment transaction cannot be confirmed".into(),
            ));
        }
        sqlx::query("UPDATE business_succession_transactions SET status='confirmed',tx_hash=$2,confirmed_at=NOW(),updated_at=NOW() WHERE id=$1").bind(transaction_id).bind(tx_hash.trim()).execute(&mut *tx).await?;
        sqlx::query("UPDATE business_succession_plans SET configuration=$2,updated_at=NOW() WHERE id=$1 AND business_id=$3").bind(plan_id).bind(&amendment.proposed_configuration).bind(business_id).execute(&mut *tx).await?;
        let updated=sqlx::query_as::<_,PlanAmendment>(
   "UPDATE business_succession_amendments SET status='applied',updated_at=NOW() WHERE id=$1
    RETURNING id,business_id,plan_id,version,previous_configuration,proposed_configuration,changed_fields,status,requires_owner_signature,required_approvals,transaction_id,actor_wallet,reason,created_at,updated_at")
   .bind(amendment_id).fetch_one(&mut *tx).await?;
        record_event_in_tx(
            &mut tx,
            &DomainEvent::new(
                business_id,
                "business_succession_amendment",
                amendment_id,
                DomainEventType::ContractTxConfirmed,
                &amendment.actor_wallet,
                json!({"plan_id":plan_id,"version":amendment.version,"tx_hash":tx_hash.trim()}),
            ),
        )
        .await?;
        tx.commit().await?;
        Ok(updated)
    }
    pub async fn fail(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        amendment_id: Uuid,
        error: &str,
    ) -> Result<PlanAmendment, ServiceError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE business_succession_amendments SET status='failed',reason=$4,updated_at=NOW() WHERE id=$1 AND business_id=$2 AND plan_id=$3")
   .bind(amendment_id).bind(business_id).bind(plan_id).bind(error).execute(&mut *tx).await?;
        let row=sqlx::query_as::<_,PlanAmendment>("SELECT id,business_id,plan_id,version,previous_configuration,proposed_configuration,changed_fields,status,requires_owner_signature,required_approvals,transaction_id,actor_wallet,reason,created_at,updated_at FROM business_succession_amendments WHERE id=$1 AND business_id=$2 AND plan_id=$3")
   .bind(amendment_id).bind(business_id).bind(plan_id).fetch_optional(&mut *tx).await?.ok_or(ServiceError::NotFound("amendment not found"))?;
        if let Some(transaction_id) = row.transaction_id {
            sqlx::query("UPDATE business_succession_transactions SET status='failed',last_error=$2,updated_at=NOW() WHERE id=$1").bind(transaction_id).bind(error).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(row)
    }
    pub async fn history(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
    ) -> Result<Vec<PlanAmendment>, ServiceError> {
        Ok(sqlx::query_as::<_,PlanAmendment>("SELECT id,business_id,plan_id,version,previous_configuration,proposed_configuration,changed_fields,status,requires_owner_signature,required_approvals,transaction_id,actor_wallet,reason,created_at,updated_at FROM business_succession_amendments WHERE business_id=$1 AND plan_id=$2 ORDER BY version ASC")
   .bind(business_id).bind(plan_id).fetch_all(&self.pool).await?)
    }
}

#[derive(Clone)]
pub struct EvaluationService {
    pool: PgPool,
}
impl EvaluationService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    pub async fn run_once(&self) -> Result<usize, ServiceError> {
        let plans=sqlx::query_as::<_,(Uuid,Uuid,i32,Value)>("SELECT id,business_id,required_approvals,configuration FROM business_succession_plans WHERE status='active'").fetch_all(&self.pool).await?;
        let mut queued = 0usize;
        for (plan_id, business_id, required, configuration) in plans {
            let condition = configuration
                .get("condition")
                .and_then(Value::as_str)
                .unwrap_or("owner_death");
            let now = Utc::now();
            let (mut eligible, mut reason, key, details) = match condition {
                "scheduled" | "scheduled_date" => {
                    let date = configuration
                        .get("scheduledDate")
                        .and_then(Value::as_str)
                        .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
                        .map(|v| v.with_timezone(&Utc));
                    match date {
                        Some(date) if date <= now => (
                            true,
                            "scheduled condition reached".into(),
                            format!("scheduled:{plan_id}:{}", date.to_rfc3339()),
                            json!({"scheduled_at":date}),
                        ),
                        Some(date) => (
                            false,
                            "scheduled condition not reached".into(),
                            format!("scheduled:{plan_id}:{}", date.to_rfc3339()),
                            json!({"scheduled_at":date}),
                        ),
                        None => (
                            false,
                            "scheduled condition has no valid date".into(),
                            format!("scheduled:{plan_id}:invalid"),
                            json!({}),
                        ),
                    }
                }
                "inactivity" => {
                    let deadline = configuration
                        .get("inactivityDeadline")
                        .and_then(Value::as_str)
                        .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
                        .map(|v| v.with_timezone(&Utc));
                    match deadline {
                        Some(deadline) if deadline <= now => (
                            true,
                            "inactivity deadline reached".into(),
                            format!("inactivity:{plan_id}:{}", deadline.to_rfc3339()),
                            json!({"inactivity_deadline":deadline}),
                        ),
                        Some(deadline) => (
                            false,
                            "inactivity deadline not reached".into(),
                            format!("inactivity:{plan_id}:{}", deadline.to_rfc3339()),
                            json!({"inactivity_deadline":deadline}),
                        ),
                        None => (
                            false,
                            "inactivity deadline is not configured".into(),
                            format!("inactivity:{plan_id}:unconfigured"),
                            json!({}),
                        ),
                    }
                }
                _ => (
                    false,
                    "worker does not execute this condition".into(),
                    format!("condition:{plan_id}:{condition}"),
                    json!({"condition":condition}),
                ),
            };
            if eligible {
                let grace = configuration
                    .get("gracePeriod")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let start = details
                    .get("scheduled_at")
                    .or_else(|| details.get("inactivity_deadline"))
                    .and_then(Value::as_str)
                    .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
                    .map(|v| v.with_timezone(&Utc));
                if grace > 0
                    && start.is_some_and(|start| now < start + chrono::Duration::seconds(grace))
                {
                    eligible = false;
                    reason = "grace period is still active".into();
                }
            }
            if eligible {
                let approved:i64=sqlx::query_scalar("SELECT COUNT(*) FROM business_succession_approvals WHERE business_id=$1 AND plan_id=$2 AND decision='approved'").bind(business_id).bind(plan_id).fetch_one(&self.pool).await?;
                if approved < i64::from(required.max(1)) {
                    eligible = false;
                    reason = format!(
                        "required guardian approvals not met ({approved}/{})",
                        required.max(1)
                    );
                }
            }
            let mut tx = self.pool.begin().await?;
            let inserted=sqlx::query("INSERT INTO business_succession_evaluations (business_id,plan_id,evaluation_key,outcome,eligible,reason,details,queued) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(plan_id,evaluation_key) DO NOTHING")
    .bind(business_id).bind(plan_id).bind(&key).bind(if eligible{"eligible"}else{"ineligible"}).bind(eligible).bind(&reason).bind(details).bind(eligible).execute(&mut *tx).await?;
            if inserted.rows_affected() == 1 && eligible {
                queued += 1;
                record_event_in_tx(
                    &mut tx,
                    &DomainEvent::new(
                        business_id,
                        "business_succession_plan",
                        plan_id,
                        DomainEventType::ExecutionCompleted,
                        "succession-evaluation-worker",
                        json!({"evaluation_key":key,"outcome":"eligible","queued":true}),
                    )
                    .with_idempotency_key(format!("evaluation:{key}")),
                )
                .await?;
            }
            tx.commit().await?;
        }
        Ok(queued)
    }
}
#[derive(Clone)]
pub struct SuccessionEvaluationWorker {
    pool: PgPool,
    interval: Duration,
}
impl SuccessionEvaluationWorker {
    pub fn new(pool: PgPool) -> Self {
        let seconds = std::env::var("SUCCESSION_EVALUATION_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(300)
            .max(1);
        Self {
            pool,
            interval: Duration::from_secs(seconds),
        }
    }
    pub fn start(
        self: Arc<Self>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(self.interval);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {_=interval.tick()=>{if let Err(error)=EvaluationService::new(self.pool.clone()).run_once().await{tracing::error!(error=%error,"succession evaluation sweep failed");}},_=shutdown_rx.changed()=>return,}
            }
        })
    }
}

#[derive(Debug, Deserialize)]
pub struct CancelRequest {
    pub reason: String,
}
#[derive(Debug, Deserialize)]
pub struct ConfirmCancellationRequest {
    pub transaction_id: Uuid,
    pub tx_hash: String,
}
fn json_ok<T: Serialize>(data: T) -> Response {
    (StatusCode::OK, Json(json!({"status":"ok","data":data}))).into_response()
}

pub async fn request_cancellation(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<CancelRequest>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::CancelPlan,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    match CancellationService::new(state.db_pool.clone())
        .request(business_id, plan_id, &caller.wallet, &body.reason)
        .await
    {
        Ok((c, t)) => (
            StatusCode::ACCEPTED,
            Json(json!({"status":"ok","data":{"cancellation":c,"transaction":t}})),
        )
            .into_response(),
        Err(e) => e.into_response(),
    }
}
pub async fn confirm_cancellation(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<ConfirmCancellationRequest>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::CancelPlan,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    match CancellationService::new(state.db_pool.clone())
        .confirm(
            business_id,
            plan_id,
            body.transaction_id,
            &body.tx_hash,
            &caller.wallet,
        )
        .await
    {
        Ok(r) => json_ok(r),
        Err(e) => e.into_response(),
    }
}
pub async fn cancellation_history(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(e) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewExecutionStatus,
    )
    .await
    {
        return e.into_response();
    }
    match CancellationService::new(state.db_pool.clone())
        .history(business_id, plan_id)
        .await
    {
        Ok(h) => json_ok(h),
        Err(e) => e.into_response(),
    }
}
pub async fn record_asset_valuation(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, asset_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<RecordValuationRequest>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::RegisterAsset,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    match ValuationService::new(state.db_pool.clone())
        .record(business_id, asset_id, &caller.wallet, body)
        .await
    {
        Ok(r) => (StatusCode::CREATED, Json(json!({"status":"ok","data":r}))).into_response(),
        Err(e) => e.into_response(),
    }
}
pub async fn asset_valuation_history(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, asset_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(e) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewBusiness,
    )
    .await
    {
        return e.into_response();
    }
    match ValuationService::new(state.db_pool.clone())
        .history(business_id, asset_id)
        .await
    {
        Ok(h) => json_ok(h),
        Err(e) => e.into_response(),
    }
}
pub async fn propose_amendment(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<ProposeAmendmentRequest>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::EditPlanDraft,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    match AmendmentService::new(state.db_pool.clone())
        .propose(business_id, plan_id, &caller.wallet, body)
        .await
    {
        Ok(r) => (StatusCode::CREATED, Json(json!({"status":"ok","data":r}))).into_response(),
        Err(e) => e.into_response(),
    }
}
pub async fn submit_amendment(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id, amendment_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Response {
    let caller = match authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ActivatePlan,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    match AmendmentService::new(state.db_pool.clone())
        .submit(business_id, plan_id, amendment_id, &caller.wallet)
        .await
    {
        Ok((a, t)) => (
            StatusCode::ACCEPTED,
            Json(json!({"status":"ok","data":{"amendment":a,"transaction":t}})),
        )
            .into_response(),
        Err(e) => e.into_response(),
    }
}
pub async fn confirm_amendment(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id, amendment_id)): Path<(Uuid, Uuid, Uuid)>,
    Json(body): Json<ConfirmAmendmentRequest>,
) -> Response {
    if let Err(e) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ActivatePlan,
    )
    .await
    {
        return e.into_response();
    }
    match AmendmentService::new(state.db_pool.clone())
        .confirm(
            business_id,
            plan_id,
            amendment_id,
            body.transaction_id,
            &body.tx_hash,
        )
        .await
    {
        Ok(r) => json_ok(r),
        Err(e) => e.into_response(),
    }
}
pub async fn amendment_history(
    State(state): State<Arc<AppState>>,
    Extension(ctx): Extension<UserContext>,
    Path((business_id, plan_id)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(e) = authorize_business_action(
        &state.db_pool,
        &ctx,
        business_id,
        SuccessionAction::ViewBusiness,
    )
    .await
    {
        return e.into_response();
    }
    match AmendmentService::new(state.db_pool.clone())
        .history(business_id, plan_id)
        .await
    {
        Ok(h) => json_ok(h),
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valuation_validation() {
        assert!(validate_valuation(Decimal::from(-1), "USD", "owner").is_err());
        assert!(validate_valuation(Decimal::from(100), "US", "owner").is_err());
        assert_eq!(
            validate_valuation(Decimal::from(100), " usd ", "owner").unwrap(),
            "USD"
        );
    }
    #[test]
    fn amendment_change_detection_is_orderless() {
        assert!(AmendmentService::changed_fields(
            &json!({"condition":"owner_death","guardianCount":1}),
            &json!({"guardianCount":1,"condition":"owner_death"})
        )
        .is_empty());
    }
}
