CREATE INDEX IF NOT EXISTS idx_relationship_records_origin_feature ON relationship_records (origin_feature_id);
CREATE INDEX IF NOT EXISTS idx_relationship_records_destination_feature
    ON relationship_records (destination_feature_id);
