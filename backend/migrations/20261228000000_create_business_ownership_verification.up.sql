-- Business ownership verification (issue #1310).
--
-- Evidence that the owner has authority to set up a succession plan for the
-- business, and the platform's review of it. A business without a row here has
-- not submitted anything yet.

CREATE TABLE business_ownership_verifications (
    business_id UUID PRIMARY KEY REFERENCES businesses(id) ON DELETE CASCADE,
    status TEXT NOT NULL DEFAULT 'not_submitted' CHECK (status IN (
        'not_submitted', 'submitted', 'more_information_required', 'approved', 'rejected')),
    -- The identity the evidence was submitted for. Approval stops counting when
    -- the business profile no longer matches it.
    submitted_name TEXT,
    submitted_registration_number TEXT,
    submitted_country TEXT,
    submitted_at TIMESTAMPTZ,
    reviewed_at TIMESTAMPTZ,
    reviewed_by TEXT,
    feedback TEXT,
    requested_documents TEXT[] NOT NULL DEFAULT '{}'
);

CREATE INDEX business_ownership_verifications_queue_idx
    ON business_ownership_verifications (status, submitted_at);

-- Kept apart from the metadata queries by never selecting `content` in lists.
CREATE TABLE business_ownership_documents (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    document_type TEXT NOT NULL CHECK (document_type IN (
        'registration_certificate', 'ownership_evidence', 'authorization_document',
        'additional_evidence')),
    filename TEXT NOT NULL,
    content_type TEXT NOT NULL,
    content BYTEA NOT NULL,
    uploaded_by TEXT NOT NULL,
    uploaded_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX business_ownership_documents_business_idx
    ON business_ownership_documents (business_id, uploaded_at);

CREATE TABLE business_ownership_events (
    id BIGSERIAL PRIMARY KEY,
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    actor TEXT NOT NULL CHECK (actor IN ('owner', 'reviewer')),
    actor_id TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN (
        'submitted', 'documents_requested', 'approved', 'rejected')),
    message TEXT,
    requested_documents TEXT[] NOT NULL DEFAULT '{}',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX business_ownership_events_business_idx
    ON business_ownership_events (business_id, id DESC);
