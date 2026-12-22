ALTER TABLE businesses
    DROP COLUMN logo_document_id,
    DROP COLUMN updated_at;

DELETE FROM kyc_documents WHERE document_type IN ('business_registration', 'business_logo');
ALTER TABLE kyc_documents DROP CONSTRAINT kyc_documents_document_type_check;
ALTER TABLE kyc_documents ADD CONSTRAINT kyc_documents_document_type_check
    CHECK (document_type IN ('id', 'address_proof', 'selfie'));
