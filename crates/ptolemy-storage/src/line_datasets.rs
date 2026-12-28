// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_core::dataset::Dataset;
use ptolemy_core::diff::DiffOp;
use sqlx::PgConnection;
use tokio::sync::SemaphorePermit;
use uuid::Uuid;

use crate::attribute_rules::CalculationRules;
use crate::permission::Writer;
use crate::postgres::{
    CommitOptions, ExpectedHead, LockedCommit, PgStore, StoreError, insert_dataset,
    insert_main_branch, set_dataset_project,
};
use crate::writes::{DatasetMetadataInput, insert_route, upsert_dataset_metadata};

const MAX_NETWORK_LINES: usize = 50_000;
const MAX_ROADS: usize = 500;

pub struct NewLineDataset<'a> {
    pub dataset: &'a Dataset,
    pub grant_admin_to: Option<&'a str>,
    pub attribution: Option<&'a str>,
}

pub struct NewNetworkEdge {
    pub from: usize,
    pub to: usize,
    pub cost: f64,
    pub geometry_wkb: Vec<u8>,
    pub properties: serde_json::Value,
}

pub struct NewNetwork {
    pub junctions: Vec<[f64; 2]>,
    pub edges: Vec<NewNetworkEdge>,
}

pub struct NewRoad {
    pub name: String,
    pub geometry_wkb: Vec<u8>,
}

fn refuse_over_limit(count: usize, limit: usize, what: &str) -> Result<(), StoreError> {
    if count > limit {
        return Err(StoreError::Invalid(format!(
            "there are {count} {what}, and {limit} is the most that can be saved"
        )));
    }
    Ok(())
}

impl NewNetwork {
    fn check(&self) -> Result<(), StoreError> {
        if self.edges.is_empty() {
            return Err(StoreError::Invalid("the network has no lines".into()));
        }
        refuse_over_limit(self.edges.len(), MAX_NETWORK_LINES, "lines")?;
        refuse_over_limit(self.junctions.len(), 2 * MAX_NETWORK_LINES, "junctions")?;
        for (number, edge) in self.edges.iter().enumerate() {
            if edge.from.max(edge.to) >= self.junctions.len() {
                return Err(StoreError::Invalid(format!(
                    "edge {number} has a junction outside the list of {}",
                    self.junctions.len()
                )));
            }
            if edge.cost < 0.0 {
                return Err(StoreError::Invalid(format!(
                    "edge {number} has a cost below 0"
                )));
            }
        }
        Ok(())
    }
}

async fn insert_line_dataset(
    conn: &mut PgConnection,
    new: &NewLineDataset<'_>,
) -> Result<(), StoreError> {
    insert_dataset(conn, new.dataset, new.grant_admin_to).await?;
    if let Some(project_id) = new.dataset.project_id {
        set_dataset_project(conn, new.dataset.id, project_id).await?;
    }
    if new.attribution.is_some() {
        let metadata = DatasetMetadataInput {
            description: "",
            source: None,
            license: None,
            license_url: None,
            attribution: new.attribution,
            keywords: &[],
        };
        upsert_dataset_metadata(conn, new.dataset.id, &metadata).await?;
    }
    Ok(())
}

