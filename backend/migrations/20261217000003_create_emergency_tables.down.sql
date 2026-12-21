-- Reverse only what this migration added: the audit_logs columns above.
-- Dropping the shared audit_logs table here would take the admin-management
-- feature's data with it.
ALTER TABLE audit_logs
    DROP COLUMN IF EXISTS details,
    DROP COLUMN IF EXISTS performed_by,
    DROP COLUMN IF EXISTS plan_id;

DROP TABLE IF EXISTS emergency_guardians;
DROP TABLE IF EXISTS emergency_requests;
DROP TABLE IF EXISTS emergency_access;
DROP TABLE IF EXISTS emergency_contacts;
