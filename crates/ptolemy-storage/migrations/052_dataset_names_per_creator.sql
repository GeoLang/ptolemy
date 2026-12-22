ALTER TABLE datasets DROP CONSTRAINT datasets_name_key;
ALTER TABLE datasets ADD CONSTRAINT datasets_created_by_name_key UNIQUE (created_by, name);
CREATE INDEX datasets_name_idx ON datasets (name);

DROP INDEX datasets_source_catalog_id_key;
CREATE UNIQUE INDEX datasets_created_by_source_catalog_id_key
    ON datasets (created_by, source_catalog_id) WHERE source_catalog_id IS NOT NULL;
