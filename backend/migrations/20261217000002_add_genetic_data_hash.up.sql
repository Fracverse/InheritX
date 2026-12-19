-- Add encrypted genetic data hash column to plans table.
ALTER TABLE plans
ADD COLUMN IF NOT EXISTS genetic_data_hash TEXT;

CREATE INDEX IF NOT EXISTS idx_plans_genetic_data_hash ON plans(genetic_data_hash);
