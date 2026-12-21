-- AI recommendation and projection tables (issue #1271)

CREATE TABLE IF NOT EXISTS ai_recommendations (
    id                       UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    plan_id                  BIGINT       NOT NULL,
    plan_owner_address       TEXT         NOT NULL,
    recommended_allocations  JSONB        NOT NULL DEFAULT '[]',
    confidence_score         DOUBLE PRECISION NOT NULL DEFAULT 0,
    expected_return          DOUBLE PRECISION NOT NULL DEFAULT 0,
    risk_score               DOUBLE PRECISION NOT NULL DEFAULT 0,
    reasoning                TEXT         NOT NULL DEFAULT '',
    generated_at             TIMESTAMPTZ  NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS ai_recommendations_plan_id_generated_at
    ON ai_recommendations (plan_id, generated_at DESC);

CREATE TABLE IF NOT EXISTS ai_recommendation_responses (
    recommendation_id  UUID        PRIMARY KEY REFERENCES ai_recommendations(id) ON DELETE CASCADE,
    plan_id            BIGINT      NOT NULL,
    action             TEXT        NOT NULL CHECK (action IN ('accept', 'reject')),
    reason             TEXT,
    applied_at         TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
