-- Assets held by a business, their supporting documents and the
-- succession plans they are assigned to.
--
-- Registration here is a record-keeping act only: it neither creates nor
-- proves legal title. `declared_legal_owner` is therefore the registrant's own
-- statement, and `verification_status` tracks review of the evidence supplied.

CREATE TABLE IF NOT EXISTS business_assets (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id UUID NOT NULL REFERENCES businesses (id) ON DELETE RESTRICT,
    -- Wallet that registered the asset. Informational: access follows the
    -- caller's role in the business.
    registered_by TEXT NOT NULL,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    category TEXT NOT NULL CHECK (length(trim(category)) > 0),
    description TEXT NOT NULL DEFAULT '',
    declared_legal_owner TEXT,
    ownership_share_bps INTEGER
        CHECK (ownership_share_bps BETWEEN 0 AND 10000),
    estimated_value NUMERIC(24, 2) CHECK (estimated_value >= 0),
    currency TEXT,
    valued_at TIMESTAMPTZ,
    ledger_type TEXT NOT NULL CHECK (ledger_type IN ('on_chain', 'off_chain')),
    network TEXT,
    contract_address TEXT,
    verification_status TEXT NOT NULL DEFAULT 'unverified'
        CHECK (verification_status IN ('unverified', 'pending', 'verified', 'rejected')),
    verified_at TIMESTAMPTZ,
    transfer_restrictions TEXT[] NOT NULL DEFAULT '{}',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- Removal is a soft delete so documents and plan history stay auditable.
    -- Anything assigning an asset to a plan must reject rows with this set.
    removed_at TIMESTAMPTZ,
    CONSTRAINT business_assets_value_has_currency
        CHECK (estimated_value IS NULL OR currency IS NOT NULL),
    -- An on-chain asset must say where it lives; an off-chain asset must not
    -- carry a chain reference that would make it look tokenised.
    CONSTRAINT business_assets_ledger_reference CHECK (
        (ledger_type = 'on_chain' AND network IS NOT NULL AND contract_address IS NOT NULL)
        OR (ledger_type = 'off_chain' AND network IS NULL AND contract_address IS NULL)
    )
);

CREATE INDEX IF NOT EXISTS business_assets_business_id_idx
    ON business_assets (business_id);

CREATE TABLE IF NOT EXISTS business_asset_documents (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    asset_id UUID NOT NULL REFERENCES business_assets (id) ON DELETE RESTRICT,
    document_type TEXT NOT NULL,
    filename TEXT NOT NULL,
    content_type TEXT NOT NULL,
    content BYTEA NOT NULL,
    uploaded_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS business_asset_documents_asset_id_idx
    ON business_asset_documents (asset_id);

CREATE TABLE IF NOT EXISTS business_asset_plans (
    asset_id UUID NOT NULL REFERENCES business_assets (id) ON DELETE RESTRICT,
    plan_id UUID NOT NULL REFERENCES plans (id) ON DELETE CASCADE,
    assigned_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (asset_id, plan_id)
);

CREATE INDEX IF NOT EXISTS business_asset_plans_plan_id_idx
    ON business_asset_plans (plan_id);