async fn insert_network(
    conn: &mut PgConnection,
    dataset: &Dataset,
    network: &NewNetwork,
    feature_ids: &[Uuid],
) -> Result<(), StoreError> {
    let network_id = Uuid::now_v7();
    sqlx::query("INSERT INTO networks (id, dataset_id, name) VALUES ($1, $2, $3)")
        .bind(network_id)
        .bind(dataset.id)
        .bind(&dataset.name)
        .execute(&mut *conn)
        .await?;
    let junction_ids: Vec<Uuid> = network.junctions.iter().map(|_| Uuid::now_v7()).collect();
    let (longitudes, latitudes): (Vec<f64>, Vec<f64>) = network
        .junctions
        .iter()
        .map(|[lng, lat]| (*lng, *lat))
        .unzip();
    sqlx::query(
        "INSERT INTO network_junctions (id, network_id, geometry)
         SELECT j.id, $1, ST_SetSRID(ST_MakePoint(j.lng, j.lat), 4326)
         FROM unnest($2::uuid[], $3::float8[], $4::float8[]) AS j(id, lng, lat)",
    )
    .bind(network_id)
    .bind(&junction_ids)
    .bind(&longitudes)
    .bind(&latitudes)
    .execute(&mut *conn)
    .await?;
    let edges = &network.edges;
    let edge_ids: Vec<Uuid> = edges.iter().map(|_| Uuid::now_v7()).collect();
    let from: Vec<Uuid> = edges.iter().map(|edge| junction_ids[edge.from]).collect();
    let to: Vec<Uuid> = edges.iter().map(|edge| junction_ids[edge.to]).collect();
    let costs: Vec<f64> = edges.iter().map(|edge| edge.cost).collect();
    sqlx::query(
        "INSERT INTO network_edges (id, network_id, feature_id, from_junction, to_junction, cost)
         SELECT e.id, $1, e.feature_id, e.from_junction, e.to_junction, e.cost
         FROM unnest($2::uuid[], $3::uuid[], $4::uuid[], $5::uuid[], $6::float8[])
              AS e(id, feature_id, from_junction, to_junction, cost)",
    )
    .bind(network_id)
    .bind(&edge_ids)
    .bind(feature_ids)
    .bind(&from)
    .bind(&to)
    .bind(&costs)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

impl PgStore {
    pub(crate) fn whole_dataset_write_slot(&self) -> Result<SemaphorePermit<'_>, StoreError> {
        self.whole_dataset_writes.try_acquire().map_err(|_| {
            StoreError::Conflict(
                "other datasets are being saved or deleted. Try again in a minute".into(),
            )
        })
    }

    pub async fn save_network(
        &self,
        new: &NewLineDataset<'_>,
        network: NewNetwork,
        writer: &Writer,
    ) -> Result<(), StoreError> {
        network.check()?;
        let _slot = self.whole_dataset_write_slot()?;
        let feature_ids: Vec<Uuid> = network.edges.iter().map(|_| Uuid::now_v7()).collect();
        let mut tx = self.pool.begin().await?;
        insert_line_dataset(&mut tx, new).await?;
        let branch_id = insert_main_branch(&mut tx, new.dataset).await?;
        insert_network(&mut tx, new.dataset, &network, &feature_ids).await?;
        let operations: Vec<DiffOp> = network
            .edges
            .into_iter()
            .zip(feature_ids)
            .map(|(edge, feature_id)| DiffOp::Insert {
                feature_id,
                geometry_wkb: edge.geometry_wkb,
                properties: edge.properties,
                native: None,
                valid_from: None,
                valid_to: None,
            })
            .collect();
        let commit = LockedCommit {
            branch_id,
            message: &format!("add {}", new.dataset.name),
            author: &new.dataset.created_by,
            operations: &operations,
            options: CommitOptions {
                expected_head: ExpectedHead::Any,
                merge_parent: None,
                calculation_rules: CalculationRules::Run,
            },
        };
        self.commit_locked(&mut tx, commit, writer).await?;
        tx.commit().await?;
        self.analyzer.after_write(operations.len());
        Ok(())
    }

    pub async fn save_roads(
        &self,
        new: &NewLineDataset<'_>,
        roads: &[NewRoad],
    ) -> Result<(), StoreError> {
        if roads.is_empty() {
            return Err(StoreError::Invalid("there are no roads".into()));
        }
        refuse_over_limit(roads.len(), MAX_ROADS, "roads")?;
        let _slot = self.whole_dataset_write_slot()?;
        let mut tx = self.pool.begin().await?;
        insert_line_dataset(&mut tx, new).await?;
        for road in roads {
            insert_route(&mut tx, new.dataset.id, &road.name, &road.geometry_wkb).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
