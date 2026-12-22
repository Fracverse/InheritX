ALTER TABLE payouts
    DROP COLUMN IF EXISTS failure_reason,
    DROP COLUMN IF EXISTS confirmed_at,
    DROP COLUMN IF EXISTS transaction_reference;
