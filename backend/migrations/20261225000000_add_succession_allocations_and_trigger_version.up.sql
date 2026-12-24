ALTER TABLE business_succession_plans
    ADD COLUMN IF NOT EXISTS trigger_config_version INTEGER NOT NULL DEFAULT 1,
    ADD COLUMN IF NOT EXISTS trigger_config_updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ADD CONSTRAINT business_succession_plans_trigger_version_positive
        CHECK (trigger_config_version >= 1);

CREATE TABLE IF NOT EXISTS business_succession_allocations (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plan_id UUID NOT NULL REFERENCES business_succession_plans (id) ON DELETE CASCADE,
    asset_id UUID NOT NULL REFERENCES business_assets (id) ON DELETE RESTRICT,
    successor_id UUID NOT NULL REFERENCES business_succession_successors (id) ON DELETE CASCADE,
    allocation_type TEXT NOT NULL CHECK (allocation_type IN ('percentage', 'quantity')),
    basis_points INTEGER,
    quantity NUMERIC(78, 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT business_succession_allocations_percentage_check CHECK (
        (allocation_type = 'percentage'
         AND basis_points BETWEEN 1 AND 10000
         AND quantity IS NULL)
        OR
        (allocation_type = 'quantity'
         AND quantity IS NOT NULL
         AND quantity > 0
         AND basis_points IS NULL)
    ),
    CONSTRAINT business_succession_allocations_unique_pair
        UNIQUE (plan_id, asset_id, successor_id)
);

CREATE INDEX IF NOT EXISTS business_succession_allocations_plan_id_idx
    ON business_succession_allocations (plan_id);
CREATE INDEX IF NOT EXISTS business_succession_allocations_asset_id_idx
    ON business_succession_allocations (asset_id);
CREATE INDEX IF NOT EXISTS business_succession_allocations_successor_id_idx
    ON business_succession_allocations (successor_id);

CREATE OR REPLACE FUNCTION check_business_succession_allocation_relationships()
RETURNS TRIGGER AS $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
        FROM business_succession_plans p
        JOIN business_assets a ON a.id = NEW.asset_id
        JOIN business_succession_successors s ON s.id = NEW.successor_id
        WHERE p.id = NEW.plan_id
          AND p.business_id = a.business_id
          AND s.plan_id = NEW.plan_id
          AND a.removed_at IS NULL
    ) THEN
        RAISE EXCEPTION 'allocation recipient, asset, or plan relationship is invalid';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS business_succession_allocations_check
    ON business_succession_allocations;
CREATE TRIGGER business_succession_allocations_check
    BEFORE INSERT OR UPDATE ON business_succession_allocations
    FOR EACH ROW EXECUTE FUNCTION check_business_succession_allocation_relationships();
