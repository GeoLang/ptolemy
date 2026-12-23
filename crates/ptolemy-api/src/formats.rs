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
use ptolemy_core::external::ExternalSource;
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
    let order = ExternalSource::page_order(external.as_ref(), "id");
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id, properties,
                ST_AsGeoJSON(ST_Transform(geometry, $4))::jsonb as geojson
         FROM {source} f
         WHERE branch_id = $1
         ORDER BY {order}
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

const EXPORTED_CSV_HEADER: [&str; 5] = [
    "id",
    "longitude",
    "latitude",
    "properties",
    "geometry_wkb_hex",
];

fn point_wkb(longitude: f64, latitude: f64) -> Vec<u8> {
    // wkb starts with 1 for little-endian, then the geometry type, 1 for a point
    let mut wkb = vec![1];
    wkb.extend_from_slice(&1u32.to_le_bytes());
    wkb.extend_from_slice(&longitude.to_le_bytes());
    wkb.extend_from_slice(&latitude.to_le_bytes());
    wkb
}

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
    let order = ExternalSource::page_order(external.as_ref(), "id");
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id, ST_X(ST_Centroid(geometry)) as lng, ST_Y(ST_Centroid(geometry)) as lat,
                ST_AsBinary(geometry, 'NDR') as geometry_wkb, properties::text as props
         FROM {source} f WHERE branch_id = $1 ORDER BY {order} LIMIT $2 OFFSET $3"
    )))
    .bind(branch_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(store.source_pool(external.as_ref()).await?)
    .await?;

    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record(EXPORTED_CSV_HEADER)
        .map_err(|e| FormatError::Encode(e.to_string()))?;
    for r in &rows {
        let longitude: Option<f64> = r.get("lng");
        let latitude: Option<f64> = r.get("lat");
        let geometry_wkb: Option<Vec<u8>> = r.get("geometry_wkb");
        let centroid_wkb = longitude.zip(latitude).map(|(x, y)| point_wkb(x, y));
        let geometry_wkb_hex = if geometry_wkb == centroid_wkb {
            String::new()
        } else {
            geometry_wkb.map(hex::encode).unwrap_or_default()
        };
        writer
            .write_record([
                r.get::<Uuid, _>("id").to_string(),
                longitude.map(|x| x.to_string()).unwrap_or_default(),
                latitude.map(|y| y.to_string()).unwrap_or_default(),
                r.get("props"),
                geometry_wkb_hex,
            ])
            .map_err(|e| FormatError::Encode(e.to_string()))?;
    }
    let csv = writer
        .into_inner()
        .map_err(|e| FormatError::Encode(e.to_string()))?;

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
    let order = ExternalSource::page_order(external.as_ref(), "id");
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT ST_AsGeoJSON(geometry)::text as geojson_geom,
                properties
         FROM {source} f
         WHERE branch_id = $1 AND geometry IS NOT NULL
         ORDER BY {order}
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
    ptolemy_core::geoconvert::ensure_geojson_is_wgs84(&body)
        .map_err(|e| FormatError::Bad(e.to_string()))?;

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

struct CsvFeature {
    geometry_wkb: Vec<u8>,
    properties: serde_json::Value,
}

fn csv_point_wkb(longitude: &str, latitude: &str) -> Result<Vec<u8>, String> {
    if longitude.is_empty() && latitude.is_empty() {
        return Err("no geometry".into());
    }
    let coordinate = |text: &str, name: &str| {
        text.parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .ok_or_else(|| format!("invalid {name}"))
    };
    Ok(point_wkb(
        coordinate(longitude, "longitude")?,
        coordinate(latitude, "latitude")?,
    ))
}

fn exported_csv_feature(record: &csv::StringRecord) -> Result<CsvFeature, String> {
    let cells: Vec<&str> = record.iter().collect();
    let [_, longitude, latitude, properties, geometry_wkb_hex] = cells[..] else {
        return Err("not enough columns".into());
    };
    let geometry_wkb = match geometry_wkb_hex {
        "" => csv_point_wkb(longitude, latitude)?,
        encoded => hex::decode(encoded).map_err(|_| "invalid geometry_wkb_hex")?,
    };
    let properties = serde_json::from_str(properties).map_err(|_| "properties is not JSON")?;
    Ok(CsvFeature {
        geometry_wkb,
        properties,
    })
}

fn csv_value(text: &str) -> serde_json::Value {
    if let Ok(integer) = text.parse::<i64>()
        && integer.to_string() == text
    {
        return integer.into();
    }
    let shortest = match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.'),
        false => text,
    };
    text.parse::<f64>()
        .ok()
        // codes such as 00123 and 12E4 parse as numbers but print back as other text
        .filter(|number| number.to_string() == shortest)
        .and_then(serde_json::Number::from_f64)
        .map_or_else(
            || serde_json::Value::String(text.to_string()),
            serde_json::Value::Number,
        )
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
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .trim(csv::Trim::All)
        .from_reader(req.csv.as_bytes());
    let headers = reader
        .headers()
        .map_err(|e| FormatError::Bad(e.to_string()))?
        .clone();
    if headers.is_empty() {
        return Err(FormatError::Bad("empty CSV".into()));
    }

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

    let records = reader
        .records()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| FormatError::Bad(e.to_string()))?;
    if records.len() > 50_000 {
        return Err(FormatError::Bad("maximum 50,000 rows per import".into()));
    }

    let is_export = headers.iter().eq(EXPORTED_CSV_HEADER);
    let point_feature = |record: &csv::StringRecord| {
        let (Some(longitude), Some(latitude)) = (record.get(lng_idx), record.get(lat_idx)) else {
            return Err("not enough columns".to_string());
        };
        let properties = headers
            .iter()
            .zip(record)
            .enumerate()
            .filter(|(i, _)| *i != lng_idx && *i != lat_idx)
            .map(|(_, (header, text))| (header.to_string(), csv_value(text)))
            .collect();
        Ok(CsvFeature {
            geometry_wkb: csv_point_wkb(longitude, latitude)?,
            properties: serde_json::Value::Object(properties),
        })
    };

    let mut ops = Vec::with_capacity(records.len());
    let mut errors = Vec::new();

    for (index, record) in records.iter().enumerate() {
        let feature = if record.len() > headers.len() {
            Err("more columns than the header".to_string())
        } else if is_export {
            exported_csv_feature(record)
        } else {
            point_feature(record)
        };
        match feature {
            Ok(CsvFeature {
                geometry_wkb,
                properties,
            }) => ops.push(ptolemy_core::diff::DiffOp::Insert {
                feature_id: Uuid::now_v7(),
                geometry_wkb,
                properties,
                native: None,
                valid_from: None,
                valid_to: None,
            }),
            Err(reason) => errors.push(format!("row {}: {reason}", index + 1)),
        }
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
    let wkb = crate::geometry_from_hex(&req.geometry_wkb_hex).map_err(FormatError::Bad)?;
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

    #[test]
    fn csv_value_keeps_text_a_number_cannot_hold() {
        for text in [
            "00123",
            "12E4",
            "NaN",
            "inf",
            "+5",
            "1,234",
            "",
            "12345678901234567890",
        ] {
            assert_eq!(csv_value(text), serde_json::json!(text), "{text}");
        }
        for (text, number) in [
            ("10", 10),
            ("-3", -3),
            ("9007199254740993", 9007199254740993_i64),
        ] {
            assert_eq!(csv_value(text), serde_json::json!(number), "{text}");
        }
        for (text, number) in [
            ("-0.25", -0.25),
            ("1.50", 1.5),
            ("3.00", 3.0),
            ("-79.38318400000001", -79.38318400000001),
        ] {
            assert_eq!(csv_value(text), serde_json::json!(number), "{text}");
        }
    }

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
