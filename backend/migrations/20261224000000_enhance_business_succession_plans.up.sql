ALTER TABLE business_succession_plans
    ADD COLUMN IF NOT EXISTS owner_account TEXT,
    ADD COLUMN IF NOT EXISTS trigger_config JSONB NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN IF NOT EXISTS contract_address TEXT,
    ADD COLUMN IF NOT EXISTS onchain_plan_id BIGINT,
    ADD COLUMN IF NOT EXISTS activated_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS version INTEGER NOT NULL DEFAULT 1;

UPDATE business_succession_plans
SET owner_account = COALESCE(owner_account, owner_wallet),
    trigger_config = CASE
        WHEN trigger_config = '{}'::jsonb THEN COALESCE(
            configuration->'triggerSettings',
            configuration->'trigger',
            '{}'::jsonb
        )
        ELSE trigger_config
    END;

ALTER TABLE business_succession_plans
    ALTER COLUMN owner_account SET NOT NULL,
    ADD CONSTRAINT business_succession_plans_owner_account_not_empty
        CHECK (length(trim(owner_account)) > 0),
    ADD CONSTRAINT business_succession_plans_onchain_plan_id_non_negative
        CHECK (onchain_plan_id IS NULL OR onchain_plan_id >= 0),
    ADD CONSTRAINT business_succession_plans_version_positive
        CHECK (version >= 1),
    ADD CONSTRAINT business_succession_plans_contract_address_not_empty
        CHECK (contract_address IS NULL OR length(trim(contract_address)) > 0);

ALTER TABLE business_succession_plans
    DROP CONSTRAINT IF EXISTS business_succession_plans_status_check;

ALTER TABLE business_succession_plans
    ADD CONSTRAINT business_succession_plans_status_check CHECK (
        status IN (
            'draft', 'submitted', 'pending', 'pending_approval',
            'active', 'paused', 'cancelled', 'rejected',
            'completed', 'expired', 'deactivated', 'triggered', 'claimable'
        )
    );

CREATE UNIQUE INDEX IF NOT EXISTS business_succession_plans_onchain_plan_id_key
    ON business_succession_plans (onchain_plan_id)
    WHERE onchain_plan_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS business_succession_plans_business_id_idx
    ON business_succession_plans (business_id);
CREATE INDEX IF NOT EXISTS business_succession_plans_owner_account_idx
    ON business_succession_plans (owner_account);
CREATE INDEX IF NOT EXISTS business_succession_plans_status_idx
    ON business_succession_plans (status);

CREATE TABLE IF NOT EXISTS business_succession_plan_assets (
    plan_id UUID NOT NULL REFERENCES business_succession_plans (id) ON DELETE CASCADE,
    asset_id UUID NOT NULL REFERENCES business_assets (id) ON DELETE RESTRICT,
    allocated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (plan_id, asset_id)
);

CREATE INDEX IF NOT EXISTS business_succession_plan_assets_asset_id_idx
    ON business_succession_plan_assets (asset_id);

CREATE OR REPLACE FUNCTION check_business_succession_plan_asset()
RETURNS TRIGGER AS $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
        FROM business_succession_plans p
        JOIN business_assets a ON a.id = NEW.asset_id
        WHERE p.id = NEW.plan_id
          AND p.business_id = a.business_id
          AND a.removed_at IS NULL
    ) THEN
        RAISE EXCEPTION 'asset % does not belong to the succession plan business',
            NEW.asset_id;
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS business_succession_plan_assets_check
    ON business_succession_plan_assets;
CREATE TRIGGER business_succession_plan_assets_check
    BEFORE INSERT OR UPDATE ON business_succession_plan_assets
    FOR EACH ROW EXECUTE FUNCTION check_business_succession_plan_asset();

CREATE TABLE IF NOT EXISTS business_succession_successors (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plan_id UUID NOT NULL REFERENCES business_succession_plans (id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    email TEXT,
    wallet_address TEXT,
    relationship TEXT NOT NULL DEFAULT '',
    allocation_bps INTEGER NOT NULL CHECK (allocation_bps BETWEEN 1 AND 10000),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT business_succession_successors_contact_check
        CHECK (email IS NOT NULL OR wallet_address IS NOT NULL),
    CONSTRAINT business_succession_successors_email_unique
        UNIQUE (plan_id, email),
    CONSTRAINT business_succession_successors_wallet_unique
        UNIQUE (plan_id, wallet_address)
);

CREATE INDEX IF NOT EXISTS business_succession_successors_plan_id_idx
    ON business_succession_successors (plan_id);

CREATE TABLE IF NOT EXISTS business_succession_approvals (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plan_id UUID NOT NULL REFERENCES business_succession_plans (id) ON DELETE CASCADE,
    approver_account TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'approved', 'rejected', 'cancelled')),
    requested_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    decided_at TIMESTAMPTZ,
    notes TEXT,
    CONSTRAINT business_succession_approvals_decision_time_check
        CHECK (
            (status = 'pending' AND decided_at IS NULL)
            OR (status <> 'pending' AND decided_at IS NOT NULL)
        )
);

CREATE INDEX IF NOT EXISTS business_succession_approvals_plan_id_idx
    ON business_succession_approvals (plan_id);
CREATE UNIQUE INDEX IF NOT EXISTS business_succession_approvals_pending_unique
    ON business_succession_approvals (plan_id, approver_account)
    WHERE status = 'pending';

CREATE OR REPLACE FUNCTION sync_business_succession_owner_account()
RETURNS TRIGGER AS $$
BEGIN
    IF NEW.owner_account IS NULL OR length(trim(NEW.owner_account)) = 0 THEN
        NEW.owner_account := NEW.owner_wallet;
    END IF;
    IF NEW.owner_wallet IS NULL OR length(trim(NEW.owner_wallet)) = 0 THEN
        NEW.owner_wallet := NEW.owner_account;
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS business_succession_owner_account_sync
    ON business_succession_plans;
CREATE TRIGGER business_succession_owner_account_sync
    BEFORE INSERT OR UPDATE ON business_succession_plans
    FOR EACH ROW EXECUTE FUNCTION sync_business_succession_owner_account();
