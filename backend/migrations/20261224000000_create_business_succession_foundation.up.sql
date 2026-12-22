-- BE-BS-01: Business Succession backend foundation schema.
-- Extends `business_succession_plans` with full lifecycle states and on-chain linkage,
-- and adds normalized tables for successors, approvals, Soroban transaction tracking,
-- and transactional outbox domain events.

ALTER TABLE business_succession_plans
    DROP CONSTRAINT IF EXISTS business_succession_plans_status_check;

ALTER TABLE business_succession_plans
    ADD COLUMN IF NOT EXISTS linked_plan_id UUID REFERENCES plans(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS on_chain_plan_id BIGINT,
    ADD COLUMN IF NOT EXISTS required_approvals INTEGER NOT NULL DEFAULT 1
        CHECK (required_approvals BETWEEN 1 AND 10),
    ADD CONSTRAINT business_succession_plans_status_check CHECK (
        status IN (
            'draft',
            'submitted',
            'pending_approval',
            'active',
            'paused',
            'triggering',
            'triggered',
            'executing',
            'completed',
            'failed',
            'cancelled'
        )
    );

CREATE INDEX IF NOT EXISTS business_succession_plans_business_id_idx
    ON business_succession_plans (business_id, created_at DESC);

CREATE INDEX IF NOT EXISTS business_succession_plans_linked_plan_idx
    ON business_succession_plans (linked_plan_id)
    WHERE linked_plan_id IS NOT NULL;

-- Structured successor allocations attached to a business succession plan.
CREATE TABLE IF NOT EXISTS business_succession_successors (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id     UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id         UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    name            TEXT NOT NULL CHECK (length(trim(name)) > 0),
    email           TEXT NOT NULL CHECK (position('@' IN email) > 1),
    wallet_address  TEXT,
    allocation_bps  INTEGER NOT NULL CHECK (allocation_bps > 0 AND allocation_bps <= 10000),
    kyc_status      TEXT NOT NULL DEFAULT 'unverified'
        CHECK (kyc_status IN ('unverified', 'pending', 'verified', 'rejected')),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (plan_id, email)
);

CREATE INDEX IF NOT EXISTS business_succession_successors_plan_idx
    ON business_succession_successors (plan_id);

CREATE INDEX IF NOT EXISTS business_succession_successors_business_idx
    ON business_succession_successors (business_id);

-- Multi-party approval decisions for activating or triggering a business succession plan.
CREATE TABLE IF NOT EXISTS business_succession_approvals (
    id                UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id       UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id           UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    approver_wallet   TEXT NOT NULL,
    approver_role     TEXT NOT NULL CHECK (approver_role IN ('owner', 'admin', 'guardian')),
    decision          TEXT NOT NULL DEFAULT 'pending'
        CHECK (decision IN ('pending', 'approved', 'rejected', 'expired')),
    reason            TEXT,
    signature_digest  TEXT,
    decided_at        TIMESTAMPTZ,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (plan_id, approver_wallet)
);

CREATE INDEX IF NOT EXISTS business_succession_approvals_plan_idx
    ON business_succession_approvals (plan_id, decision);

-- Idempotent Soroban contract transaction ledger for business succession operations.
CREATE TABLE IF NOT EXISTS business_succession_transactions (
    id               UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id      UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id          UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    idempotency_key  TEXT NOT NULL UNIQUE,
    operation        TEXT NOT NULL CHECK (
        operation IN (
            'register_plan',
            'update_plan',
            'record_ping',
            'submit_guardian_approval',
            'trigger_succession',
            'execute_payout',
            'cancel_plan'
        )
    ),
    contract_id      TEXT,
    tx_hash          TEXT,
    status           TEXT NOT NULL DEFAULT 'prepared'
        CHECK (status IN ('prepared', 'simulated', 'submitted', 'confirmed', 'failed', 'timed_out')),
    attempts         INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    last_error       TEXT,
    submitted_at     TIMESTAMPTZ,
    confirmed_at     TIMESTAMPTZ,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS business_succession_transactions_plan_idx
    ON business_succession_transactions (plan_id, created_at DESC);

CREATE INDEX IF NOT EXISTS business_succession_transactions_status_idx
    ON business_succession_transactions (status, updated_at ASC)
    WHERE status IN ('prepared', 'simulated', 'submitted', 'timed_out');

-- Transactional outbox for Business Succession domain events.
-- Workers poll pending rows with `FOR UPDATE SKIP LOCKED` and fan out to webhooks / WebSockets.
CREATE TABLE IF NOT EXISTS business_succession_events (
    id               BIGSERIAL PRIMARY KEY,
    event_id         UUID NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    business_id      UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    aggregate_type   TEXT NOT NULL,
    aggregate_id     UUID NOT NULL,
    event_type       TEXT NOT NULL,
    actor_wallet     TEXT NOT NULL,
    idempotency_key  TEXT,
    payload          JSONB NOT NULL DEFAULT '{}'::jsonb,
    status           TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'published', 'failed')),
    attempts         INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at  TIMESTAMPTZ,
    published_at     TIMESTAMPTZ,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS business_succession_events_outbox_idx
    ON business_succession_events (status, next_attempt_at, id ASC)
    WHERE status = 'pending';

CREATE INDEX IF NOT EXISTS business_succession_events_business_idx
    ON business_succession_events (business_id, id DESC);
