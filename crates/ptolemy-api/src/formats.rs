// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

//! Format conversion API — export to/from GeoJSON, GeoPackage, Shapefile, FlatGeobuf, CSV.
//! Also CRS transformation via PostGIS (PROJ-backed ST_Transform).

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde::Deserialize;
use sqlx::Row;
use uuid::Uuid;

use crate::{AppState, auth::Actor, routes::MAX_FEATURE_PAGE};

// 50,000 parcel polygons as GeoJSON run to tens of MB, past axum's 2 MB default
const MAX_IMPORT_BODY: usize = 64 * 1024 * 1024;

pub fn format_routes() -> Router<AppState> {
    Router::new()
        .route("/branches/{id}/export/geojson", get(export_geojson))
        .route("/branches/{id}/export/csv", get(export_csv))
        .route("/branches/{id}/export/flatgeobuf", get(export_flatgeobuf))
        .route(
            "/branches/{id}/import/geojson",
            post(import_geojson).layer(DefaultBodyLimit::max(MAX_IMPORT_BODY)),
        )
        .route(
            "/branches/{id}/import/csv",
            post(import_csv).layer(DefaultBodyLimit::max(MAX_IMPORT_BODY)),
        )
        .route("/branches/{id}/transform", post(transform_crs))
        .route("/crs/search", get(search_crs))
        .route("/crs/{srid}", get(get_crs_info))
}

// ─── Export: GeoJSON ────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportQuery {
    limit: Option<i64>,
    offset: Option<i64>,
    srid: Option<i32>,
}

async fn export_geojson(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Query(q): Query<ExportQuery>,
) -> Result<axum::response::Response, FormatError> {
    let target_srid = q.srid.unwrap_or(4326);
    let limit = q
        .limit
        .unwrap_or(MAX_FEATURE_PAGE)
        .clamp(1, MAX_FEATURE_PAGE);
    let offset = q.offset.unwrap_or(0);

    let (external, source) = store.features_source(branch_id).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id, properties,
                ST_AsGeoJSON(ST_Transform(geometry, $4))::jsonb as geojson
         FROM {source} f
         WHERE branch_id = $1
         ORDER BY id
         LIMIT $2 OFFSET $3"
    )))
    .bind(branch_id)
    .bind(limit)
    .bind(offset)
    .bind(target_srid)
    .fetch_all(store.source_pool(external.as_ref()).await?)
    .await?;

    let features: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "type": "Feature",
                "id": r.get::<Uuid, _>("id"),
                "geometry": r.get::<Option<serde_json::Value>, _>("geojson"),
                "properties": r.get::<serde_json::Value, _>("properties"),
            })
        })
        .collect();

    let fc = serde_json::json!({
        "type": "FeatureCollection",
        "features": features,
        "crs": {"type": "name", "properties": {"name": format!("EPSG:{target_srid}")}},
    });

    let body = serde_json::to_string_pretty(&fc).unwrap_or_default();
    Ok((
        StatusCode::OK,
        [
            ("content-type", "application/geo+json"),
            (
                "content-disposition",
                "attachment; filename=\"export.geojson\"",
            ),
        ],
        body,
    )
        .into_response())
}

// ─── Export: CSV ────────────────────────────────────────────────────

async fn export_csv(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Query(q): Query<ExportQuery>,
) -> Result<axum::response::Response, FormatError> {
    let limit = q
        .limit
        .unwrap_or(MAX_FEATURE_PAGE)
        .clamp(1, MAX_FEATURE_PAGE);
    let offset = q.offset.unwrap_or(0);

    let (external, source) = store.features_source(branch_id).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id, ST_X(ST_Centroid(geometry)) as lng, ST_Y(ST_Centroid(geometry)) as lat,
                properties::text as props
         FROM {source} f WHERE branch_id = $1 ORDER BY id LIMIT $2 OFFSET $3"
    )))
    .bind(branch_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(store.source_pool(external.as_ref()).await?)
    .await?;

    let mut csv = String::from("id,longitude,latitude,properties\n");
    for r in &rows {
        let id: Uuid = r.get("id");
        let lng: Option<f64> = r.get("lng");
        let lat: Option<f64> = r.get("lat");
        let props: Option<String> = r.get("props");
        csv.push_str(&format!(
            "{},{},{},\"{}\"\n",
            id,
            lng.unwrap_or(0.0),
            lat.unwrap_or(0.0),
            props.unwrap_or_default().replace('"', "\"\"")
        ));
    }

    Ok((
        StatusCode::OK,
        [
            ("content-type", "text/csv"),
            ("content-disposition", "attachment; filename=\"export.csv\""),
        ],
        csv,
    )
        .into_response())
}

