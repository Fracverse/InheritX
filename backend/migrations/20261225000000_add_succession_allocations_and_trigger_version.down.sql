DROP TRIGGER IF EXISTS business_succession_allocations_check
    ON business_succession_allocations;
DROP FUNCTION IF EXISTS check_business_succession_allocation_relationships();
DROP TABLE IF EXISTS business_succession_allocations;

ALTER TABLE business_succession_plans
    DROP CONSTRAINT IF EXISTS business_succession_plans_trigger_version_positive,
    DROP COLUMN IF EXISTS trigger_config_updated_at,
    DROP COLUMN IF EXISTS trigger_config_version;
