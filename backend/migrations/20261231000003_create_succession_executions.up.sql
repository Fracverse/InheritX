-- BE-BS-21: succession execution orchestration.
-- One row per plan: the primary key is what prevents duplicate executions.
CREATE TABLE IF NOT EXISTS succession_executions (
    plan_id UUID PRIMARY KEY REFERENCES plans (id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN (
        'SUBMITTING', 'SUBMITTED', 'TRIGGER_FAILED',
        'AWAITING_CLAIMS', 'PARTIALLY_FAILED', 'COMPLETED')),
    tx_hash TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    -- Held by the request that is submitting; expires if that worker dies.
    lease_until TIMESTAMPTZ,
    submitted_at TIMESTAMPTZ,
    confirmed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- 'contract' rows mirror on-chain allocations; 'payout' rows mirror `payouts`.
CREATE TABLE IF NOT EXISTS succession_execution_assets (
    plan_id UUID NOT NULL REFERENCES succession_executions (plan_id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('contract', 'payout')),
    asset TEXT NOT NULL,
    recipient TEXT NOT NULL,
    allocation_bps INTEGER,
    status TEXT NOT NULL CHECK (status IN ('PENDING', 'COMPLETED', 'FAILED')),
    failure_reason TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (plan_id, kind, asset, recipient)
);
