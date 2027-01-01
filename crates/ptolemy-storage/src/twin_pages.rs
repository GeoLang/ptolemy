// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::postgres::{PgStore, StoreError};

#[derive(Debug, Serialize)]
pub struct TwinPageStatus {
    pub address: String,
    #[serde(with = "time::serde::rfc3339::option")]
    pub published_at: Option<OffsetDateTime>,
}

pub struct PublishedTwinPage {
    pub project_id: Uuid,
    pub content: Value,
}

#[derive(Debug, Serialize)]
pub struct DatasetContents {
    pub branches: i64,
    pub versions: i64,
    pub attachments: i64,
    pub columns: i64,
}

fn page_not_found() -> StoreError {
    StoreError::NotFound("public page not found".into())
}

impl PgStore {
    pub async fn publish_twin_page(
        &self,
        project_id: Uuid,
        address: &str,
        content: &Value,
        published_by: &str,
    ) -> Result<TwinPageStatus, StoreError> {
        let published_at = sqlx::query_scalar(
            "INSERT INTO twin_pages (project_id, address, content, published_by)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (project_id) DO UPDATE
                 SET content = EXCLUDED.content,
                     published_by = EXCLUDED.published_by,
                     published_at = now()
                 WHERE twin_pages.address = EXCLUDED.address
             RETURNING published_at",
        )
        .bind(project_id)
        .bind(address)
        .bind(content)
        .bind(published_by)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| match &error {
            sqlx::Error::Database(refusal)
                if refusal.constraint() == Some("twin_pages_address_key") =>
            {
                StoreError::AlreadyExists("Another project uses this address.".into())
            }
            _ => StoreError::Db(error),
        })?
        .ok_or_else(|| {
            StoreError::Conflict(
                "The address of a page cannot be changed after it was published.".into(),
            )
        })?;
        Ok(TwinPageStatus {
            address: address.into(),
            published_at: Some(published_at),
        })
    }

    pub async fn twin_page_status(&self, project_id: Uuid) -> Result<TwinPageStatus, StoreError> {
        let row = sqlx::query(
            "SELECT address, CASE WHEN content IS NOT NULL THEN published_at END AS published_at
             FROM twin_pages WHERE project_id = $1",
        )
        .bind(project_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(page_not_found)?;
        Ok(TwinPageStatus {
            address: row.get("address"),
            published_at: row.get("published_at"),
        })
    }

    pub async fn published_twin_page(
        &self,
        address: &str,
    ) -> Result<PublishedTwinPage, StoreError> {
        let row = sqlx::query(
            "SELECT project_id, content FROM twin_pages
             WHERE address = $1 AND content IS NOT NULL",
        )
        .bind(address)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(page_not_found)?;
        Ok(PublishedTwinPage {
            project_id: row.get("project_id"),
            content: row.get("content"),
        })
    }

    pub async fn take_down_twin_page(&self, project_id: Uuid) -> Result<(), StoreError> {
        let taken_down = sqlx::query("UPDATE twin_pages SET content = NULL WHERE project_id = $1")
            .bind(project_id)
            .execute(&self.pool)
            .await?;
        match taken_down.rows_affected() {
            0 => Err(page_not_found()),
            _ => Ok(()),
        }
    }

    pub async fn remove_twin_page(&self, address: &str) -> Result<(), StoreError> {
        let removed = sqlx::query(
            "UPDATE twin_pages SET content = NULL WHERE address = $1 AND content IS NOT NULL",
        )
        .bind(address)
        .execute(&self.pool)
        .await?;
        match removed.rows_affected() {
            0 => Err(page_not_found()),
            _ => Ok(()),
        }
    }

    pub async fn project_attachment_starts(
        &self,
        project_id: Uuid,
        ids: &[Uuid],
        most_bytes: usize,
    ) -> Result<HashMap<Uuid, Vec<u8>>, StoreError> {
        let starts: Vec<(Uuid, Vec<u8>)> = sqlx::query_as(
            "SELECT id, substring(data FROM 1 FOR $3) FROM attachments
             WHERE project_id = $1 AND id = ANY($2) AND deleted_at IS NULL",
        )
        .bind(project_id)
        .bind(ids)
        .bind(most_bytes as i32)
        .fetch_all(&self.pool)
        .await?;
        Ok(starts.into_iter().collect())
    }

    pub async fn delete_unused_page_files(
        &self,
        project_id: Uuid,
        used: &[Uuid],
        uploaded_before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "DELETE FROM attachments
             WHERE project_id = $1 AND metadata @> '{\"twin_page\": true}'
                 AND id <> ALL($2) AND created_at < $3",
        )
        .bind(project_id)
        .bind(used)
        .bind(uploaded_before)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn public_datasets(&self, ids: &[Uuid]) -> Result<HashSet<Uuid>, StoreError> {
        let public: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM datasets WHERE id = ANY($1) AND visibility = 'public'",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(public.into_iter().collect())
    }

    pub async fn dataset_contents(&self, dataset_id: Uuid) -> Result<DatasetContents, StoreError> {
        let row = sqlx::query(
            "SELECT (SELECT count(*) FROM branches WHERE dataset_id = $1) AS branches,
                    (SELECT count(*) FROM changesets c JOIN branches b ON b.id = c.branch_id
                      WHERE b.dataset_id = $1) AS versions,
                    (SELECT count(*) FROM attachments a LEFT JOIN branches b ON b.id = a.branch_id
                      WHERE a.deleted_at IS NULL
                        AND (a.dataset_id = $1 OR b.dataset_id = $1)) AS attachments,
                    (SELECT count(DISTINCT key)
                       FROM feature_versions v, jsonb_object_keys(v.properties) AS key
                      WHERE v.dataset_id = $1) AS columns",
        )
        .bind(dataset_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(DatasetContents {
            branches: row.get("branches"),
            versions: row.get("versions"),
            attachments: row.get("attachments"),
            columns: row.get("columns"),
        })
    }
}
