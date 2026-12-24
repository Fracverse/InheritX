CREATE TABLE business_succession_guardians (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    wallet_address TEXT NOT NULL CHECK (length(btrim(wallet_address)) > 0),
    name TEXT NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 160),
    email TEXT NOT NULL CHECK (email ~* '^[^[:space:]@]+@[^[:space:]@]+\.[^[:space:]@]+$'),
    phone TEXT,
    responsibility TEXT NOT NULL CHECK (length(btrim(responsibility)) BETWEEN 1 AND 500),
    invitation_status TEXT NOT NULL DEFAULT 'pending'
        CHECK (invitation_status IN ('pending', 'accepted', 'declined', 'revoked')),
    invited_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    accepted_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX business_succession_guardians_wallet_uq
    ON business_succession_guardians (plan_id, lower(wallet_address))
    WHERE invitation_status <> 'revoked';
CREATE INDEX business_succession_guardians_plan_idx
    ON business_succession_guardians (business_id, plan_id, created_at);

CREATE TABLE business_succession_guardian_history (
    id BIGSERIAL PRIMARY KEY,
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    guardian_id UUID,
    actor_wallet TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('added', 'updated', 'removed', 'invitation_accepted')),
    details JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX business_succession_guardian_history_plan_idx
    ON business_succession_guardian_history (plan_id, created_at DESC);

CREATE TABLE business_succession_approval_requests (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    created_by TEXT NOT NULL,
    required_approvals INTEGER NOT NULL CHECK (required_approvals BETWEEN 1 AND 10),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'approved', 'rejected', 'expired', 'cancelled')),
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    completed_at TIMESTAMPTZ
);
CREATE UNIQUE INDEX business_succession_one_pending_approval_request_idx
    ON business_succession_approval_requests (plan_id)
    WHERE status = 'pending';
CREATE INDEX business_succession_approval_requests_plan_idx
    ON business_succession_approval_requests (business_id, plan_id, created_at DESC);

ALTER TABLE business_succession_approvals
    DROP CONSTRAINT IF EXISTS business_succession_approvals_plan_id_approver_wallet_key,
    ADD COLUMN request_id UUID REFERENCES business_succession_approval_requests(id) ON DELETE CASCADE,
    ADD COLUMN expires_at TIMESTAMPTZ;

CREATE UNIQUE INDEX business_succession_approvals_request_guardian_uq
    ON business_succession_approvals (request_id, lower(approver_wallet))
    WHERE request_id IS NOT NULL;
CREATE INDEX business_succession_approvals_request_decision_idx
    ON business_succession_approvals (request_id, decision);

CREATE TABLE business_succession_check_ins (
    id BIGSERIAL PRIMARY KEY,
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    linked_plan_id UUID NOT NULL REFERENCES plans(id) ON DELETE CASCADE,
    owner_wallet TEXT NOT NULL,
    event_type TEXT NOT NULL CHECK (event_type IN ('check_in', 'missed', 'recovered')),
    source_last_ping BIGINT NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (linked_plan_id, event_type, source_last_ping)
);
CREATE UNIQUE INDEX business_succession_linked_core_plan_uq
    ON business_succession_plans (linked_plan_id)
    WHERE linked_plan_id IS NOT NULL;
CREATE INDEX business_succession_check_ins_plan_idx
    ON business_succession_check_ins (business_id, plan_id, recorded_at DESC);

CREATE TABLE business_plan_activation_attempts (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plan_id UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    owner_wallet TEXT NOT NULL,
    transaction_hash TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'confirmed', 'failed')),
    failure_reason TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (plan_id, transaction_hash)
);
CREATE INDEX business_plan_activation_attempts_plan_idx
    ON business_plan_activation_attempts (plan_id, created_at DESC);
