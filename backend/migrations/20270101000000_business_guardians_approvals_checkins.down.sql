DROP TABLE IF EXISTS business_plan_activation_attempts;
DROP TABLE IF EXISTS business_succession_check_ins;
DROP INDEX IF EXISTS business_succession_linked_core_plan_uq;

DROP INDEX IF EXISTS business_succession_approvals_request_decision_idx;
DROP INDEX IF EXISTS business_succession_approvals_request_guardian_uq;
ALTER TABLE business_succession_approvals
    DROP COLUMN IF EXISTS expires_at,
    DROP COLUMN IF EXISTS request_id,
    ADD CONSTRAINT business_succession_approvals_plan_id_approver_wallet_key
        UNIQUE (plan_id, approver_wallet);
DROP TABLE IF EXISTS business_succession_approval_requests;

DROP TABLE IF EXISTS business_succession_guardian_history;
DROP INDEX IF EXISTS business_succession_guardians_plan_idx;
DROP INDEX IF EXISTS business_succession_guardians_wallet_uq;
DROP TABLE IF EXISTS business_succession_guardians;
