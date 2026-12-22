-- BE-BS-02: Complete persistent schema for business profiles registered on InheritX.
-- Extends `businesses` with owner_account, jurisdiction, updated_at, soft-delete
-- (`deleted_at`), field constraints, duplicate-registration guards, and query indexes.

ALTER TABLE businesses
    ADD COLUMN IF NOT EXISTS owner_account TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS jurisdiction TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ADD COLUMN IF NOT EXISTS deleted_at TIMESTAMPTZ;

-- Backfill `owner_account` from existing owner rows in `business_collaborators`.
UPDATE businesses b
SET owner_account = c.wallet_address
FROM business_collaborators c
WHERE c.business_id = b.id
  AND c.role = 'owner'
  AND b.owner_account = '';

-- Backfill `jurisdiction` from `country` when jurisdiction is not yet populated.
UPDATE businesses
SET jurisdiction = country
WHERE jurisdiction = ''
  AND country <> '';

-- Required field & format constraints.
ALTER TABLE businesses
    DROP CONSTRAINT IF EXISTS businesses_name_non_empty_check,
    DROP CONSTRAINT IF EXISTS businesses_website_format_check;

ALTER TABLE businesses
    ADD CONSTRAINT businesses_name_non_empty_check
        CHECK (length(trim(name)) > 0),
    ADD CONSTRAINT businesses_website_format_check
        CHECK (website = '' OR website ~ '^https?://');

-- Duplicate registration handling:
-- Active (non-deleted) businesses cannot share the same normalized registration
-- number within the same jurisdiction. Drafts with empty registration numbers
-- are allowed, and soft-deleted businesses release their registration number.
CREATE UNIQUE INDEX IF NOT EXISTS businesses_unique_registration_jurisdiction_idx
    ON businesses (lower(trim(jurisdiction)), lower(trim(registration_number)))
    WHERE deleted_at IS NULL
      AND length(trim(registration_number)) > 0
      AND length(trim(jurisdiction)) > 0;

CREATE UNIQUE INDEX IF NOT EXISTS businesses_unique_registration_country_fallback_idx
    ON businesses (lower(trim(country)), lower(trim(registration_number)))
    WHERE deleted_at IS NULL
      AND length(trim(registration_number)) > 0
      AND length(trim(country)) > 0
      AND length(trim(jurisdiction)) = 0;

-- Indexes for owner and verification status queries.
CREATE INDEX IF NOT EXISTS businesses_owner_account_active_idx
    ON businesses (owner_account, created_at DESC)
    WHERE deleted_at IS NULL AND length(trim(owner_account)) > 0;

CREATE INDEX IF NOT EXISTS businesses_verification_status_active_idx
    ON businesses (status, updated_at DESC)
    WHERE deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS businesses_deleted_at_idx
    ON businesses (deleted_at)
    WHERE deleted_at IS NOT NULL;
