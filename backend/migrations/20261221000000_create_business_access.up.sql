-- Business collaborator access management for succession information.

CREATE TABLE businesses (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name        TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Collaborators are identified by the canonical G... form of their wallet, the
-- identity request signatures prove. Revoked rows are kept; re-inviting the
-- same wallet creates a new row.
CREATE TABLE business_collaborators (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id     UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    wallet_address  TEXT NOT NULL,
    role            TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'editor', 'viewer')),
    status          TEXT NOT NULL CHECK (status IN ('pending', 'active', 'revoked')),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX business_collaborators_current_wallet_idx
    ON business_collaborators (business_id, wallet_address) WHERE status <> 'revoked';
CREATE UNIQUE INDEX business_collaborators_one_owner_idx
    ON business_collaborators (business_id) WHERE role = 'owner';
CREATE INDEX business_collaborators_wallet_idx
    ON business_collaborators (wallet_address) WHERE status <> 'revoked';

-- Access-change history. Names and wallets are snapshots taken at the time of
-- the change.
CREATE TABLE business_access_events (
    id             BIGSERIAL PRIMARY KEY,
    business_id    UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    action         TEXT NOT NULL CHECK (action IN (
                       'business_created', 'invited', 'invitation_accepted',
                       'invitation_cancelled', 'role_changed', 'access_revoked')),
    actor_name     TEXT NOT NULL,
    actor_wallet   TEXT NOT NULL,
    target_name    TEXT NOT NULL,
    target_wallet  TEXT NOT NULL,
    previous_role  TEXT,
    new_role       TEXT,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX business_access_events_business_idx
    ON business_access_events (business_id, id DESC);
