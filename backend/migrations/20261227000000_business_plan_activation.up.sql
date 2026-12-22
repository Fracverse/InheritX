-- Proof of on-chain activation for Business Succession plans (issue #1312).
ALTER TABLE business_succession_plans
    ADD COLUMN activated_at TIMESTAMPTZ,
    ADD COLUMN activation_tx_hash TEXT UNIQUE,
    ADD COLUMN activation_contract_id TEXT,
    ADD COLUMN configuration_hash TEXT;

-- A plan is never active without the transaction that activated it. NOT VALID:
-- applies to every write from here on without re-checking older rows.
ALTER TABLE business_succession_plans
    ADD CONSTRAINT business_succession_plans_activation_proof CHECK (
        status <> 'active'
        OR (activated_at IS NOT NULL AND activation_tx_hash IS NOT NULL
            AND activation_contract_id IS NOT NULL AND configuration_hash IS NOT NULL)
    ) NOT VALID;
