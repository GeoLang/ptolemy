// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use ptolemy_core::dataset::{Dataset, GeometryType, Visibility};
use ptolemy_storage::StoreError;
use ptolemy_storage::line_datasets::{NewLineDataset, NewNetwork, NewNetworkEdge, NewRoad};
use serde::Deserialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState,
    auth::Actor,
    geometry_from_hex,
    rbac::{RbacError, require_project_editor},
};

// nginx of the platform stack refuses a body over 64 MB with a page of its own
const MAX_BODY_MEGABYTES: usize = 60;

pub fn line_dataset_routes() -> Router<AppState> {
    Router::new()
        .route("/datasets/network", post(save_network))
        .route("/datasets/roads", post(save_roads))
        .layer(DefaultBodyLimit::max(MAX_BODY_MEGABYTES * 1024 * 1024))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LineDatasetRequest {
    name: String,
    created_by: String,
    #[serde(default)]
    attribution: Option<String>,
    #[serde(default)]
    project_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EdgeRequest {
    from: usize,
    to: usize,
    cost: f64,
    geometry_wkb_hex: String,
    properties: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NetworkRequest {
    dataset: LineDatasetRequest,
    junctions: Vec<[f64; 2]>,
    edges: Vec<EdgeRequest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoadRequest {
    name: String,
    geometry_wkb_hex: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoadsRequest {
    dataset: LineDatasetRequest,
    roads: Vec<RoadRequest>,
}

async fn new_dataset(
    store: &AppState,
    actor: &Actor,
    request: &LineDatasetRequest,
) -> Result<Dataset, LineDatasetError> {
    if let Some(project_id) = request.project_id {
        require_project_editor(store, actor, project_id).await?;
    }
    Ok(Dataset {
        id: Uuid::now_v7(),
        name: request.name.clone(),
        srid: 4326,
        geometry_type: GeometryType::LineString,
        created_at: OffsetDateTime::now_utc(),
        created_by: actor.or_body(&request.created_by).to_string(),
        external: None,
        visibility: Visibility::Private,
        project_id: request.project_id,
        native_srid: None,
        native_crs_wkt: None,
        source_catalog_id: None,
    })
}

fn geometry_of(what: &str, hex: &str) -> Result<Vec<u8>, LineDatasetError> {
    geometry_from_hex(hex)
        .map_err(|e| LineDatasetError::Store(StoreError::Invalid(format!("{what}: {e}"))))
}

async fn save_network(
    State(store): State<AppState>,
    actor: Actor,
    body: Result<Json<NetworkRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Dataset>), LineDatasetError> {
    let Json(request) = body?;
    let dataset = new_dataset(&store, &actor, &request.dataset).await?;
    let edges = request
        .edges
        .into_iter()
        .enumerate()
        .map(|(number, edge)| {
            Ok(NewNetworkEdge {
                from: edge.from,
                to: edge.to,
                cost: edge.cost,
                geometry_wkb: geometry_of(&format!("edge {number}"), &edge.geometry_wkb_hex)?,
                properties: edge.properties.into(),
            })
        })
        .collect::<Result<_, LineDatasetError>>()?;
    let network = NewNetwork {
        junctions: request.junctions,
        edges,
    };
    let new = NewLineDataset {
        dataset: &dataset,
        grant_admin_to: actor.enforced_id(),
        attribution: request.dataset.attribution.as_deref(),
    };
    store.save_network(&new, network, &actor.writer()).await?;
    Ok((StatusCode::CREATED, Json(dataset)))
}

async fn save_roads(
    State(store): State<AppState>,
    actor: Actor,
    body: Result<Json<RoadsRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Dataset>), LineDatasetError> {
    let Json(request) = body?;
    let dataset = new_dataset(&store, &actor, &request.dataset).await?;
    let roads = request
        .roads
        .into_iter()
        .map(
            |RoadRequest {
                 name,
                 geometry_wkb_hex,
             }| {
                Ok(NewRoad {
                    geometry_wkb: geometry_of(&format!("road {name:?}"), &geometry_wkb_hex)?,
                    name,
                })
            },
        )
        .collect::<Result<Vec<_>, LineDatasetError>>()?;
    let new = NewLineDataset {
        dataset: &dataset,
        grant_admin_to: actor.enforced_id(),
        attribution: request.dataset.attribution.as_deref(),
    };
    store.save_roads(&new, &roads).await?;
    Ok((StatusCode::CREATED, Json(dataset)))
}

enum LineDatasetError {
    Store(StoreError),
    Project(RbacError),
    Body(JsonRejection),
}

impl From<StoreError> for LineDatasetError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<RbacError> for LineDatasetError {
    fn from(error: RbacError) -> Self {
        Self::Project(error)
    }
}

impl From<JsonRejection> for LineDatasetError {
    fn from(rejection: JsonRejection) -> Self {
        Self::Body(rejection)
    }
}

impl IntoResponse for LineDatasetError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Project(error) => return error.into_response(),
            Self::Store(error) => crate::errors::store_error_status(&error),
            Self::Body(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => (
                rejection.status(),
                format!(
                    "the lines take over {MAX_BODY_MEGABYTES} MB, the most that can be saved at once"
                ),
            ),
            Self::Body(rejection) => (rejection.status(), rejection.body_text()),
        };
        (status, Json(serde_json::json!({"error": message}))).into_response()
    }
}
