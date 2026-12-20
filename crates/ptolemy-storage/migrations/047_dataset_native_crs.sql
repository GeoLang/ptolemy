ALTER TABLE datasets ADD COLUMN IF NOT EXISTS native_srid INTEGER;
ALTER TABLE datasets ADD COLUMN IF NOT EXISTS native_crs_wkt TEXT;
ALTER TABLE datasets DROP CONSTRAINT IF EXISTS datasets_native_crs_check;
ALTER TABLE datasets ADD CONSTRAINT datasets_native_crs_check
    CHECK (native_srid IS NULL OR native_crs_wkt IS NULL);
