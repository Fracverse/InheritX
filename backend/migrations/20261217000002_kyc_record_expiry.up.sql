-- Add expires_at to kyc_records for annual re-verification (Issue #1120)
ALTER TABLE kyc_records ADD COLUMN IF NOT EXISTS expires_at TIMESTAMP WITH TIME ZONE;

CREATE INDEX IF NOT EXISTS idx_kyc_records_expires_at ON kyc_records(expires_at) WHERE status = 'approved';
