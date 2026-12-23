-- Valuation history, controlled plan amendments/cancellation, and worker evaluations.

CREATE TABLE IF NOT EXISTS business_asset_valuations (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    asset_id UUID NOT NULL REFERENCES business_assets(id) ON DELETE CASCADE,
    amount NUMERIC(24,2) NOT NULL CHECK (amount >= 0),
    currency TEXT NOT NULL CHECK (
        length(currency) = 3
        AND currency = upper(currency)
        AND currency ~ '^[A-Z]{3}$'
    ),
    valuation_date TIMESTAMPTZ NOT NULL,
    source TEXT NOT NULL CHECK (length(trim(source)) > 0),
    verification_status TEXT NOT NULL DEFAULT 'owner_declared'
        CHECK (verification_status IN ('owner_declared', 'independently_verified')),
    supporting_document_ids JSONB NOT NULL DEFAULT '[]'::jsonb,
    recorded_by TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS business_asset_valuations_asset_idx
    ON business_asset_valuations(asset_id, valuation_date DESC);

CREATE TABLE IF NOT EXISTS business_succession_amendments (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    version INTEGER NOT NULL CHECK (version >= 1),
    previous_configuration JSONB NOT NULL,
    proposed_configuration JSONB NOT NULL,
    changed_fields JSONB NOT NULL DEFAULT '[]'::jsonb,
    status TEXT NOT NULL DEFAULT 'proposed'
        CHECK (status IN ('proposed', 'pending_approval', 'submitted', 'applied', 'rejected', 'failed')),
    requires_owner_signature BOOLEAN NOT NULL DEFAULT FALSE,
    required_approvals INTEGER NOT NULL DEFAULT 0 CHECK (required_approvals >= 0),
    transaction_id UUID REFERENCES business_succession_transactions(id) ON DELETE SET NULL,
    actor_wallet TEXT NOT NULL,
    reason TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(plan_id, version)
);

CREATE TABLE IF NOT EXISTS business_succession_cancellations (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    reason TEXT NOT NULL CHECK (length(trim(reason)) > 0),
    actor_wallet TEXT NOT NULL,
    transaction_id UUID REFERENCES business_succession_transactions(id) ON DELETE SET NULL,
    tx_hash TEXT,
    status TEXT NOT NULL DEFAULT 'prepared'
        CHECK (status IN ('prepared', 'submitted', 'confirmed', 'failed')),
    confirmed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS business_succession_cancellations_plan_idx
    ON business_succession_cancellations(plan_id, created_at DESC);

CREATE TABLE IF NOT EXISTS business_succession_evaluations (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    evaluation_key TEXT NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN ('eligible', 'ineligible', 'error')),
    eligible BOOLEAN NOT NULL,
    reason TEXT NOT NULL,
    details JSONB NOT NULL DEFAULT '{}'::jsonb,
    queued BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(plan_id, evaluation_key)
);

CREATE INDEX IF NOT EXISTS business_succession_evaluations_plan_idx
    ON business_succession_evaluations(plan_id, created_at DESC);
