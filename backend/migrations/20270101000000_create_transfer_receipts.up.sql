-- BE-BS-23: Asset Transfer Receipt APIs (Issue #1358)
--
-- Transfer receipts are immutable attestations that an asset successfully moved
-- from business owner to successor. A receipt is generated idempotently once a
-- transfer is confirmed:
--
-- - For **on-chain** transfers: when `business_succession_transactions.status`
--   reaches `confirmed` with a valid `tx_hash`.
-- - For **off-chain** transfers: when manual confirmation is recorded with
--   external reference documentation.
--
-- Failed, canceled, or incomplete transfers NEVER generate receipts. Receipts
-- carry cryptographic proof (tx_hash for on-chain) or external reference IDs
-- (for off-chain) and are write-once: no updates or deletions permitted.

CREATE TABLE IF NOT EXISTS business_succession_transfer_receipts (
    id                      UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    business_id             UUID NOT NULL REFERENCES businesses(id) ON DELETE RESTRICT,
    plan_id                 UUID NOT NULL REFERENCES business_succession_plans(id) ON DELETE RESTRICT,
    successor_id            UUID NOT NULL REFERENCES business_succession_successors(id) ON DELETE RESTRICT,
    asset_id                UUID NOT NULL REFERENCES business_assets(id) ON DELETE RESTRICT,
    
    -- Ledger type determines proof requirements.
    ledger_type             TEXT NOT NULL CHECK (ledger_type IN ('on_chain', 'off_chain')),
    
    -- For on-chain transfers: Soroban transaction record carrying blockchain proof.
    transaction_id          UUID REFERENCES business_succession_transactions(id) ON DELETE RESTRICT,
    transaction_hash        TEXT,
    
    -- For off-chain transfers: external reference (wire transfer ID, registry case number, etc.)
    external_reference      TEXT,
    
    -- Transfer details
    asset_name              TEXT NOT NULL,
    asset_category          TEXT NOT NULL,
    transfer_description    TEXT NOT NULL DEFAULT '',
    
    -- Successor receiving the asset
    successor_name          TEXT NOT NULL,
    successor_email         TEXT NOT NULL,
    successor_wallet        TEXT,
    
    -- Allocation at time of transfer (immutable snapshot)
    allocation_bps          INTEGER NOT NULL CHECK (allocation_bps > 0 AND allocation_bps <= 10000),
    
    -- Cryptographic proof or audit trail
    confirmation_signature  TEXT,
    confirmed_by_wallet     TEXT NOT NULL,
    
    -- Receipt lifecycle timestamps (write-once, never updated)
    confirmed_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    
    -- Data integrity constraints:
    -- 1. On-chain receipts MUST have transaction_id and transaction_hash
    -- 2. Off-chain receipts MUST have external_reference
    -- 3. Each confirmed transfer generates exactly one receipt (idempotency via unique index)
    CONSTRAINT transfer_receipts_on_chain_proof CHECK (
        (ledger_type = 'on_chain' AND transaction_id IS NOT NULL AND transaction_hash IS NOT NULL)
        OR (ledger_type = 'off_chain')
    ),
    CONSTRAINT transfer_receipts_off_chain_reference CHECK (
        (ledger_type = 'off_chain' AND external_reference IS NOT NULL)
        OR (ledger_type = 'on_chain')
    )
);

-- Idempotency: one receipt per confirmed on-chain transaction
CREATE UNIQUE INDEX IF NOT EXISTS transfer_receipts_transaction_idempotency
    ON business_succession_transfer_receipts (transaction_id)
    WHERE transaction_id IS NOT NULL;

-- Idempotency: one receipt per off-chain transfer (asset + successor combination)
CREATE UNIQUE INDEX IF NOT EXISTS transfer_receipts_offchain_idempotency
    ON business_succession_transfer_receipts (asset_id, successor_id)
    WHERE ledger_type = 'off_chain';

-- Authorization and retrieval indexes
CREATE INDEX IF NOT EXISTS transfer_receipts_business_idx
    ON business_succession_transfer_receipts (business_id, confirmed_at DESC);

CREATE INDEX IF NOT EXISTS transfer_receipts_plan_idx
    ON business_succession_transfer_receipts (plan_id, confirmed_at DESC);

CREATE INDEX IF NOT EXISTS transfer_receipts_successor_idx
    ON business_succession_transfer_receipts (successor_id, confirmed_at DESC);

CREATE INDEX IF NOT EXISTS transfer_receipts_asset_idx
    ON business_succession_transfer_receipts (asset_id, confirmed_at DESC);

COMMENT ON TABLE business_succession_transfer_receipts IS 
'Immutable transfer receipts attesting successful asset transfers from business owners to successors. Write-once, cryptographically verifiable for on-chain transfers, externally referenced for off-chain transfers.';

COMMENT ON COLUMN business_succession_transfer_receipts.transaction_hash IS 
'Stellar/Soroban transaction hash proving on-chain transfer execution. Required for on_chain ledger_type, NULL otherwise.';

COMMENT ON COLUMN business_succession_transfer_receipts.external_reference IS 
'External proof identifier for off-chain transfers: wire transfer ID, escrow case number, registry filing reference, etc. Required for off_chain ledger_type, NULL otherwise.';

COMMENT ON COLUMN business_succession_transfer_receipts.allocation_bps IS 
'Immutable snapshot of successor allocation at transfer time. Stored in receipt so historical distributions remain auditable even if plan configuration changes.';