// ─── Export: FlatGeobuf ─────────────────────────────────────────────

fn encode_flatgeobuf(features: &[serde_json::Value]) -> Result<Vec<u8>, String> {
    use flatgeobuf::{FgbWriter, FgbWriterOptions, GeometryType};
    use geozero::GeozeroDatasource;
    use geozero::geojson::GeoJsonReader;

    let mut fgb = FgbWriter::create_with_options(
        "export",
        GeometryType::Unknown,
        FgbWriterOptions {
            write_index: true,
            detect_type: false,
            promote_to_multi: false,
            ..Default::default()
        },
    )
    .map_err(|e| e.to_string())?;

    let fc = serde_json::json!({
        "type": "FeatureCollection",
        "features": features,
    });
    let json = serde_json::to_vec(&fc).map_err(|e| e.to_string())?;
    let mut input = std::io::Cursor::new(json);
    GeoJsonReader(&mut input)
        .process(&mut fgb)
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    fgb.write(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

async fn export_flatgeobuf(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Query(q): Query<ExportQuery>,
) -> Result<axum::response::Response, FormatError> {
    let limit = q
        .limit
        .unwrap_or(MAX_FEATURE_PAGE)
        .clamp(1, MAX_FEATURE_PAGE);
    let (external, source) = store.features_source(branch_id).await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT ST_AsGeoJSON(geometry)::text as geojson_geom,
                properties
         FROM {source} f
         WHERE branch_id = $1 AND geometry IS NOT NULL
         ORDER BY id
         LIMIT $2"
    )))
    .bind(branch_id)
    .bind(limit)
    .fetch_all(store.source_pool(external.as_ref()).await?)
    .await?;

    let features: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            let geom: String = r.get("geojson_geom");
            let props: serde_json::Value = r.get("properties");
            serde_json::json!({
                "type": "Feature",
                "geometry": serde_json::from_str::<serde_json::Value>(&geom).unwrap_or_default(),
                "properties": props,
            })
        })
        .collect();

    let count = features.len();
    let body = encode_flatgeobuf(&features).map_err(FormatError::Encode)?;
    Ok(axum::response::Response::builder()
        .header("content-type", "application/flatgeobuf")
        .header("content-disposition", "attachment; filename=\"export.fgb\"")
        .header("x-feature-count", count.to_string())
        .body(axum::body::Body::from(body))
        .unwrap())
}

// ─── Import: GeoJSON ────────────────────────────────────────────────

fn default_import_message() -> String {
    "GeoJSON import".to_string()
}

fn default_author() -> String {
    "import".to_string()
}

#[derive(serde::Serialize)]
struct ImportResult {
    imported: usize,
    skipped: usize,
    changeset_id: Option<Uuid>,
    errors: Vec<String>,
}

