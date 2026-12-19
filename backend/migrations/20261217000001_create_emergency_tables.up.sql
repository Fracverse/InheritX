-- Emergency access tables for the /api/emergency/* backend API.
CREATE TABLE emergency_contacts (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plan_id UUID NOT NULL REFERENCES plans(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    email TEXT NOT NULL,
    wallet_address TEXT NOT NULL,
    added_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
);

CREATE TABLE emergency_access (
    plan_id UUID PRIMARY KEY REFERENCES plans(id) ON DELETE CASCADE,
    is_active BOOLEAN NOT NULL DEFAULT FALSE,
    activated_by TEXT,
    activated_at TIMESTAMP WITH TIME ZONE,
    expires_at TIMESTAMP WITH TIME ZONE,
    cooldown_until TIMESTAMP WITH TIME ZONE,
    withdrawal_limit_percent INTEGER NOT NULL DEFAULT 100
);

CREATE TABLE emergency_requests (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plan_id UUID NOT NULL REFERENCES plans(id) ON DELETE CASCADE,
    requester_address TEXT NOT NULL,
    requester_name TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'PENDING',
    created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
    approvals_count INTEGER NOT NULL DEFAULT 0,
    threshold_required INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE emergency_guardians (
    plan_id UUID NOT NULL REFERENCES plans(id) ON DELETE CASCADE,
    wallet_address TEXT NOT NULL,
    is_approved BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (plan_id, wallet_address)
);

CREATE TABLE IF NOT EXISTS audit_logs (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plan_id UUID REFERENCES plans(id) ON DELETE SET NULL,
    action TEXT NOT NULL,
    performed_by TEXT NOT NULL,
    timestamp TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
    details TEXT
);

CREATE INDEX IF NOT EXISTS idx_audit_logs_plan ON audit_logs(plan_id);
CREATE INDEX IF NOT EXISTS idx_emergency_requests_plan ON emergency_requests(plan_id);
