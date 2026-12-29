// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use ptolemy_storage::StoreError;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

use crate::AppState;

pub fn analytics_routes() -> Router<AppState> {
    Router::new().route("/branches/{id}/analytics/coverage", get(coverage_analysis))
}

/// Without a cap one request can buffer every live feature by any radius it
/// names.
const MAX_COVERAGE_DISTANCE_METERS: f64 = 100_000.0;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CoverageQuery {
    distance: Option<f64>,
}

#[derive(Serialize)]
struct CoverageResult {
    feature_count: i64,
    distance_meters: f64,
    coverage_geojson: Option<serde_json::Value>,
    coverage_sq_meters: f64,
}

async fn coverage_analysis(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Query(q): Query<CoverageQuery>,
) -> Result<Json<CoverageResult>, AnalyticsError> {
    let distance = q
        .distance
        .filter(|d| *d > 0.0 && *d <= MAX_COVERAGE_DISTANCE_METERS)
        .ok_or_else(|| {
            AnalyticsError::BadRequest(format!(
                "distance is required, in meters, greater than 0 and at most \
                 {MAX_COVERAGE_DISTANCE_METERS}"
            ))
        })?;

    let (external, source) = store.features_source(branch_id).await?;
    let pool = store.source_pool(external.as_ref()).await?;
    // PostGIS raises on mixed srids, and an external relation can have srid 0
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "WITH live AS (
            SELECT ST_SetSRID(geometry, 4326) AS geometry
            FROM {source} f WHERE geometry IS NOT NULL
        ),
        covered AS (
            SELECT ST_Union(ST_Buffer(geometry::geography, $2)::geometry) as shape FROM live
        )
        SELECT
            (SELECT COUNT(*) FROM live) as cnt,
            ST_AsGeoJSON(shape)::jsonb as geojson,
            COALESCE(ST_Area(shape::geography), 0) as area
        FROM covered"
    )))
    .bind(branch_id)
    .bind(distance)
    .fetch_one(pool)
    .await?;

    Ok(Json(CoverageResult {
        feature_count: row.get("cnt"),
        distance_meters: distance,
        coverage_geojson: row.get("geojson"),
        coverage_sq_meters: row.get("area"),
    }))
}

// ─── Error Handling ─────────────────────────────────────────────────

enum AnalyticsError {
    Db(sqlx::Error),
    Store(StoreError),
    BadRequest(String),
}

impl From<sqlx::Error> for AnalyticsError {
    fn from(e: sqlx::Error) -> Self {
        AnalyticsError::Db(e)
    }
}

impl From<StoreError> for AnalyticsError {
    fn from(e: StoreError) -> Self {
        AnalyticsError::Store(e)
    }
}

impl IntoResponse for AnalyticsError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            AnalyticsError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
            AnalyticsError::Store(e) => crate::errors::store_error_status(&e),
            AnalyticsError::Db(e) => {
                crate::errors::log_db_error("analytics", &e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal error".to_string(),
                )
            }
        };
        (status, Json(serde_json::json!({"error": message}))).into_response()
    }
}
