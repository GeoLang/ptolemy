CREATE TABLE IF NOT EXISTS rule_checks (
    id UUID PRIMARY KEY,
    created_by TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS rule_check_operations (
    check_id UUID NOT NULL REFERENCES rule_checks(id) ON DELETE CASCADE,
    position BIGSERIAL,
    branch_id UUID NOT NULL REFERENCES branches(id) ON DELETE CASCADE,
    operation JSONB NOT NULL,
    PRIMARY KEY (check_id, position)
);