/// An import that stored nothing but was given rows to store is not a success,
/// so it answers 422 with the same body. A partial import stays 200: the caller
/// gets the count and the per-row errors.
fn import_response(result: ImportResult) -> (StatusCode, Json<ImportResult>) {
    let status = if result.imported == 0 && result.skipped > 0 {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    (status, Json(result))
}

/// Store parsed features as one changeset, or nothing at all when every row was
/// rejected: an empty changeset would advance the branch head for no content.
/// Going through `commit` is what makes imported features visible to branch
/// reads, which resolve a feature by walking the changeset chain.
async fn commit_imported(
    store: &AppState,
    branch_id: Uuid,
    message: &str,
    author: &str,
    ops: &[ptolemy_core::diff::DiffOp],
    actor: &Actor,
) -> Result<Option<Uuid>, FormatError> {
    if ops.is_empty() {
        return Ok(None);
    }
    let changeset = store
        .commit(branch_id, message, author, ops, &actor.writer())
        .await?;
    Ok(Some(changeset.id))
}

async fn import_geojson(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    actor: Actor,
    Json(body): Json<serde_json::Value>,
) -> Result<(StatusCode, Json<ImportResult>), FormatError> {
    store
        .ensure_branch_writable(branch_id, &actor.writer())
        .await?;
    let features = body
        .get("features")
        .and_then(|f| f.as_array())
        .ok_or_else(|| {
            FormatError::Bad("expected GeoJSON FeatureCollection with 'features' array".into())
        })?;

    let message = body
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("GeoJSON import");
    let author = actor.or_body(
        body.get("author")
            .and_then(|a| a.as_str())
            .unwrap_or("import"),
    );

    if features.len() > 50_000 {
        return Err(FormatError::Bad(
            "maximum 50,000 features per import".into(),
        ));
    }

    let mut ops = Vec::with_capacity(features.len());
    let mut errors = Vec::new();

    for (i, feature) in features.iter().enumerate() {
        let geometry = match feature.get("geometry") {
            Some(g) if !g.is_null() => g,
            _ => {
                errors.push(format!("feature {i}: no geometry"));
                continue;
            }
        };
        let geometry_wkb = match ptolemy_core::geoconvert::geojson_to_wkb(geometry) {
            Ok(wkb) => wkb,
            Err(e) => {
                errors.push(format!("feature {i}: {e}"));
                continue;
            }
        };
        ops.push(ptolemy_core::diff::DiffOp::Insert {
            feature_id: Uuid::now_v7(),
            geometry_wkb,
            properties: feature
                .get("properties")
                .cloned()
                .unwrap_or(serde_json::json!({})),
            native: None,
            valid_from: None,
            valid_to: None,
        });
    }

    let changeset_id = commit_imported(&store, branch_id, message, author, &ops, &actor).await?;

    Ok(import_response(ImportResult {
        imported: ops.len(),
        skipped: errors.len(),
        changeset_id,
        errors,
    }))
}

// ─── Import: CSV ────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportCsvRequest {
    /// CSV content as a string.
    csv: String,
    /// Column name for longitude (default: "longitude" or "lng" or "lon" or "x").
    lng_column: Option<String>,
    /// Column name for latitude (default: "latitude" or "lat" or "y").
    lat_column: Option<String>,
    /// Changeset message.
    #[serde(default = "default_import_message")]
    message: String,
    /// Author.
    #[serde(default = "default_author")]
    author: String,
}

