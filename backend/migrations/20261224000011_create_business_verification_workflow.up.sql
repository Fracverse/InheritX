-- BE-BS-04: Business ownership verification workflow schema.
-- Persists verification submissions, associated ownership evidence, reviewer
-- decisions with reasons and timestamps, and an append-only verification history.

CREATE TABLE IF NOT EXISTS business_verifications (
    id                   UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id          UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    submitted_by         TEXT NOT NULL CHECK (length(trim(submitted_by)) > 0),
    status               TEXT NOT NULL DEFAULT 'submitted' CHECK (
        status IN (
            'draft',
            'submitted',
            'under_review',
            'additional_documents_required',
            'approved',
            'rejected'
        )
    ),
    submission_notes     TEXT NOT NULL DEFAULT '',
    reviewer_id          TEXT,
    decision_reason      TEXT,
    requested_documents  JSONB NOT NULL DEFAULT '[]'::jsonb,
    submitted_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    reviewed_at          TIMESTAMPTZ,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS business_verifications_business_idx
    ON business_verifications (business_id, created_at DESC);

CREATE INDEX IF NOT EXISTS business_verifications_status_idx
    ON business_verifications (status, updated_at DESC);

-- Evidence records attached to a verification submission and associated with the business.
CREATE TABLE IF NOT EXISTS business_verification_evidence (
    id               UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    verification_id  UUID NOT NULL REFERENCES business_verifications(id) ON DELETE CASCADE,
    business_id      UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    document_id      UUID,
    evidence_type    TEXT NOT NULL CHECK (
        evidence_type IN (
            'certificate_of_incorporation',
            'shareholder_register',
            'board_resolution',
            'tax_registration',
            'government_id',
            'other'
        )
    ),
    label            TEXT NOT NULL CHECK (length(trim(label)) > 0),
    reference_url    TEXT NOT NULL DEFAULT '',
    submitted_by     TEXT NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS business_verification_evidence_verification_idx
    ON business_verification_evidence (verification_id, created_at ASC);

CREATE INDEX IF NOT EXISTS business_verification_evidence_business_idx
    ON business_verification_evidence (business_id, created_at DESC);

-- Append-only audit history of all submissions, document requests, and reviewer decisions.
CREATE TABLE IF NOT EXISTS business_verification_history (
    id                   BIGSERIAL PRIMARY KEY,
    verification_id      UUID NOT NULL REFERENCES business_verifications(id) ON DELETE CASCADE,
    business_id          UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    action               TEXT NOT NULL CHECK (
        action IN (
            'submitted',
            'resubmitted',
            'review_started',
            'additional_documents_requested',
            'approved',
            'rejected'
        )
    ),
    actor_id             TEXT NOT NULL,
    actor_type           TEXT NOT NULL CHECK (actor_type IN ('business_member', 'reviewer')),
    from_status          TEXT,
    to_status            TEXT NOT NULL,
    reason               TEXT,
    requested_documents  JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS business_verification_history_verification_idx
    ON business_verification_history (verification_id, id DESC);

CREATE INDEX IF NOT EXISTS business_verification_history_business_idx
    ON business_verification_history (business_id, id DESC);
