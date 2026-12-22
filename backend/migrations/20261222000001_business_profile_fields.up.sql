ALTER TABLE businesses
    ADD COLUMN description TEXT NOT NULL DEFAULT '',
    ADD COLUMN industry TEXT NOT NULL DEFAULT '',
    ADD COLUMN registration_number TEXT NOT NULL DEFAULT '',
    ADD COLUMN country TEXT NOT NULL DEFAULT '',
    ADD COLUMN address TEXT NOT NULL DEFAULT '',
    ADD COLUMN website TEXT NOT NULL DEFAULT '',
    ADD COLUMN logo_url TEXT NOT NULL DEFAULT '',
    ADD COLUMN registration_documents JSONB NOT NULL DEFAULT '[]'::jsonb,
    ADD COLUMN status TEXT NOT NULL DEFAULT 'draft'
        CHECK (status IN ('draft', 'pending', 'verified', 'rejected'));

CREATE TABLE business_plan_links (
    business_id UUID NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    plan_id UUID NOT NULL REFERENCES plans(id) ON DELETE CASCADE,
    linked_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (business_id, plan_id)
);
CREATE INDEX business_plan_links_plan_id_idx ON business_plan_links(plan_id);
