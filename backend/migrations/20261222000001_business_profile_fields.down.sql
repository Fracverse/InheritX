DROP TABLE IF EXISTS business_plan_links;

ALTER TABLE businesses
    DROP COLUMN status,
    DROP COLUMN registration_documents,
    DROP COLUMN logo_url,
    DROP COLUMN website,
    DROP COLUMN address,
    DROP COLUMN country,
    DROP COLUMN registration_number,
    DROP COLUMN industry,
    DROP COLUMN description;
