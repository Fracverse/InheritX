-- Business profile completion (issues #1300, #1301, #1302).

-- Business uploads were rejected by this constraint, which predates them.
ALTER TABLE kyc_documents DROP CONSTRAINT kyc_documents_document_type_check;
ALTER TABLE kyc_documents ADD CONSTRAINT kyc_documents_document_type_check
    CHECK (document_type IN ('id', 'address_proof', 'selfie', 'business_registration', 'business_logo'));

ALTER TABLE businesses
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS logo_document_id UUID REFERENCES kyc_documents (id) ON DELETE SET NULL;
UPDATE businesses SET updated_at = created_at;
ALTER TABLE businesses
    ALTER COLUMN updated_at SET DEFAULT NOW(),
    ALTER COLUMN updated_at SET NOT NULL;
