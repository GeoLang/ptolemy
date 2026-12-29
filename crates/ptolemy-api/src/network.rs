// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use serde::Serialize;
use sqlx::Row;
use uuid::Uuid;

use crate::AppState;

pub fn network_routes() -> Router<AppState> {
    Router::new()
        .route("/datasets/{id}/networks", get(list_networks))
        .route("/networks/{id}", get(get_network))
        .route("/networks/{id}/junctions", get(list_junctions))
        .route("/networks/{id}/edges", get(list_edges))
}

#[derive(Serialize)]
struct Network {
    id: Uuid,
    dataset_id: Uuid,
    name: String,
    network_type: String,
}

#[derive(Serialize)]
struct Junction {
    id: Uuid,
    feature_id: Option<Uuid>,
    geometry: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct Edge {
    id: Uuid,
    feature_id: Uuid,
    from_junction: Option<Uuid>,
    to_junction: Option<Uuid>,
    cost: f64,
    enabled: bool,
}

async fn list_networks(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
) -> Result<Json<Vec<Network>>, NetworkError> {
    let rows = sqlx::query(
        "SELECT id, dataset_id, name, network_type FROM networks WHERE dataset_id = $1",
    )
    .bind(dataset_id)
    .fetch_all(store.read_pool())
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|r| Network {
                id: r.get("id"),
                dataset_id: r.get("dataset_id"),
                name: r.get("name"),
                network_type: r.get("network_type"),
            })
            .collect(),
    ))
}

async fn get_network(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Network>, NetworkError> {
    let r = sqlx::query("SELECT id, dataset_id, name, network_type FROM networks WHERE id = $1")
        .bind(id)
        .fetch_optional(store.read_pool())
        .await?
        .ok_or(NetworkError::NotFound)?;
    Ok(Json(Network {
        id: r.get("id"),
        dataset_id: r.get("dataset_id"),
        name: r.get("name"),
        network_type: r.get("network_type"),
    }))
}

async fn list_junctions(
    State(store): State<AppState>,
    Path(network_id): Path<Uuid>,
) -> Result<Json<Vec<Junction>>, NetworkError> {
    let rows = sqlx::query(
        "SELECT id, feature_id, ST_AsGeoJSON(geometry)::jsonb as geojson FROM network_junctions WHERE network_id = $1",
    ).bind(network_id).fetch_all(store.read_pool()).await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| Junction {
                id: r.get("id"),
                feature_id: r.get("feature_id"),
                geometry: r.get("geojson"),
            })
            .collect(),
    ))
}

async fn list_edges(
    State(store): State<AppState>,
    Path(network_id): Path<Uuid>,
) -> Result<Json<Vec<Edge>>, NetworkError> {
    let rows = sqlx::query(
        "SELECT id, feature_id, from_junction, to_junction, cost, enabled FROM network_edges WHERE network_id = $1",
    ).bind(network_id).fetch_all(store.read_pool()).await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| Edge {
                id: r.get("id"),
                feature_id: r.get("feature_id"),
                from_junction: r.get("from_junction"),
                to_junction: r.get("to_junction"),
                cost: r.get("cost"),
                enabled: r.get("enabled"),
            })
            .collect(),
    ))
}

// ─── Error ──────────────────────────────────────────────────────────

enum NetworkError {
    Db(sqlx::Error),
    NotFound,
}

impl From<sqlx::Error> for NetworkError {
    fn from(e: sqlx::Error) -> Self {
        NetworkError::Db(e)
    }
}

impl IntoResponse for NetworkError {
    fn into_response(self) -> axum::response::Response {
        let (s, m) = match self {
            NetworkError::NotFound => (StatusCode::NOT_FOUND, "network not found".to_string()),
            NetworkError::Db(e) => {
                crate::errors::log_db_error("network", &e);
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
            }
        };
        (s, Json(serde_json::json!({"error": m}))).into_response()
    }
}
