ALTER TABLE dataset_metadata ADD COLUMN IF NOT EXISTS license_url TEXT;
ALTER TABLE dataset_metadata ADD COLUMN IF NOT EXISTS version TEXT;
ALTER TABLE dataset_metadata ADD COLUMN IF NOT EXISTS version_changeset_id UUID;
ALTER TABLE dataset_metadata ADD COLUMN IF NOT EXISTS published_at TIMESTAMPTZ;
ALTER TABLE dataset_metadata ADD COLUMN IF NOT EXISTS coverage geometry(Polygon, 4326);
ALTER TABLE dataset_metadata ADD COLUMN IF NOT EXISTS feature_count BIGINT;

ALTER TABLE dataset_metadata DROP CONSTRAINT IF EXISTS dataset_metadata_listing_check;
ALTER TABLE dataset_metadata ADD CONSTRAINT dataset_metadata_listing_check CHECK (
    CASE WHEN version IS NULL
         THEN num_nonnulls(version_changeset_id, published_at, coverage, feature_count) = 0
         ELSE num_nulls(license, license_url, attribution, version_changeset_id,
                        published_at, coverage, feature_count) = 0
    END
);
