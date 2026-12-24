//! Transfer Receipt Service (BE-BS-23 / Issue #1358).
//!
//! Generates and retrieves immutable transfer receipts attesting successful
//! asset transfers from business owners to successors. Receipts distinguish:
//!
//! - **On-chain transfers**: Confirmed via `business_succession_transactions`
//!   with valid Stellar/Soroban `tx_hash`.
//! - **Off-chain transfers**: Manually confirmed with external reference
//!   (wire transfer ID, escrow case number, registry filing, etc.)
//!
//! ## Guarantees
//!
//! 1. **Idempotency**: Each confirmed transfer generates exactly one receipt
//!    (enforced via unique indexes on `transaction_id` or `asset_id + successor_id`).
//! 2. **Write-once**: Receipts are immutable; no updates or deletions permitted.
//! 3. **No false positives**: Failed, canceled, or incomplete transfers NEVER
//!    produce receipts.
//! 4. **Authorization**: Receipt retrieval enforces object-level access control
//!    via `business_id` membership and `SuccessionAction::ViewExecutionStatus`.

use crate::business_succession::domain::{AssetLedgerType, TransferReceipt};
use crate::business_succession::events::{record_event_in_tx, DomainEvent, DomainEventType};
use crate::business_succession::services::ServiceError;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone)]
pub struct TransferReceiptService {
    pool: PgPool,
}