async fn import_csv(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    actor: Actor,
    Json(req): Json<ImportCsvRequest>,
) -> Result<(StatusCode, Json<ImportResult>), FormatError> {
    store
        .ensure_branch_writable(branch_id, &actor.writer())
        .await?;
    let lines: Vec<&str> = req.csv.lines().collect();
    if lines.is_empty() {
        return Err(FormatError::Bad("empty CSV".into()));
    }

    let headers: Vec<&str> = lines[0]
        .split(',')
        .map(|h| h.trim().trim_matches('"'))
        .collect();

    // Find lng/lat columns
    let lng_col = req.lng_column.as_deref().unwrap_or("");
    let lat_col = req.lat_column.as_deref().unwrap_or("");

    let lng_idx = headers.iter().position(|h| {
        let h_lower = h.to_lowercase();
        if !lng_col.is_empty() {
            h_lower == lng_col.to_lowercase()
        } else {
            matches!(h_lower.as_str(), "longitude" | "lng" | "lon" | "x")
        }
    });
    let lat_idx = headers.iter().position(|h| {
        let h_lower = h.to_lowercase();
        if !lat_col.is_empty() {
            h_lower == lat_col.to_lowercase()
        } else {
            matches!(h_lower.as_str(), "latitude" | "lat" | "y")
        }
    });

    let (lng_idx, lat_idx) = match (lng_idx, lat_idx) {
        (Some(x), Some(y)) => (x, y),
        _ => {
            return Err(FormatError::Bad(
                "could not find longitude/latitude columns; specify lng_column and lat_column"
                    .into(),
            ));
        }
    };

    if lines.len() > 50_001 {
        return Err(FormatError::Bad("maximum 50,000 rows per import".into()));
    }

    let mut ops = Vec::with_capacity(lines.len().saturating_sub(1));
    let mut errors = Vec::new();

    for (row_num, line) in lines.iter().enumerate().skip(1) {
        let cols: Vec<&str> = line
            .split(',')
            .map(|c| c.trim().trim_matches('"'))
            .collect();
        if cols.len() <= lng_idx.max(lat_idx) {
            errors.push(format!("row {row_num}: not enough columns"));
            continue;
        }

        let lng: f64 = match cols[lng_idx].parse() {
            Ok(v) => v,
            Err(_) => {
                errors.push(format!("row {row_num}: invalid longitude"));
                continue;
            }
        };
        let lat: f64 = match cols[lat_idx].parse() {
            Ok(v) => v,
            Err(_) => {
                errors.push(format!("row {row_num}: invalid latitude"));
                continue;
            }
        };

        // Build properties from all other columns
        let mut props = serde_json::Map::new();
        for (i, header) in headers.iter().enumerate() {
            if i != lng_idx
                && i != lat_idx
                && let Some(&val) = cols.get(i)
            {
                props.insert(
                    header.to_string(),
                    if let Ok(n) = val.parse::<f64>() {
                        serde_json::Value::Number(
                            serde_json::Number::from_f64(n)
                                .unwrap_or_else(|| serde_json::Number::from(0)),
                        )
                    } else {
                        serde_json::Value::String(val.to_string())
                    },
                );
            }
        }

        let point = serde_json::json!({"type": "Point", "coordinates": [lng, lat]});
        let geometry_wkb = match ptolemy_core::geoconvert::geojson_to_wkb(&point) {
            Ok(wkb) => wkb,
            Err(e) => {
                errors.push(format!("row {row_num}: {e}"));
                continue;
            }
        };
        ops.push(ptolemy_core::diff::DiffOp::Insert {
            feature_id: Uuid::now_v7(),
            geometry_wkb,
            properties: serde_json::Value::Object(props),
            native: None,
            valid_from: None,
            valid_to: None,
        });
    }

    let changeset_id = commit_imported(
        &store,
        branch_id,
        &req.message,
        actor.or_body(&req.author),
        &ops,
        &actor,
    )
    .await?;

    Ok(import_response(ImportResult {
        imported: ops.len(),
        skipped: errors.len(),
        changeset_id,
        errors,
    }))
}

// ─── CRS Transform ─────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransformRequest {
    from_srid: i32,
    to_srid: i32,
    geometry_wkb_hex: String,
}

async fn transform_crs(
    State(store): State<AppState>,
    Path(_branch_id): Path<Uuid>,
    Json(req): Json<TransformRequest>,
) -> Result<Json<serde_json::Value>, FormatError> {
    let wkb =
        hex::decode(&req.geometry_wkb_hex).map_err(|_| FormatError::Bad("invalid hex".into()))?;
    let row = sqlx::query(
        "SELECT ST_AsGeoJSON(ST_Transform(ST_GeomFromWKB($1, $2), $3))::jsonb as geojson,
                ST_AsHexEWKB(ST_Transform(ST_GeomFromWKB($1, $2), $3)) as wkb_hex",
    )
    .bind(&wkb)
    .bind(req.from_srid)
    .bind(req.to_srid)
    .fetch_one(store.read_pool())
    .await?;

    Ok(Json(serde_json::json!({
        "from_srid": req.from_srid,
        "to_srid": req.to_srid,
        "geometry": row.get::<serde_json::Value, _>("geojson"),
        "wkb_hex": row.get::<String, _>("wkb_hex"),
    })))
}

