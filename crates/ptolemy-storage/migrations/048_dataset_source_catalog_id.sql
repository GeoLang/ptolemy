ALTER TABLE datasets ADD COLUMN IF NOT EXISTS source_catalog_id UUID;
CREATE UNIQUE INDEX IF NOT EXISTS datasets_source_catalog_id_key
    ON datasets (source_catalog_id) WHERE source_catalog_id IS NOT NULL;
