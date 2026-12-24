DROP TRIGGER IF EXISTS business_succession_owner_account_sync ON business_succession_plans;
DROP FUNCTION IF EXISTS sync_business_succession_owner_account();

DROP TABLE IF EXISTS business_succession_approvals;
DROP TABLE IF EXISTS business_succession_successors;

DROP TRIGGER IF EXISTS business_succession_plan_assets_check ON business_succession_plan_assets;
DROP FUNCTION IF EXISTS check_business_succession_plan_asset();
DROP TABLE IF EXISTS business_succession_plan_assets;

DROP INDEX IF EXISTS business_succession_plans_status_idx;
DROP INDEX IF EXISTS business_succession_plans_owner_account_idx;
DROP INDEX IF EXISTS business_succession_plans_business_id_idx;
DROP INDEX IF EXISTS business_succession_plans_onchain_plan_id_key;

ALTER TABLE business_succession_plans
    DROP CONSTRAINT IF EXISTS business_succession_plans_status_check,
    DROP CONSTRAINT IF EXISTS business_succession_plans_contract_address_not_empty,
    DROP CONSTRAINT IF EXISTS business_succession_plans_version_positive,
    DROP CONSTRAINT IF EXISTS business_succession_plans_onchain_plan_id_non_negative,
    DROP CONSTRAINT IF EXISTS business_succession_plans_owner_account_not_empty;

UPDATE business_succession_plans
SET status = CASE
    WHEN status IN ('draft', 'pending', 'pending_approval', 'rejected') THEN 'submitted'
    WHEN status IN ('paused', 'active', 'triggered', 'claimable') THEN 'active'
    ELSE 'cancelled'
END;

ALTER TABLE business_succession_plans
    DROP COLUMN IF EXISTS version,
    DROP COLUMN IF EXISTS activated_at,
    DROP COLUMN IF EXISTS onchain_plan_id,
    DROP COLUMN IF EXISTS contract_address,
    DROP COLUMN IF EXISTS trigger_config,
    DROP COLUMN IF EXISTS owner_account;

ALTER TABLE business_succession_plans
    ADD CONSTRAINT business_succession_plans_status_check
        CHECK (status IN ('submitted', 'active', 'cancelled'));
