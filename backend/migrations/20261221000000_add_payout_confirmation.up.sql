-- Settlement evidence for individual payouts, read by
-- GET /api/plans/{id}/execution-status.
--
-- `payouts.status` alone cannot prove that funds moved. A transfer is only
-- reported as complete when it also has a reference (Stellar transaction hash,
-- or the anchor's reference for fiat) and the time it was confirmed.

ALTER TABLE payouts
    ADD COLUMN IF NOT EXISTS transaction_reference TEXT,
    ADD COLUMN IF NOT EXISTS confirmed_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS failure_reason TEXT;
