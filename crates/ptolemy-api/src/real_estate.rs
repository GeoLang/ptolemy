// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

//! Real-estate domain endpoints: parcel search, split and merge, and comparable sales.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use ptolemy_storage::ParcelEdit;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Actor, AppState};

pub fn real_estate_routes() -> Router<AppState> {
    Router::new()
        .route("/parcels/search", get(parcel_search))
        .route("/branches/{id}/parcels/split", post(split_parcel))
        .route("/branches/{id}/parcels/merge", post(merge_parcels))
        .route("/comps/search", get(comps_search))
}

// ─── Parcel Search ──────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ParcelSearchParams {
    /// Branch holding parcel data
    branch_id: Uuid,
    /// Search type: "apn", "address", "owner", or "bbox"
    #[serde(rename = "type")]
    search_type: String,
    /// Query string (APN number, address fragment, or owner name)
    #[serde(default)]
    q: Option<String>,
    /// Bounding box for spatial search
    #[serde(default)]
    min_x: Option<f64>,
    #[serde(default)]
    min_y: Option<f64>,
    #[serde(default)]
    max_x: Option<f64>,
    #[serde(default)]
    max_y: Option<f64>,
    #[serde(default = "default_limit")]
    limit: i64,
}

fn default_limit() -> i64 {
    50
}

#[derive(Serialize)]
struct ParcelResult {
    id: Uuid,
    apn: Option<String>,
    address: Option<String>,
    owner: Option<String>,
    zoning: Option<String>,
    sqft: Option<f64>,
    properties: serde_json::Value,
    geometry_wkb_hex: String,
}

async fn parcel_search(
    State(store): State<AppState>,
    Query(params): Query<ParcelSearchParams>,
) -> Result<Json<Vec<ParcelResult>>, RealEstateError> {
    let limit = params.limit.clamp(1, 500);

    let features = match params.search_type.as_str() {
        "bbox" => {
            let (min_x, min_y, max_x, max_y) = (
                params.min_x.unwrap_or(-180.0),
                params.min_y.unwrap_or(-90.0),
                params.max_x.unwrap_or(180.0),
                params.max_y.unwrap_or(90.0),
            );
            store
                .features_in_bbox(params.branch_id, min_x, min_y, max_x, max_y, limit)
                .await
                .map_err(RealEstateError::Store)?
        }
        "apn" | "address" | "owner" => store
            .search_features_by_property(
                params.branch_id,
                params.search_type.as_str(),
                &params.q.unwrap_or_default(),
                limit,
            )
            .await
            .map_err(RealEstateError::Store)?,
        _ => {
            return Err(RealEstateError::BadRequest(
                "type must be apn, address, owner, or bbox".into(),
            ));
        }
    };

    let results: Vec<ParcelResult> = features
        .into_iter()
        .map(|f| {
            let props = &f.properties;
            ParcelResult {
                id: f.id,
                apn: props.get("apn").and_then(|v| v.as_str()).map(String::from),
                address: props
                    .get("address")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                owner: props
                    .get("owner")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                zoning: props
                    .get("zoning")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                sqft: props.get("sqft").and_then(|v| v.as_f64()),
                properties: f.properties,
                geometry_wkb_hex: hex::encode(&f.geometry_wkb),
            }
        })
        .collect();

    Ok(Json(results))
}

// ─── Parcel Split and Merge ─────────────────────────────────────────

