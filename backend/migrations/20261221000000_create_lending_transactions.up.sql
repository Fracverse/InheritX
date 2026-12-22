-- Records wallet-authorised lending operations for the API histories (issue #1270).
CREATE TABLE lending_transactions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    wallet_address TEXT NOT NULL,
    asset TEXT NOT NULL,
    tx_type TEXT NOT NULL CHECK (tx_type IN ('DEPOSIT', 'WITHDRAW')),
    amount NUMERIC(38, 0) NOT NULL CHECK (amount > 0),
    shares NUMERIC(38, 0) NOT NULL CHECK (shares > 0),
    tx_hash TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL DEFAULT 'COMPLETED'
        CHECK (status IN ('PENDING', 'COMPLETED', 'FAILED')),
    created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_lending_transactions_wallet_asset
    ON lending_transactions(wallet_address, asset, created_at DESC);
