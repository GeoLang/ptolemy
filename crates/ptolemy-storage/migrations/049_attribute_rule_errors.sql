ALTER TABLE attribute_rules ADD COLUMN IF NOT EXISTS batch BOOLEAN NOT NULL DEFAULT FALSE;
UPDATE attribute_rules SET batch = TRUE WHERE rule_type = 'validation';

ALTER TABLE attribute_rules DROP CONSTRAINT IF EXISTS attribute_rules_validation_trigger_check;
ALTER TABLE attribute_rules DROP CONSTRAINT IF EXISTS attribute_rules_batch_trigger_check;
ALTER TABLE attribute_rules ADD CONSTRAINT attribute_rules_batch_trigger_check
    CHECK (batch = (trigger_event = ''));
ALTER TABLE attribute_rules DROP CONSTRAINT IF EXISTS attribute_rules_validation_batch_check;
ALTER TABLE attribute_rules ADD CONSTRAINT attribute_rules_validation_batch_check
    CHECK (rule_type <> 'validation' OR batch);
ALTER TABLE attribute_rules DROP CONSTRAINT IF EXISTS attribute_rules_constraint_batch_check;
ALTER TABLE attribute_rules ADD CONSTRAINT attribute_rules_constraint_batch_check
    CHECK (rule_type <> 'constraint' OR NOT batch);

CREATE TABLE IF NOT EXISTS attribute_rule_errors (
    id UUID PRIMARY KEY,
    rule_id UUID NOT NULL REFERENCES attribute_rules(id) ON DELETE CASCADE,
    branch_id UUID NOT NULL REFERENCES branches(id) ON DELETE CASCADE,
    feature_id UUID NOT NULL,
    feature_version_id BIGINT NOT NULL REFERENCES feature_versions(id) ON DELETE CASCADE,
    message TEXT NOT NULL,
    error_number INTEGER,
    severity INTEGER,
    geometry geometry,
    is_exception BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (rule_id, branch_id, feature_id)
);
CREATE INDEX IF NOT EXISTS attribute_rule_errors_branch_id_idx ON attribute_rule_errors (branch_id);
CREATE INDEX IF NOT EXISTS attribute_rule_errors_geometry_idx ON attribute_rule_errors USING GIST (geometry);