// ─── CRS Lookup ─────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CrsSearchQuery {
    q: String,
    limit: Option<i64>,
}

async fn search_crs(
    State(store): State<AppState>,
    Query(q): Query<CrsSearchQuery>,
) -> Result<Json<serde_json::Value>, FormatError> {
    let rows = sqlx::query(
        "SELECT srid, auth_name, auth_srid, srtext, proj4text
         FROM spatial_ref_sys
         WHERE srtext ILIKE '%' || $1 || '%'
            OR auth_name || ':' || auth_srid::text ILIKE '%' || $1 || '%'
         LIMIT $2",
    )
    .bind(&q.q)
    .bind(q.limit.unwrap_or(20))
    .fetch_all(store.read_pool())
    .await?;

    let results: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "srid": r.get::<i32, _>("srid"),
                "authority": r.get::<String, _>("auth_name"),
                "code": r.get::<i32, _>("auth_srid"),
                "wkt": r.get::<Option<String>, _>("srtext"),
                "proj4": r.get::<Option<String>, _>("proj4text"),
            })
        })
        .collect();

    Ok(Json(serde_json::json!({"results": results})))
}

async fn get_crs_info(
    State(store): State<AppState>,
    Path(srid): Path<i32>,
) -> Result<Json<serde_json::Value>, FormatError> {
    let r = sqlx::query(
        "SELECT srid, auth_name, auth_srid, srtext, proj4text FROM spatial_ref_sys WHERE srid = $1",
    )
    .bind(srid)
    .fetch_optional(store.read_pool())
    .await?
    .ok_or(FormatError::NotFound)?;

    Ok(Json(serde_json::json!({
        "srid": r.get::<i32, _>("srid"),
        "authority": r.get::<String, _>("auth_name"),
        "code": r.get::<i32, _>("auth_srid"),
        "wkt": r.get::<Option<String>, _>("srtext"),
        "proj4": r.get::<Option<String>, _>("proj4text"),
    })))
}

enum FormatError {
    Db(sqlx::Error),
    Store(ptolemy_storage::StoreError),
    NotFound,
    Bad(String),
    Encode(String),
}
impl From<sqlx::Error> for FormatError {
    fn from(e: sqlx::Error) -> Self {
        FormatError::Db(e)
    }
}
impl From<ptolemy_storage::StoreError> for FormatError {
    fn from(e: ptolemy_storage::StoreError) -> Self {
        FormatError::Store(e)
    }
}
impl IntoResponse for FormatError {
    fn into_response(self) -> axum::response::Response {
        let (s, m) = match self {
            FormatError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
            FormatError::Bad(msg) => (StatusCode::BAD_REQUEST, msg),
            FormatError::Store(e) => crate::errors::store_error_status(&e),
            FormatError::Encode(e) => {
                tracing::error!("formats encode error: {e}");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
            }
            FormatError::Db(e) => {
                crate::errors::log_db_error("formats", &e);
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
            }
        };
        (s, Json(serde_json::json!({"error": m}))).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FGB_MAGIC: &[u8] = b"fgb\x03fgb\x00";

    fn point_feature() -> serde_json::Value {
        serde_json::json!({
            "type": "Feature",
            "geometry": {"type": "Point", "coordinates": [1.0, 2.0]},
            "properties": {"name": "one"},
        })
    }

    #[test]
    fn encode_flatgeobuf_is_not_a_geojson_feature_collection() {
        let bytes = encode_flatgeobuf(&[point_feature()]).expect("encode");
        assert!(
            serde_json::from_slice::<serde_json::Value>(&bytes).is_err(),
            "body must not be JSON, got {}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(bytes.len() >= FGB_MAGIC.len());
        assert_eq!(&bytes[..FGB_MAGIC.len()], FGB_MAGIC);
    }

    #[test]
    fn encode_flatgeobuf_empty_still_has_magic() {
        let bytes = encode_flatgeobuf(&[]).expect("encode");
        assert!(bytes.len() >= FGB_MAGIC.len());
        assert_eq!(&bytes[..FGB_MAGIC.len()], FGB_MAGIC);
    }
}