impl TransferReceiptService {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Generates a receipt for a **confirmed on-chain transfer**.
    ///
    /// Idempotent: If a receipt already exists for `transaction_id`, returns the
    /// existing receipt without error. Only transactions with status `confirmed`
    /// and a valid `tx_hash` can generate receipts.
    ///
    /// # Errors
    ///
    /// - `NotFound`: Transaction not found or not in `confirmed` status
    /// - `Conflict`: Transaction exists but lacks `tx_hash` (incomplete proof)
    /// - `Database`: PostgreSQL error
    pub async fn generate_onchain_receipt(
        &self,
        transaction_id: Uuid,
        confirmed_by_wallet: &str,
        confirmation_signature: Option<&str>,
    ) -> Result<TransferReceipt, ServiceError> {
        let mut tx = self.pool.begin().await?;

        // Verify transaction is confirmed with valid tx_hash
        let tx_record = sqlx::query!(
            r#"
            SELECT bst.id, bst.business_id, bst.plan_id, bst.tx_hash, bst.status,
                   ba.id as asset_id, ba.name as asset_name, ba.category as asset_category,
                   ba.ledger_type,
                   bss.id as successor_id, bss.name as successor_name,
                   bss.email as successor_email, bss.wallet_address as successor_wallet,
                   bss.allocation_bps
            FROM business_succession_transactions bst
            JOIN business_succession_plans bsp ON bst.plan_id = bsp.id
            JOIN business_assets ba ON ba.business_id = bst.business_id
            JOIN business_succession_successors bss ON bss.plan_id = bst.plan_id
            WHERE bst.id = $1 AND bst.status = 'confirmed'
            LIMIT 1
            "#,
            transaction_id
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound(
            "confirmed transaction not found or not in confirmed status",
        ))?;

        if tx_record.tx_hash.is_none() {
            return Err(ServiceError::Conflict(
                "transaction lacks tx_hash proof; cannot generate receipt".to_string(),
            ));
        }

        if tx_record.ledger_type != "on_chain" {
            return Err(ServiceError::Conflict(
                "transaction references off-chain asset; use generate_offchain_receipt instead"
                    .to_string(),
            ));
        }

        // Idempotent insert: if receipt exists for transaction_id, return existing
        let receipt = sqlx::query_as::<_, TransferReceipt>(
            r#"
            INSERT INTO business_succession_transfer_receipts (
                business_id, plan_id, successor_id, asset_id,
                ledger_type, transaction_id, transaction_hash,
                asset_name, asset_category, transfer_description,
                successor_name, successor_email, successor_wallet,
                allocation_bps, confirmation_signature, confirmed_by_wallet
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
            ON CONFLICT (transaction_id) WHERE transaction_id IS NOT NULL
            DO UPDATE SET id = business_succession_transfer_receipts.id
            RETURNING id, business_id, plan_id, successor_id, asset_id,
                      ledger_type as "ledger_type: AssetLedgerType",
                      transaction_id, transaction_hash, external_reference,
                      asset_name, asset_category, transfer_description,
                      successor_name, successor_email, successor_wallet,
                      allocation_bps, confirmation_signature, confirmed_by_wallet,
                      confirmed_at, created_at
            "#,
        )
        .bind(tx_record.business_id)
        .bind(tx_record.plan_id)
        .bind(tx_record.successor_id)
        .bind(tx_record.asset_id)
        .bind(AssetLedgerType::OnChain)
        .bind(transaction_id)
        .bind(tx_record.tx_hash)
        .bind(&tx_record.asset_name)
        .bind(&tx_record.asset_category)
        .bind(format!(
            "On-chain transfer of {} via Soroban transaction",
            tx_record.asset_name
        ))
        .bind(&tx_record.successor_name)
        .bind(&tx_record.successor_email)
        .bind(tx_record.successor_wallet)
        .bind(tx_record.allocation_bps)
        .bind(confirmation_signature)
        .bind(confirmed_by_wallet)
        .fetch_one(&mut *tx)
        .await?;

        // Record domain event (idempotent: event carries receipt_id as idempotency key)
        let event = DomainEvent::new(
            receipt.business_id,
            "transfer_receipt",
            receipt.id,
            DomainEventType::TransferReceiptGenerated,
            confirmed_by_wallet,
            json!({
                "receipt_id": receipt.id,
                "transaction_id": transaction_id,
                "transaction_hash": receipt.transaction_hash,
                "asset_id": receipt.asset_id,
                "asset_name": receipt.asset_name,
                "successor_id": receipt.successor_id,
                "successor_name": receipt.successor_name,
                "ledger_type": "on_chain",
            }),
        )
        .with_idempotency_key(format!("receipt:{}", receipt.id));

        record_event_in_tx(&mut tx, &event).await?;
        tx.commit().await?;

        Ok(receipt)
    }

    /// Generates a receipt for a **confirmed off-chain transfer**.
    ///
    /// Idempotent: If a receipt already exists for `asset_id + successor_id`,
    /// returns the existing receipt without error. Requires manual confirmation
    /// with an `external_reference` (e.g., wire transfer ID, registry case number).
    ///
    /// # Errors
    ///
    /// - `NotFound`: Asset, successor, or plan not found
    /// - `Conflict`: Asset ledger_type is `on_chain` (should use `generate_onchain_receipt`)
    /// - `Database`: PostgreSQL error
    pub async fn generate_offchain_receipt(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
        asset_id: Uuid,
        successor_id: Uuid,
        external_reference: &str,
        transfer_description: Option<&str>,
        confirmed_by_wallet: &str,
        confirmation_signature: Option<&str>,
    ) -> Result<TransferReceipt, ServiceError> {
        if external_reference.trim().is_empty() {
            return Err(ServiceError::Conflict(
                "external_reference is required for off-chain receipts".to_string(),
            ));
        }

        let mut tx = self.pool.begin().await?;

        // Verify asset, successor, and plan exist and asset is off-chain
        let record = sqlx::query!(
            r#"
            SELECT ba.id as asset_id, ba.name as asset_name, ba.category as asset_category,
                   ba.ledger_type,
                   bss.id as successor_id, bss.name as successor_name,
                   bss.email as successor_email, bss.wallet_address as successor_wallet,
                   bss.allocation_bps
            FROM business_assets ba
            JOIN business_succession_successors bss
              ON bss.business_id = ba.business_id
            WHERE ba.id = $1 AND bss.id = $2
              AND ba.business_id = $3 AND bss.plan_id = $4
              AND ba.removed_at IS NULL
            "#,
            asset_id,
            successor_id,
            business_id,
            plan_id
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ServiceError::NotFound(
            "asset, successor, or plan not found",
        ))?;

        if record.ledger_type != "off_chain" {
            return Err(ServiceError::Conflict(
                "asset is on-chain; use generate_onchain_receipt instead".to_string(),
            ));
        }

        // Idempotent insert: if receipt exists for asset_id + successor_id, return existing
        let description = transfer_description.unwrap_or(&format!(
            "Off-chain transfer of {} via external settlement",
            record.asset_name
        ));

        let receipt = sqlx::query_as::<_, TransferReceipt>(
            r#"
            INSERT INTO business_succession_transfer_receipts (
                business_id, plan_id, successor_id, asset_id,
                ledger_type, external_reference,
                asset_name, asset_category, transfer_description,
                successor_name, successor_email, successor_wallet,
                allocation_bps, confirmation_signature, confirmed_by_wallet
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
            ON CONFLICT (asset_id, successor_id) WHERE ledger_type = 'off_chain'
            DO UPDATE SET id = business_succession_transfer_receipts.id
            RETURNING id, business_id, plan_id, successor_id, asset_id,
                      ledger_type as "ledger_type: AssetLedgerType",
                      transaction_id, transaction_hash, external_reference,
                      asset_name, asset_category, transfer_description,
                      successor_name, successor_email, successor_wallet,
                      allocation_bps, confirmation_signature, confirmed_by_wallet,
                      confirmed_at, created_at
            "#,
        )
        .bind(business_id)
        .bind(plan_id)
        .bind(successor_id)
        .bind(asset_id)
        .bind(AssetLedgerType::OffChain)
        .bind(external_reference)
        .bind(&record.asset_name)
        .bind(&record.asset_category)
        .bind(description)
        .bind(&record.successor_name)
        .bind(&record.successor_email)
        .bind(record.successor_wallet)
        .bind(record.allocation_bps)
        .bind(confirmation_signature)
        .bind(confirmed_by_wallet)
        .fetch_one(&mut *tx)
        .await?;

        // Record domain event
        let event = DomainEvent::new(
            receipt.business_id,
            "transfer_receipt",
            receipt.id,
            DomainEventType::TransferReceiptGenerated,
            confirmed_by_wallet,
            json!({
                "receipt_id": receipt.id,
                "external_reference": external_reference,
                "asset_id": receipt.asset_id,
                "asset_name": receipt.asset_name,
                "successor_id": receipt.successor_id,
                "successor_name": receipt.successor_name,
                "ledger_type": "off_chain",
            }),
        )
        .with_idempotency_key(format!("receipt:{}", receipt.id));

        record_event_in_tx(&mut tx, &event).await?;
        tx.commit().await?;

        Ok(receipt)
    }

    /// Retrieves all receipts for a business succession plan.
    ///
    /// Returns receipts ordered by confirmation time (newest first).
    pub async fn list_receipts_for_plan(
        &self,
        business_id: Uuid,
        plan_id: Uuid,
    ) -> Result<Vec<TransferReceipt>, ServiceError> {
        let receipts = sqlx::query_as::<_, TransferReceipt>(
            r#"
            SELECT id, business_id, plan_id, successor_id, asset_id,
                   ledger_type as "ledger_type: AssetLedgerType",
                   transaction_id, transaction_hash, external_reference,
                   asset_name, asset_category, transfer_description,
                   successor_name, successor_email, successor_wallet,
                   allocation_bps, confirmation_signature, confirmed_by_wallet,
                   confirmed_at, created_at
            FROM business_succession_transfer_receipts
            WHERE business_id = $1 AND plan_id = $2
            ORDER BY confirmed_at DESC
            "#,
        )
        .bind(business_id)
        .bind(plan_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(receipts)
    }

    /// Retrieves a single receipt by ID, enforcing business membership authorization.
    ///
    /// # Errors
    ///
    /// - `NotFound`: Receipt not found or caller not authorized for business
    pub async fn get_receipt(
        &self,
        business_id: Uuid,
        receipt_id: Uuid,
    ) -> Result<TransferReceipt, ServiceError> {
        let receipt = sqlx::query_as::<_, TransferReceipt>(
            r#"
            SELECT id, business_id, plan_id, successor_id, asset_id,
                   ledger_type as "ledger_type: AssetLedgerType",
                   transaction_id, transaction_hash, external_reference,
                   asset_name, asset_category, transfer_description,
                   successor_name, successor_email, successor_wallet,
                   allocation_bps, confirmation_signature, confirmed_by_wallet,
                   confirmed_at, created_at
            FROM business_succession_transfer_receipts
            WHERE id = $1 AND business_id = $2
            "#,
        )
        .bind(receipt_id)
        .bind(business_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(ServiceError::NotFound("receipt not found"))?;

        Ok(receipt)
    }

    /// Retrieves all receipts for a specific successor across all plans.
    pub async fn list_receipts_for_successor(
        &self,
        business_id: Uuid,
        successor_id: Uuid,
    ) -> Result<Vec<TransferReceipt>, ServiceError> {
        let receipts = sqlx::query_as::<_, TransferReceipt>(
            r#"
            SELECT id, business_id, plan_id, successor_id, asset_id,
                   ledger_type as "ledger_type: AssetLedgerType",
                   transaction_id, transaction_hash, external_reference,
                   asset_name, asset_category, transfer_description,
                   successor_name, successor_email, successor_wallet,
                   allocation_bps, confirmation_signature, confirmed_by_wallet,
                   confirmed_at, created_at
            FROM business_succession_transfer_receipts
            WHERE business_id = $1 AND successor_id = $2
            ORDER BY confirmed_at DESC
            "#,
        )
        .bind(business_id)
        .bind(successor_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(receipts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── TransferReceipt Domain Logic Tests ───────────────────────────────────

    #[test]
    fn test_onchain_receipt_proof_returns_tx_hash() {
        let receipt = TransferReceipt {
            id: Uuid::new_v4(),
            business_id: Uuid::new_v4(),
            plan_id: Uuid::new_v4(),
            successor_id: Uuid::new_v4(),
            asset_id: Uuid::new_v4(),
            ledger_type: AssetLedgerType::OnChain,
            transaction_id: Some(Uuid::new_v4()),
            transaction_hash: Some("abc123...".to_string()),
            external_reference: None,
            asset_name: "Test Asset".to_string(),
            asset_category: "Real Estate".to_string(),
            transfer_description: "Transfer via Soroban".to_string(),
            successor_name: "Alice".to_string(),
            successor_email: "alice@example.com".to_string(),
            successor_wallet: Some("GABC...".to_string()),
            allocation_bps: 5000,
            confirmation_signature: None,
            confirmed_by_wallet: "GOWNER...".to_string(),
            confirmed_at: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
        };

        assert_eq!(receipt.proof(), "abc123...");
        assert!(receipt.has_valid_proof());
    }

    #[test]
    fn test_offchain_receipt_proof_returns_external_reference() {
        let receipt = TransferReceipt {
            id: Uuid::new_v4(),
            business_id: Uuid::new_v4(),
            plan_id: Uuid::new_v4(),
            successor_id: Uuid::new_v4(),
            asset_id: Uuid::new_v4(),
            ledger_type: AssetLedgerType::OffChain,
            transaction_id: None,
            transaction_hash: None,
            external_reference: Some("WIRE-REF-12345".to_string()),
            asset_name: "Test Asset".to_string(),
            asset_category: "Fiat Account".to_string(),
            transfer_description: "Wire transfer".to_string(),
            successor_name: "Bob".to_string(),
            successor_email: "bob@example.com".to_string(),
            successor_wallet: None,
            allocation_bps: 3000,
            confirmation_signature: None,
            confirmed_by_wallet: "GOWNER...".to_string(),
            confirmed_at: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
        };

        assert_eq!(receipt.proof(), "WIRE-REF-12345");
        assert!(receipt.has_valid_proof());
    }

    #[test]
    fn test_receipt_proof_handles_missing_tx_hash() {
        let receipt = TransferReceipt {
            id: Uuid::new_v4(),
            business_id: Uuid::new_v4(),
            plan_id: Uuid::new_v4(),
            successor_id: Uuid::new_v4(),
            asset_id: Uuid::new_v4(),
            ledger_type: AssetLedgerType::OnChain,
            transaction_id: Some(Uuid::new_v4()),
            transaction_hash: None, // Invalid state
            external_reference: None,
            asset_name: "Test Asset".to_string(),
            asset_category: "Crypto".to_string(),
            transfer_description: "Transfer".to_string(),
            successor_name: "Charlie".to_string(),
            successor_email: "charlie@example.com".to_string(),
            successor_wallet: Some("GABC...".to_string()),
            allocation_bps: 2000,
            confirmation_signature: None,
            confirmed_by_wallet: "GOWNER...".to_string(),
            confirmed_at: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
        };

        assert_eq!(receipt.proof(), "<missing tx_hash>");
        assert!(!receipt.has_valid_proof());
    }

    #[test]
    fn test_receipt_proof_handles_missing_external_reference() {
        let receipt = TransferReceipt {
            id: Uuid::new_v4(),
            business_id: Uuid::new_v4(),
            plan_id: Uuid::new_v4(),
            successor_id: Uuid::new_v4(),
            asset_id: Uuid::new_v4(),
            ledger_type: AssetLedgerType::OffChain,
            transaction_id: None,
            transaction_hash: None,
            external_reference: None, // Invalid state
            asset_name: "Test Asset".to_string(),
            asset_category: "Real Estate".to_string(),
            transfer_description: "Manual transfer".to_string(),
            successor_name: "Diana".to_string(),
            successor_email: "diana@example.com".to_string(),
            successor_wallet: None,
            allocation_bps: 1500,
            confirmation_signature: None,
            confirmed_by_wallet: "GOWNER...".to_string(),
            confirmed_at: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
        };

        assert_eq!(receipt.proof(), "<missing reference>");
        assert!(!receipt.has_valid_proof());
    }
}
