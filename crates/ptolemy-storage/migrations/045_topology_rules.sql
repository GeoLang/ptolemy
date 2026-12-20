CREATE TABLE IF NOT EXISTS topology_rules (
    id UUID PRIMARY KEY,
    dataset_id UUID NOT NULL REFERENCES datasets(id) ON DELETE CASCADE,
    rule TEXT NOT NULL CHECK (rule IN (
        'polygons_must_not_overlap', 'polygons_must_not_have_gaps',
        'must_be_covered_by_feature', 'must_be_covered_by_dataset',
        'lines_must_not_self_intersect', 'lines_must_not_have_dangles',
        'line_endpoints_must_be_covered_by')),
    subtype_code INTEGER,
    covering_dataset_id UUID REFERENCES datasets(id) ON DELETE CASCADE,
    covering_subtype_code INTEGER,
    tolerance DOUBLE PRECISION NOT NULL CHECK (tolerance >= 0),
    tolerance_srid INTEGER,
    tolerance_crs_wkt TEXT,
    CHECK ((tolerance_srid IS NULL) <> (tolerance_crs_wkt IS NULL)),
    CHECK ((rule IN ('must_be_covered_by_feature', 'must_be_covered_by_dataset',
                     'line_endpoints_must_be_covered_by'))
           = (covering_dataset_id IS NOT NULL)),
    CHECK (covering_subtype_code IS NULL OR covering_dataset_id IS NOT NULL),
    UNIQUE NULLS NOT DISTINCT
        (dataset_id, rule, subtype_code, covering_dataset_id, covering_subtype_code)
);

CREATE INDEX IF NOT EXISTS idx_topology_rules_covering_dataset
    ON topology_rules (covering_dataset_id);

CREATE TABLE IF NOT EXISTS rule_check_topology_rules (
    check_id UUID NOT NULL REFERENCES rule_checks(id) ON DELETE CASCADE,
    rule JSONB NOT NULL
);
