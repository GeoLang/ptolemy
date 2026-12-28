// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::grant::WriteGrant;
use crate::postgres::{PgStore, StoreError};
use crate::write_rules::{lock_dataset_branches, time_limit_named};

const MAX_ROWS_OF_A_DELETED_DATASET: i64 = 2_000_000;

const DELETION_TOOK_TOO_LONG: &str = "deleting took longer than the server allows, and nothing \
     was deleted. Try again when the server is less busy";

async fn count_dataset_rows(conn: &mut PgConnection, dataset_id: Uuid) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM feature_versions WHERE dataset_id = $1)
              + (SELECT count(*) FROM changesets c JOIN branches b ON b.id = c.branch_id
                  WHERE b.dataset_id = $1)
              + (SELECT count(*) FROM network_junctions j JOIN networks n ON n.id = j.network_id
                  WHERE n.dataset_id = $1)
              + (SELECT count(*) FROM network_edges e JOIN networks n ON n.id = e.network_id
                  WHERE n.dataset_id = $1)
              + (SELECT count(*) FROM route_events e JOIN routes r ON r.id = e.route_id
                  WHERE r.dataset_id = $1)
              + (SELECT count(*) FROM raster_tiles t JOIN raster_catalogs c ON c.id = t.catalog_id
                  WHERE c.dataset_id = $1)
              + (SELECT count(*) FROM pointcloud_patches p
                  JOIN pointcloud_catalogs c ON c.id = p.catalog_id WHERE c.dataset_id = $1)
              + (SELECT count(*) FROM trajectories WHERE dataset_id = $1)
              + (SELECT count(*) FROM events WHERE dataset_id = $1)",
    )
    .bind(dataset_id)
    .fetch_one(conn)
    .await?)
}

impl PgStore {
    pub async fn delete_dataset(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        let dataset_id = grant.id();
        let _slot = self.whole_dataset_write_slot()?;
        let mut tx = self.pool.begin().await?;
        let row_count = count_dataset_rows(&mut tx, dataset_id).await?;
        if row_count > MAX_ROWS_OF_A_DELETED_DATASET {
            return Err(StoreError::Conflict(format!(
                "the dataset has {row_count} stored rows, counting every version of its \
                 features, and up to {MAX_ROWS_OF_A_DELETED_DATASET} can be deleted"
            )));
        }
        lock_dataset_branches(&mut tx, dataset_id).await?;
        sqlx::query(
            "DELETE FROM rule_checks c
             WHERE EXISTS (SELECT 1 FROM rule_check_operations o
                             JOIN branches b ON b.id = o.branch_id
                            WHERE o.check_id = c.id AND b.dataset_id = $1)
                OR EXISTS (SELECT 1 FROM rule_check_topology_rules r
                            WHERE r.check_id = c.id
                              AND $1::text IN (r.rule->>'dataset_id', r.rule->>'covering_dataset_id'))",
        )
        .bind(dataset_id)
        .execute(&mut *tx)
        .await?;
        let deleted = sqlx::query("DELETE FROM datasets WHERE id = $1")
            .bind(dataset_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| time_limit_named(error.into(), DELETION_TOOK_TOO_LONG))?
            .rows_affected();
        if deleted == 0 {
            return Err(StoreError::NotFound(format!("dataset {dataset_id}")));
        }
        tx.commit().await?;
        self.analyzer
            .after_write(usize::try_from(row_count).unwrap_or(usize::MAX));
        Ok(())
    }
}
