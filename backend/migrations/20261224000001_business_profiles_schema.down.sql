DROP INDEX IF EXISTS businesses_deleted_at_idx;
DROP INDEX IF EXISTS businesses_verification_status_active_idx;
DROP INDEX IF EXISTS businesses_owner_account_active_idx;
DROP INDEX IF EXISTS businesses_unique_registration_country_fallback_idx;
DROP INDEX IF EXISTS businesses_unique_registration_jurisdiction_idx;

ALTER TABLE businesses
    DROP CONSTRAINT IF EXISTS businesses_website_format_check,
    DROP CONSTRAINT IF EXISTS businesses_name_non_empty_check,
    DROP COLUMN IF EXISTS deleted_at,
    DROP COLUMN IF EXISTS updated_at,
    DROP COLUMN IF EXISTS jurisdiction,
    DROP COLUMN IF EXISTS owner_account;
