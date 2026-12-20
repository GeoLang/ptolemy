ALTER TABLE attribute_rules ADD COLUMN IF NOT EXISTS subtype_codes INTEGER[];
ALTER TABLE attribute_rules ADD COLUMN IF NOT EXISTS triggering_fields TEXT[];
ALTER TABLE attribute_rules ADD COLUMN IF NOT EXISTS is_editable BOOLEAN NOT NULL DEFAULT TRUE;
ALTER TABLE attribute_rules ADD COLUMN IF NOT EXISTS error_number INTEGER;
ALTER TABLE attribute_rules ADD COLUMN IF NOT EXISTS severity INTEGER;
ALTER TABLE attribute_rules ADD COLUMN IF NOT EXISTS description TEXT;

UPDATE attribute_rules SET trigger_event = '' WHERE rule_type = 'validation';

DO $$
DECLARE
    bad RECORD;
BEGIN
    SELECT dataset_id, name INTO bad FROM attribute_rules
     GROUP BY dataset_id, name HAVING count(*) > 1 LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'dataset % has two attribute rules named %', bad.dataset_id, bad.name;
    END IF;

    SELECT dataset_id, name, rule_type INTO bad FROM attribute_rules
     WHERE rule_type NOT IN ('calculation', 'constraint', 'validation') LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'dataset % attribute rule % has rule_type %, not calculation, constraint or validation',
            bad.dataset_id, bad.name, bad.rule_type;
    END IF;

    SELECT dataset_id, name, trigger_event INTO bad FROM attribute_rules
     WHERE rule_type <> 'validation'
       AND (trigger_event = ''
            OR NOT string_to_array(trigger_event, ',') <@ ARRAY['insert', 'update', 'delete'])
     LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'dataset % attribute rule % has trigger_event ''%'', not a comma-separated list of insert, update and delete',
            bad.dataset_id, bad.name, bad.trigger_event;
    END IF;
END $$;

ALTER TABLE attribute_rules DROP CONSTRAINT IF EXISTS attribute_rules_severity_check;
ALTER TABLE attribute_rules ADD CONSTRAINT attribute_rules_severity_check
    CHECK (severity BETWEEN 1 AND 5);
ALTER TABLE attribute_rules DROP CONSTRAINT IF EXISTS attribute_rules_rule_type_check;
ALTER TABLE attribute_rules ADD CONSTRAINT attribute_rules_rule_type_check
    CHECK (rule_type IN ('calculation', 'constraint', 'validation'));
ALTER TABLE attribute_rules DROP CONSTRAINT IF EXISTS attribute_rules_validation_trigger_check;
ALTER TABLE attribute_rules ADD CONSTRAINT attribute_rules_validation_trigger_check
    CHECK ((rule_type = 'validation') = (trigger_event = ''));
ALTER TABLE attribute_rules DROP CONSTRAINT IF EXISTS attribute_rules_trigger_event_check;
ALTER TABLE attribute_rules ADD CONSTRAINT attribute_rules_trigger_event_check
    CHECK (trigger_event = '' OR string_to_array(trigger_event, ',') <@ ARRAY['insert', 'update', 'delete']);
ALTER TABLE attribute_rules DROP CONSTRAINT IF EXISTS attribute_rules_dataset_id_name_key;
ALTER TABLE attribute_rules ADD CONSTRAINT attribute_rules_dataset_id_name_key
    UNIQUE (dataset_id, name);

UPDATE attribute_rules SET enabled = FALSE;

ALTER TABLE rule_checks ADD COLUMN IF NOT EXISTS skip_calculation_rules BOOLEAN NOT NULL DEFAULT FALSE;
