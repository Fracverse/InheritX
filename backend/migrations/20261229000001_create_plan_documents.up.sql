-- Succession-plan document centre. A document is a titled, categorised entry;
-- each upload adds an immutable, numbered version. The bytes live in
-- PLAN_DOCUMENT_STORAGE_DIR.

CREATE TABLE IF NOT EXISTS plan_documents (
    id UUID PRIMARY KEY,
    plan_id UUID NOT NULL REFERENCES plans (id) ON DELETE CASCADE,
    category TEXT NOT NULL CHECK (
        category IN ('registration', 'ownership_evidence', 'asset_supporting', 'succession_agreement')
    ),
    title TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS plan_documents_plan_id_idx ON plan_documents (plan_id);

CREATE TABLE IF NOT EXISTS plan_document_versions (
    id UUID PRIMARY KEY,
    document_id UUID NOT NULL REFERENCES plan_documents (id) ON DELETE CASCADE,
    version INTEGER NOT NULL CHECK (version > 0),
    filename TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size_bytes BIGINT NOT NULL CHECK (size_bytes > 0),
    sha256 TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'processing'
        CHECK (status IN ('processing', 'available', 'failed')),
    failure_reason TEXT,
    storage_path TEXT,
    uploaded_by TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (document_id, version),
    CHECK (status <> 'available' OR storage_path IS NOT NULL)
);

-- Wallets, besides the plan owner, allowed to read a document. Grants are
-- explicit rather than derived from `beneficiaries` or `emergency_guardians`,
-- so editing those tables never exposes a document.
CREATE TABLE IF NOT EXISTS plan_document_grants (
    document_id UUID NOT NULL REFERENCES plan_documents (id) ON DELETE CASCADE,
    wallet_address TEXT NOT NULL,
    PRIMARY KEY (document_id, wallet_address)
);
