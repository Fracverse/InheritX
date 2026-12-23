-- An asset is held either as a share (`ownership_share_bps`) or as a number of
-- units. `identifier` is the serial number, certificate, title deed, etc.
ALTER TABLE business_assets
    ADD COLUMN quantity NUMERIC(38, 7) CHECK (quantity > 0),
    ADD COLUMN identifier TEXT NOT NULL DEFAULT '';

-- Align categories saved by the first registration form with the shared
-- category list, so they can be filtered and edited.
UPDATE business_assets SET category = 'company_shares' WHERE category = 'shares';
UPDATE business_assets SET category = 'digital_assets' WHERE category = 'digital';
