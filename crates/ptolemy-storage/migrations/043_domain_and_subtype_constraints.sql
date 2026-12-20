DO $$
DECLARE
    bad RECORD;
BEGIN
    SELECT dataset_id, name INTO bad FROM domains
     GROUP BY dataset_id, name HAVING count(*) > 1 LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'dataset % has two domains named %', bad.dataset_id, bad.name;
    END IF;

    SELECT dataset_id, name INTO bad FROM domains
     WHERE domain_type NOT IN ('coded_value', 'range')
        OR field_type NOT IN ('string', 'integer', 'float', 'date')
     LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'dataset % domain % has an unknown domain_type or field_type', bad.dataset_id, bad.name;
    END IF;

    SELECT d.dataset_id, d.name INTO bad FROM domains d
     WHERE d.domain_type = 'coded_value'
       AND CASE WHEN jsonb_typeof(d.coded_values) = 'array' THEN EXISTS (
               SELECT 1 FROM jsonb_array_elements(d.coded_values) v
                WHERE jsonb_typeof(v) <> 'object'
                   OR jsonb_typeof(v->'name') IS DISTINCT FROM 'string'
                   OR NOT CASE d.field_type
                          WHEN 'string' THEN jsonb_typeof(v->'code') IS NOT DISTINCT FROM 'string'
                          WHEN 'integer' THEN jsonb_typeof(v->'code') IS NOT DISTINCT FROM 'number'
                                              AND (v->>'code') ~ '^-?[0-9]+$'
                          ELSE jsonb_typeof(v->'code') IS NOT DISTINCT FROM 'number'
                          END)
           ELSE TRUE END
     LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'dataset % coded domain % needs coded_values as [{"code": .., "name": ..}] with codes of its field_type', bad.dataset_id, bad.name;
    END IF;

    SELECT dataset_id, name INTO bad FROM domains
     WHERE domain_type = 'range' AND field_type <> 'date'
       AND (range_min IS NULL OR range_max IS NULL OR range_min > range_max)
     LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'dataset % range domain % needs range_min at most range_max', bad.dataset_id, bad.name;
    END IF;

    SELECT dataset_id, code INTO bad FROM subtypes
     GROUP BY dataset_id, code HAVING count(*) > 1 LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'dataset % has two subtypes with code %', bad.dataset_id, bad.code;
    END IF;

    SELECT dataset_id INTO bad FROM subtypes
     GROUP BY dataset_id HAVING count(DISTINCT subtype_field) > 1 LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'dataset % has subtypes on more than one subtype_field', bad.dataset_id;
    END IF;

    SELECT s.dataset_id, s.code INTO bad FROM subtypes s
     WHERE jsonb_typeof(s.default_values) <> 'object'
        OR CASE WHEN jsonb_typeof(s.domain_assignments) = 'object' THEN EXISTS (
               SELECT 1 FROM jsonb_each(s.domain_assignments) a
                WHERE jsonb_typeof(a.value) <> 'string'
                   OR NOT EXISTS (SELECT 1 FROM domains d
                                   WHERE d.dataset_id = s.dataset_id
                                     AND d.id::text = lower(a.value #>> '{}')))
           ELSE TRUE END
     LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'dataset % subtype % needs default_values as an object and domain_assignments naming domains of the dataset', bad.dataset_id, bad.code;
    END IF;
END $$;

ALTER TABLE domains DROP CONSTRAINT IF EXISTS domains_dataset_id_name_key;
ALTER TABLE domains ADD CONSTRAINT domains_dataset_id_name_key UNIQUE (dataset_id, name);
ALTER TABLE domains DROP CONSTRAINT IF EXISTS domains_domain_type_check;
ALTER TABLE domains ADD CONSTRAINT domains_domain_type_check
    CHECK (domain_type IN ('coded_value', 'range'));
ALTER TABLE domains DROP CONSTRAINT IF EXISTS domains_field_type_check;
ALTER TABLE domains ADD CONSTRAINT domains_field_type_check
    CHECK (field_type IN ('string', 'integer', 'float', 'date'));
ALTER TABLE domains ADD COLUMN IF NOT EXISTS range_min_date TIMESTAMPTZ;
ALTER TABLE domains ADD COLUMN IF NOT EXISTS range_max_date TIMESTAMPTZ;

ALTER TABLE subtypes DROP CONSTRAINT IF EXISTS subtypes_dataset_id_code_key;
ALTER TABLE subtypes ADD CONSTRAINT subtypes_dataset_id_code_key UNIQUE (dataset_id, code);

ALTER TABLE datasets ADD COLUMN IF NOT EXISTS default_subtype_code INTEGER;