#[derive(Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
enum CutLine {
    LineString { coordinates: Vec<[f64; 2]> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SplitParcelRequest {
    parcel_id: Uuid,
    cut_line: CutLine,
    author: String,
}

async fn split_parcel(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    actor: Actor,
    Json(req): Json<SplitParcelRequest>,
) -> Result<(StatusCode, Json<ParcelEdit>), RealEstateError> {
    let CutLine::LineString { coordinates } = req.cut_line;
    let edit = store
        .split_parcel(
            branch_id,
            req.parcel_id,
            &coordinates,
            actor.or_body(&req.author),
            &actor.writer(),
        )
        .await
        .map_err(RealEstateError::Store)?;
    Ok((StatusCode::CREATED, Json(edit)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeParcelsRequest {
    parcel_ids: Vec<Uuid>,
    author: String,
}

async fn merge_parcels(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    actor: Actor,
    Json(req): Json<MergeParcelsRequest>,
) -> Result<(StatusCode, Json<ParcelEdit>), RealEstateError> {
    let edit = store
        .merge_parcels(
            branch_id,
            &req.parcel_ids,
            actor.or_body(&req.author),
            &actor.writer(),
        )
        .await
        .map_err(RealEstateError::Store)?;
    Ok((StatusCode::CREATED, Json(edit)))
}

// ─── Comparable Sales Search ────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompsSearchParams {
    /// Branch holding sales data
    branch_id: Uuid,
    /// Center longitude
    lng: f64,
    /// Center latitude
    lat: f64,
    /// Search radius in meters
    #[serde(default = "default_radius")]
    radius_m: f64,
    /// Max age of sales in days
    #[serde(default = "default_max_days")]
    max_days: u32,
    /// Min square footage
    #[serde(default)]
    min_sqft: Option<f64>,
    /// Max square footage
    #[serde(default)]
    max_sqft: Option<f64>,
    #[serde(default = "default_limit")]
    limit: i64,
}

fn default_radius() -> f64 {
    1600.0 // ~1 mile
}

fn default_max_days() -> u32 {
    365
}

#[derive(Serialize)]
struct CompResult {
    id: Uuid,
    address: Option<String>,
    sale_price: Option<f64>,
    sale_date: Option<String>,
    sqft: Option<f64>,
    price_per_sqft: Option<f64>,
    distance_m: f64,
    properties: serde_json::Value,
}

async fn comps_search(
    State(store): State<AppState>,
    Query(params): Query<CompsSearchParams>,
) -> Result<Json<CompsResponse>, RealEstateError> {
    let limit = params.limit.clamp(1, 200);

    if !params.radius_m.is_finite() || params.radius_m < 0.0 {
        return Err(RealEstateError::BadRequest(
            "radius_m must be 0 or more".into(),
        ));
    }
    let features = store
        .features_within_distance(params.branch_id, params.lng, params.lat, params.radius_m)
        .await
        .map_err(RealEstateError::Store)?;

    // Filter by date and sqft
    let cutoff_days = params.max_days as i64;
    let now = time::OffsetDateTime::now_utc();

    let results: Vec<CompResult> = features
        .into_iter()
        .filter(|(f, _)| {
            let props = &f.properties;
            // Filter by sqft range
            if let Some(sqft) = props.get("sqft").and_then(|v| v.as_f64()) {
                if params.min_sqft.is_some_and(|min| sqft < min) {
                    return false;
                }
                if params.max_sqft.is_some_and(|max| sqft > max) {
                    return false;
                }
            }
            // Filter by sale date
            if let Some(date_str) = props.get("sale_date").and_then(|v| v.as_str())
                && let Ok(d) = time::Date::parse(
                    date_str,
                    &time::format_description::well_known::Iso8601::DEFAULT,
                )
            {
                let sale_dt = d.midnight().assume_utc();
                let age = now - sale_dt;
                if age.whole_days() > cutoff_days {
                    return false;
                }
            }
            true
        })
        .take(limit as usize)
        .map(|(f, distance_m)| {
            let props = &f.properties;
            let sqft = props.get("sqft").and_then(|v| v.as_f64());
            let sale_price = props.get("sale_price").and_then(|v| v.as_f64());
            let price_per_sqft = match (sale_price, sqft) {
                (Some(p), Some(s)) if s > 0.0 => Some(p / s),
                _ => None,
            };

            CompResult {
                id: f.id,
                address: props
                    .get("address")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                sale_price,
                sale_date: props
                    .get("sale_date")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                sqft,
                price_per_sqft,
                distance_m,
                properties: f.properties,
            }
        })
        .collect();

    // Summary stats
    let prices: Vec<f64> = results.iter().filter_map(|r| r.sale_price).collect();
    let summary = if prices.is_empty() {
        None
    } else {
        let sum: f64 = prices.iter().sum();
        let count = prices.len() as f64;
        let avg = sum / count;
        let min = prices.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = prices.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let mut sorted = prices.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let median = sorted[sorted.len() / 2];
        Some(CompsSummary {
            count: prices.len(),
            avg_price: avg,
            median_price: median,
            min_price: min,
            max_price: max,
        })
    };

    Ok(Json(CompsResponse { results, summary }))
}

#[derive(Serialize)]
struct CompsResponse {
    results: Vec<CompResult>,
    summary: Option<CompsSummary>,
}

#[derive(Serialize)]
struct CompsSummary {
    count: usize,
    avg_price: f64,
    median_price: f64,
    min_price: f64,
    max_price: f64,
}

// ─── Error ──────────────────────────────────────────────────────────

enum RealEstateError {
    Store(ptolemy_storage::StoreError),
    BadRequest(String),
}

impl IntoResponse for RealEstateError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            RealEstateError::Store(e) => crate::errors::store_error_status(&e),
            RealEstateError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
        };
        (status, Json(serde_json::json!({"error": message}))).into_response()
    }
}
