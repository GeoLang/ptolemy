// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

//! Spatial analytics and anomaly detection API endpoints.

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

use crate::{AppState, geoprocessing::live_features};

pub fn analytics_routes() -> Router<AppState> {
    Router::new()
        .route("/branches/{id}/analytics/buffer", get(buffer_analysis))
        .route("/branches/{id}/analytics/union", get(union_analysis))
        .route("/branches/{id}/analytics/coverage", get(coverage_analysis))
        .route("/branches/{id}/analytics/clusters", get(cluster_analysis))
        .route("/branches/{id}/analytics/anomalies", get(anomaly_detection))
        .route("/branches/{id}/analytics/stats", get(spatial_stats))
}

// ─── Buffer Analysis ────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BufferQuery {
    feature_id: Uuid,
    distance: f64,
}

#[derive(Serialize)]
struct BufferResult {
    feature_id: Uuid,
    buffer_geojson: serde_json::Value,
    area_sq_meters: f64,
}

async fn buffer_analysis(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Query(q): Query<BufferQuery>,
) -> Result<Json<BufferResult>, AnalyticsError> {
    let (pool, live) = live_features(&store, branch_id).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{live}
        SELECT
            ST_AsGeoJSON(ST_Buffer(geometry::geography, $2)::geometry)::jsonb as geojson,
            ST_Area(ST_Buffer(geometry::geography, $2)) as area
        FROM live WHERE feature_id = $3"
    )))
    .bind(branch_id)
    .bind(q.distance)
    .bind(q.feature_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AnalyticsError::NotFound("feature not found".into()))?;

    Ok(Json(BufferResult {
        feature_id: q.feature_id,
        buffer_geojson: row.get("geojson"),
        area_sq_meters: row.get("area"),
    }))
}

// ─── Union Analysis ─────────────────────────────────────────────────

#[derive(Serialize)]
struct UnionResult {
    feature_count: i64,
    union_geojson: Option<serde_json::Value>,
    total_area_sq_meters: f64,
}

async fn union_analysis(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
) -> Result<Json<UnionResult>, AnalyticsError> {
    let (pool, live) = live_features(&store, branch_id).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{live}
        SELECT
            COUNT(*) as cnt,
            ST_AsGeoJSON(ST_Union(geometry))::jsonb as geojson,
            COALESCE(ST_Area(ST_Union(geometry)::geography), 0) as area
        FROM live"
    )))
    .bind(branch_id)
    .fetch_one(pool)
    .await?;

    Ok(Json(UnionResult {
        feature_count: row.get("cnt"),
        union_geojson: row.get("geojson"),
        total_area_sq_meters: row.get("area"),
    }))
}

// ─── Coverage Analysis ──────────────────────────────────────────────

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

    let (pool, live) = live_features(&store, branch_id).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{live},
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

// ─── Cluster Analysis ───────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterQuery {
    #[serde(default = "default_eps")]
    eps: f64,
    #[serde(default = "default_min_points")]
    min_points: i32,
}

fn default_eps() -> f64 {
    0.001
}
fn default_min_points() -> i32 {
    3
}

#[derive(Serialize)]
struct Cluster {
    cluster_id: i32,
    feature_count: i64,
    centroid_geojson: serde_json::Value,
}

async fn cluster_analysis(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Query(q): Query<ClusterQuery>,
) -> Result<Json<Vec<Cluster>>, AnalyticsError> {
    let (pool, live) = live_features(&store, branch_id).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{live},
        clustered AS (
            SELECT ST_ClusterDBSCAN(geometry, $2, $3) OVER () as cid, geometry
            FROM live
        )
        SELECT
            cid as cluster_id,
            COUNT(*) as cnt,
            ST_AsGeoJSON(ST_Centroid(ST_Collect(geometry)))::jsonb as centroid
        FROM clustered
        WHERE cid IS NOT NULL
        GROUP BY cid
        ORDER BY cid"
    )))
    .bind(branch_id)
    .bind(q.eps)
    .bind(q.min_points)
    .fetch_all(pool)
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|row| Cluster {
                cluster_id: row.get("cluster_id"),
                feature_count: row.get("cnt"),
                centroid_geojson: row.get("centroid"),
            })
            .collect(),
    ))
}

// ─── Anomaly Detection ──────────────────────────────────────────────

#[derive(Serialize)]
struct Anomaly {
    feature_id: Uuid,
    anomaly_type: String,
    description: String,
}

async fn anomaly_detection(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
) -> Result<Json<Vec<Anomaly>>, AnalyticsError> {
    // Detect: features far from centroid (spatial outliers) and self-intersecting
    let (pool, live) = live_features(&store, branch_id).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{live},
        centroid AS (
            SELECT ST_Centroid(ST_Collect(geometry)) as center FROM live
        ),
        distances AS (
            SELECT feature_id, ST_Distance(geometry::geography, center::geography) as distance
            FROM live, centroid
        )
        SELECT feature_id, 'spatial_outlier' as atype,
            'Distance from the dataset centroid is more than 3 standard deviations above the mean distance' as descr
        FROM distances
        WHERE distance > (SELECT AVG(distance) + 3 * STDDEV(distance) FROM distances)
        UNION ALL
        SELECT feature_id, 'self_intersection' as atype,
            'Geometry contains self-intersections' as descr
        FROM live
        WHERE NOT ST_IsSimple(geometry)"
    )))
    .bind(branch_id)
    .fetch_all(pool)
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|row| Anomaly {
                feature_id: row.get("feature_id"),
                anomaly_type: row.get("atype"),
                description: row.get("descr"),
            })
            .collect(),
    ))
}

// ─── Spatial Statistics ─────────────────────────────────────────────

#[derive(Serialize)]
struct SpatialStats {
    feature_count: i64,
    total_area_sq_meters: f64,
    total_length_meters: f64,
    bbox: Option<serde_json::Value>,
    centroid: Option<serde_json::Value>,
}

async fn spatial_stats(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
) -> Result<Json<SpatialStats>, AnalyticsError> {
    let (pool, live) = live_features(&store, branch_id).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{live}
        SELECT
            COUNT(*) as cnt,
            COALESCE(SUM(ST_Area(geometry::geography)), 0) as total_area,
            COALESCE(SUM(ST_Length(geometry::geography)), 0) as total_length,
            ST_AsGeoJSON(ST_Extent(geometry))::jsonb as bbox,
            ST_AsGeoJSON(ST_Centroid(ST_Collect(geometry)))::jsonb as centroid
        FROM live"
    )))
    .bind(branch_id)
    .fetch_one(pool)
    .await?;

    Ok(Json(SpatialStats {
        feature_count: row.get("cnt"),
        total_area_sq_meters: row.get("total_area"),
        total_length_meters: row.get("total_length"),
        bbox: row.get("bbox"),
        centroid: row.get("centroid"),
    }))
}

// ─── Error Handling ─────────────────────────────────────────────────

enum AnalyticsError {
    Db(sqlx::Error),
    Store(StoreError),
    NotFound(String),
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
            AnalyticsError::NotFound(msg) => (StatusCode::NOT_FOUND, msg),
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
