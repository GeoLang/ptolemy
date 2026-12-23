DROP TABLE IF EXISTS relationship_records;

-- a class with no primary key field is keyed on the feature id
ALTER TABLE relationship_classes
    DROP COLUMN origin_primary_key,
    DROP COLUMN destination_primary_key,
    DROP CONSTRAINT IF EXISTS relationship_classes_mapping_keys;
ALTER TABLE relationship_classes
    ADD COLUMN origin_primary_key TEXT,
    ADD COLUMN destination_primary_key TEXT,
    ADD COLUMN IF NOT EXISTS mapping_dataset_id UUID REFERENCES datasets(id) ON DELETE CASCADE;
ALTER TABLE relationship_classes
    ADD CONSTRAINT relationship_classes_mapping_keys CHECK (
        (mapping_dataset_id IS NULL) = (destination_foreign_key IS NULL)
        AND (destination_primary_key IS NULL OR mapping_dataset_id IS NOT NULL)
    );

CREATE INDEX IF NOT EXISTS idx_relationship_classes_origin
    ON relationship_classes (origin_dataset_id);
CREATE INDEX IF NOT EXISTS idx_relationship_classes_destination
    ON relationship_classes (destination_dataset_id);
CREATE INDEX IF NOT EXISTS idx_relationship_classes_mapping
    ON relationship_classes (mapping_dataset_id);

CREATE INDEX IF NOT EXISTS idx_feature_versions_properties
    ON feature_versions USING GIN (properties jsonb_path_ops);
