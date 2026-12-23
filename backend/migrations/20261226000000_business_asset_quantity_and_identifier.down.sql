UPDATE business_assets SET category = 'shares' WHERE category = 'company_shares';
UPDATE business_assets SET category = 'digital' WHERE category = 'digital_assets';

ALTER TABLE business_assets
    DROP COLUMN identifier,
    DROP COLUMN quantity;
