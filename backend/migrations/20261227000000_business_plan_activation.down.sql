ALTER TABLE business_succession_plans
    DROP CONSTRAINT IF EXISTS business_succession_plans_activation_proof,
    DROP COLUMN IF EXISTS configuration_hash,
    DROP COLUMN IF EXISTS activation_contract_id,
    DROP COLUMN IF EXISTS activation_tx_hash,
    DROP COLUMN IF EXISTS activated_at;
