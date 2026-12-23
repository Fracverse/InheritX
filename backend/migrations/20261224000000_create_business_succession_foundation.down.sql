DROP TABLE IF EXISTS business_succession_events;
DROP TABLE IF EXISTS business_succession_transactions;
DROP TABLE IF EXISTS business_succession_approvals;
DROP TABLE IF EXISTS business_succession_successors;

DROP INDEX IF EXISTS business_succession_plans_linked_plan_idx;
DROP INDEX IF EXISTS business_succession_plans_business_id_idx;

ALTER TABLE business_succession_plans
    DROP CONSTRAINT IF EXISTS business_succession_plans_status_check,
    DROP COLUMN IF EXISTS required_approvals,
    DROP COLUMN IF EXISTS on_chain_plan_id,
    DROP COLUMN IF EXISTS linked_plan_id;

ALTER TABLE business_succession_plans
    ADD CONSTRAINT business_succession_plans_status_check
        CHECK (status IN ('submitted', 'active', 'cancelled'));
