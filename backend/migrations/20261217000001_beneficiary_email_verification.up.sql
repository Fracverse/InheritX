-- Add email, verification status, and verification token to beneficiaries (Issue #1129)
ALTER TABLE beneficiaries ADD COLUMN IF NOT EXISTS email TEXT NOT NULL DEFAULT '';
ALTER TABLE beneficiaries ADD COLUMN IF NOT EXISTS verification_status TEXT NOT NULL DEFAULT 'PENDING';
ALTER TABLE beneficiaries ADD COLUMN IF NOT EXISTS verification_token TEXT;

CREATE INDEX IF NOT EXISTS idx_beneficiaries_verification_token ON beneficiaries(verification_token);
