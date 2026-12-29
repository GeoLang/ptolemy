DROP TABLE raster_tiles;
DROP TABLE raster_catalogs;
DROP TABLE pointcloud_patches;
DROP TABLE pointcloud_catalogs;
DROP TABLE trajectories;
DROP VIEW IF EXISTS pgr_network_edges;
ALTER TABLE feature_versions
    DROP COLUMN IF EXISTS embedding,
    DROP COLUMN IF EXISTS h3_index;
