-- Revert beneficiary email verification columns
DROP INDEX IF EXISTS idx_beneficiaries_verification_token;
ALTER TABLE beneficiaries DROP COLUMN IF EXISTS verification_token;
ALTER TABLE beneficiaries DROP COLUMN IF EXISTS verification_status;
ALTER TABLE beneficiaries DROP COLUMN IF EXISTS email;
