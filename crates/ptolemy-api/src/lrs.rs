// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

//! Linear referencing: routes and events along measured geometries.

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use ptolemy_storage::{WriteGrant, writes::RouteEventInput};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use crate::AppState;

pub fn lrs_routes() -> Router<AppState> {
    Router::new()
        .route("/datasets/{id}/routes", get(list_routes).post(create_route))
        .route("/routes/{id}", get(get_route))
        .route("/routes/{id}/events", get(list_events).post(create_event))
        .route("/routes/{id}/locate", get(locate_point))
        .route("/routes/{id}/subline", get(get_subline))
}

#[derive(Serialize)]
struct Route {
    id: Uuid,
    name: String,
    total_length: Option<f64>,
    geometry: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct RouteEvent {
    id: Uuid,
    event_type: String,
    from_measure: f64,
    to_measure: Option<f64>,
    properties: serde_json::Value,
    geometry: Option<serde_json::Value>,
}

async fn list_routes(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
) -> Result<Json<Vec<Route>>, LrsError> {
    let rows = sqlx::query(
        "SELECT id, name, total_length, ST_AsGeoJSON(geometry)::jsonb as geojson
         FROM routes WHERE dataset_id = $1 ORDER BY name",
    )
    .bind(dataset_id)
    .fetch_all(store.read_pool())
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|r| Route {
                id: r.get("id"),
                name: r.get("name"),
                total_length: r.get("total_length"),
                geometry: r.get("geojson"),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRouteRequest {
    name: String,
    geometry_wkb_hex: String,
}

async fn create_route(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Json(req): Json<CreateRouteRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), LrsError> {
    let wkb =
        hex::decode(&req.geometry_wkb_hex).map_err(|_| LrsError::Bad("invalid hex".into()))?;
    let id = store.create_route(&grant, &req.name, &wkb).await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({"id": id}))))
}

async fn get_route(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Route>, LrsError> {
    let r = sqlx::query(
        "SELECT id, name, total_length, ST_AsGeoJSON(geometry)::jsonb as geojson FROM routes WHERE id = $1",
    ).bind(id).fetch_optional(store.read_pool()).await?.ok_or(LrsError::NotFound)?;
    Ok(Json(Route {
        id: r.get("id"),
        name: r.get("name"),
        total_length: r.get("total_length"),
        geometry: r.get("geojson"),
    }))
}

async fn list_events(
    State(store): State<AppState>,
    Path(route_id): Path<Uuid>,
) -> Result<Json<Vec<RouteEvent>>, LrsError> {
    let rows = sqlx::query(
        "SELECT id, event_type, from_measure, to_measure, properties,
                ST_AsGeoJSON(geometry)::jsonb as geojson
         FROM route_events WHERE route_id = $1 ORDER BY from_measure",
    )
    .bind(route_id)
    .fetch_all(store.read_pool())
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|r| RouteEvent {
                id: r.get("id"),
                event_type: r.get("event_type"),
                from_measure: r.get("from_measure"),
                to_measure: r.get("to_measure"),
                properties: r.get("properties"),
                geometry: r.get("geojson"),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateEventRequest {
    event_type: String,
    from_measure: f64,
    to_measure: Option<f64>,
    #[serde(default)]
    properties: serde_json::Value,
}

async fn create_event(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Json(req): Json<CreateEventRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), LrsError> {
    // the geometry comes from the route itself, via ST_LocateAlong for a point
    // event and ST_LocateBetween for a linear one
    let id = store
        .create_route_event(
            &grant,
            &RouteEventInput {
                event_type: &req.event_type,
                from_measure: req.from_measure,
                to_measure: req.to_measure,
                properties: &req.properties,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({"id": id}))))
}

/// Locate a point along a route (return measure value for a coordinate).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocateQuery {
    lng: f64,
    lat: f64,
}

async fn locate_point(
    State(store): State<AppState>,
    Path(route_id): Path<Uuid>,
    Query(q): Query<LocateQuery>,
) -> Result<Json<serde_json::Value>, LrsError> {
    // ST_InterpolatePoint picks the closest point as if both axes had the same unit
    let row = sqlx::query(
        "SELECT ST_InterpolatePoint(
                    ST_Affine(geometry, cos(radians($3)), 0, 0, 1, 0, 0),
                    ST_SetSRID(ST_MakePoint($2 * cos(radians($3)), $3), 4326)
                ) as measure,
                total_length
         FROM routes WHERE id = $1",
    )
    .bind(route_id)
    .bind(q.lng)
    .bind(q.lat)
    .fetch_optional(store.read_pool())
    .await?
    .ok_or(LrsError::NotFound)?;

    let measure: f64 = row.get("measure");
    let total_length: f64 = row.get("total_length");

    Ok(Json(serde_json::json!({
        "fraction": measure / total_length,
        "measure": measure,
    })))
}

/// Get a sub-line between two measures.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SublineQuery {
    from_measure: f64,
    to_measure: f64,
}

async fn get_subline(
    State(store): State<AppState>,
    Path(route_id): Path<Uuid>,
    Query(q): Query<SublineQuery>,
) -> Result<Json<serde_json::Value>, LrsError> {
    let row = sqlx::query(
        "SELECT ST_AsGeoJSON(
            ST_GeometryN(ST_LocateBetween(geometry, $2, $3), 1)
         )::jsonb as geojson
         FROM routes WHERE id = $1",
    )
    .bind(route_id)
    .bind(q.from_measure)
    .bind(q.to_measure)
    .fetch_optional(store.read_pool())
    .await?
    .ok_or(LrsError::NotFound)?;

    let subline: Option<serde_json::Value> = row.get("geojson");
    subline.map(Json).ok_or_else(|| {
        LrsError::Bad("no part of the route is between from_measure and to_measure".into())
    })
}

// ─── Error ──────────────────────────────────────────────────────────

enum LrsError {
    Db(sqlx::Error),
    Store(ptolemy_storage::StoreError),
    NotFound,
    Bad(String),
}
impl From<sqlx::Error> for LrsError {
    fn from(e: sqlx::Error) -> Self {
        LrsError::Db(e)
    }
}
impl From<ptolemy_storage::StoreError> for LrsError {
    fn from(e: ptolemy_storage::StoreError) -> Self {
        LrsError::Store(e)
    }
}

impl IntoResponse for LrsError {
    fn into_response(self) -> axum::response::Response {
        let (s, m) = match self {
            LrsError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
            LrsError::Store(e) => crate::errors::store_error_status(&e),
            LrsError::Bad(msg) => (StatusCode::BAD_REQUEST, msg),
            LrsError::Db(e) => {
                crate::errors::log_db_error("lrs", &e);
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
            }
        };
        (s, Json(serde_json::json!({"error": m}))).into_response()
    }
}
