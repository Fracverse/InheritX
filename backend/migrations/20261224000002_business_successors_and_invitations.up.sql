CREATE TABLE IF NOT EXISTS business_succession_successors (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 160),
    email TEXT NOT NULL CHECK (email ~* '^[^[:space:]@]+@[^[:space:]@]+\.[^[:space:]@]+$'),
    wallet_address TEXT,
    relationship TEXT NOT NULL CHECK (length(btrim(relationship)) BETWEEN 1 AND 100),
    allocation_bps INTEGER NOT NULL CHECK (allocation_bps BETWEEN 100 AND 10000),
    kyc_status TEXT NOT NULL DEFAULT 'unverified' CHECK (kyc_status IN ('unverified', 'pending', 'verified', 'rejected')),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'invited', 'accepted', 'declined', 'removed')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- If the foundation migration already created the table, add the management
-- fields without replacing its compatible business/plan/allocation columns.
ALTER TABLE business_succession_successors
    ADD COLUMN IF NOT EXISTS relationship TEXT NOT NULL DEFAULT 'unspecified'
        CHECK (length(btrim(relationship)) BETWEEN 1 AND 100),
    ADD COLUMN IF NOT EXISTS status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'invited', 'accepted', 'declined', 'removed'));

CREATE UNIQUE INDEX IF NOT EXISTS business_succession_successors_email_uq
    ON business_succession_successors(plan_id, lower(email)) WHERE status <> 'removed';
CREATE INDEX IF NOT EXISTS business_succession_successors_plan_idx
    ON business_succession_successors(plan_id, created_at, id);

CREATE TABLE IF NOT EXISTS business_succession_history (
    id BIGSERIAL PRIMARY KEY,
    plan_id UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE CASCADE,
    successor_id UUID REFERENCES business_succession_successors(id) ON DELETE SET NULL,
    actor_wallet TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('created', 'updated', 'removed', 'invited', 'accepted', 'declined', 'invitation_revoked')),
    details JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS business_succession_history_plan_idx
    ON business_succession_history(plan_id, created_at DESC);

CREATE TABLE IF NOT EXISTS business_succession_invitations (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    successor_id UUID NOT NULL REFERENCES business_succession_successors(id) ON DELETE CASCADE,
    token_hash CHAR(64) NOT NULL UNIQUE,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'accepted', 'declined', 'expired', 'revoked')),
    expires_at TIMESTAMPTZ NOT NULL,
    responded_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS business_succession_invitations_pending_idx
    ON business_succession_invitations(expires_at) WHERE status = 'pending';
