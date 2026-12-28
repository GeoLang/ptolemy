DROP TABLE conflicts;

ALTER TABLE merge_requests
    DROP CONSTRAINT IF EXISTS merge_requests_dataset_id_fkey,
    DROP CONSTRAINT IF EXISTS merge_requests_source_branch_id_fkey,
    DROP CONSTRAINT IF EXISTS merge_requests_target_branch_id_fkey,
    ADD CONSTRAINT merge_requests_dataset_id_fkey
        FOREIGN KEY (dataset_id) REFERENCES datasets(id) ON DELETE CASCADE,
    ADD CONSTRAINT merge_requests_source_branch_id_fkey
        FOREIGN KEY (source_branch_id) REFERENCES branches(id) ON DELETE CASCADE,
    ADD CONSTRAINT merge_requests_target_branch_id_fkey
        FOREIGN KEY (target_branch_id) REFERENCES branches(id) ON DELETE CASCADE;
ALTER TABLE dataset_schemas
    DROP CONSTRAINT IF EXISTS dataset_schemas_dataset_id_fkey,
    ADD CONSTRAINT dataset_schemas_dataset_id_fkey
        FOREIGN KEY (dataset_id) REFERENCES datasets(id) ON DELETE CASCADE;
ALTER TABLE webhooks
    DROP CONSTRAINT IF EXISTS webhooks_dataset_id_fkey,
    ADD CONSTRAINT webhooks_dataset_id_fkey
        FOREIGN KEY (dataset_id) REFERENCES datasets(id) ON DELETE CASCADE;
ALTER TABLE events
    DROP CONSTRAINT IF EXISTS events_dataset_id_fkey,
    ADD CONSTRAINT events_dataset_id_fkey
        FOREIGN KEY (dataset_id) REFERENCES datasets(id) ON DELETE CASCADE;
ALTER TABLE feature_locks
    DROP CONSTRAINT IF EXISTS feature_locks_branch_id_fkey,
    ADD CONSTRAINT feature_locks_branch_id_fkey
        FOREIGN KEY (branch_id) REFERENCES branches(id) ON DELETE CASCADE;

-- postgres reads the whole referencing table for every deleted row when the foreign key has no index
CREATE INDEX idx_changesets_branch ON changesets (branch_id);
CREATE INDEX idx_changesets_parent ON changesets (parent_id);
CREATE INDEX idx_branches_head ON branches (head);
CREATE INDEX idx_webhook_deliveries_event ON webhook_deliveries (event_id);
CREATE INDEX idx_attribute_rule_errors_feature_version ON attribute_rule_errors (feature_version_id);
