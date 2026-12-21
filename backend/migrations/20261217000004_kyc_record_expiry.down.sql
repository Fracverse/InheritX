-- Revert kyc_records expiry column
DROP INDEX IF EXISTS idx_kyc_records_expires_at;
ALTER TABLE kyc_records DROP COLUMN IF EXISTS expires_at;
