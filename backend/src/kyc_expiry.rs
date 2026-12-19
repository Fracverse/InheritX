use sqlx::PgPool;
use std::time::Duration;
use tokio::time::interval;
use tracing::{error, info, warn};

/// Background worker that checks for expired KYC records daily and marks them
/// as needing annual re-verification (Issue #1120).
pub struct KycExpiryPollerService;

impl KycExpiryPollerService {
    pub fn spawn(
        db_pool: PgPool,
        interval_duration: Duration,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
    ) {
        tokio::spawn(async move {
            let mut ticker = interval(interval_duration);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        if let Err(e) = Self::process_expired_kyc(&db_pool).await {
                            error!(error = %e, "Failed to process expired KYC records");
                        }
                    }
                    result = shutdown_rx.changed() => {
                        if result.is_err() || *shutdown_rx.borrow() {
                            info!("KYC expiry poller service shutting down");
                            break;
                        }
                    }
                }
            }
        });
    }

    async fn process_expired_kyc(pool: &PgPool) -> Result<(), sqlx::Error> {
        let expired_rows = sqlx::query_as::<_, (String,)>(
            r#"
            SELECT wallet_address FROM kyc_records
            WHERE expires_at IS NOT NULL AND expires_at <= NOW() AND status != 'needs_review'
            "#,
        )
        .fetch_all(pool)
        .await?;

        if expired_rows.is_empty() {
            return Ok(());
        }

        info!(
            count = expired_rows.len(),
            "Found expired KYC records requiring annual re-verification"
        );

        for (wallet_address,) in expired_rows {
            let _ = sqlx::query(
                "UPDATE kyc_records SET status = 'needs_review' WHERE wallet_address = $1",
            )
            .bind(&wallet_address)
            .execute(pool)
            .await;

            let _ = sqlx::query(
                "UPDATE users SET kyc_status = 'needs_review'::kyc_status WHERE wallet_address = $1"
            )
            .bind(&wallet_address)
            .execute(pool)
            .await;

            warn!(wallet_address = %wallet_address, "KYC record expired after 365 days; marked as needs_review");
        }

        Ok(())
    }
}
