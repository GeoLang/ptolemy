// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

//! Data catalog: tags, metadata, listings, and search for datasets.

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use ptolemy_storage::{WriteGrant, writes::DatasetMetadataInput};
use serde::{Deserialize, Serialize};
use sqlx::{Row, postgres::PgRow};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState,
    auth::Actor,
    ogc::{Bbox, OgcError, default_crs},
};

pub fn catalog_routes() -> Router<AppState> {
    Router::new()
        .route("/catalog/search", get(search_datasets))
        .route("/datasets/{id}/tags", get(list_tags).post(add_tag))
        .route(
            "/datasets/{id}/tags/{tag}",
            axum::routing::delete(remove_tag),
        )
        .route(
            "/datasets/{id}/metadata",
            get(get_metadata).put(set_metadata),
        )
        .route(
            "/datasets/{id}/listing",
            post(publish_listing).delete(remove_listing),
        )
}

// ─── Search ─────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    bbox: Option<String>,
    #[serde(default = "default_limit")]
    limit: i64,
}

fn default_limit() -> i64 {
    50
}

const MAX_SEARCH_LIMIT: i64 = 200;

#[derive(Serialize)]
struct Listing {
    id: Uuid,
    name: String,
    description: String,
    license: String,
    license_url: String,
    attribution: String,
    version: String,
    #[serde(with = "time::serde::rfc3339")]
    published_at: OffsetDateTime,
    coverage: Vec<f64>,
    feature_count: i64,
    geometry_type: String,
    visibility: String,
    branch_id: Uuid,
    changed_since_version: bool,
}

const PUBLISHED_LISTINGS: &str =
    "SELECT d.id, d.name, m.description, m.license, m.license_url, m.attribution,
        m.version, m.published_at, m.feature_count, d.geometry_type, d.visibility,
        ARRAY[ST_XMin(m.coverage), ST_YMin(m.coverage),
              ST_XMax(m.coverage), ST_YMax(m.coverage)] AS coverage,
        b.id AS branch_id, b.head IS DISTINCT FROM m.version_changeset_id AS changed_since_version
   FROM datasets d
   JOIN dataset_metadata m ON m.dataset_id = d.id AND m.version IS NOT NULL
   JOIN branches b ON b.dataset_id = d.id AND b.name = 'main'";

fn listing_from_row(row: &PgRow) -> Listing {
    Listing {
        id: row.get("id"),
        name: row.get("name"),
        description: row.get("description"),
        license: row.get("license"),
        license_url: row.get("license_url"),
        attribution: row.get("attribution"),
        version: row.get("version"),
        published_at: row.get("published_at"),
        coverage: row.get("coverage"),
        feature_count: row.get("feature_count"),
        geometry_type: row.get("geometry_type"),
        visibility: row.get("visibility"),
        branch_id: row.get("branch_id"),
        changed_since_version: row.get("changed_since_version"),
    }
}

async fn search_datasets(
    State(store): State<AppState>,
    actor: Actor,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Vec<Listing>>, CatalogError> {
    let reader = actor.reader();
    let words: Vec<&str> = q.q.split_whitespace().collect();
    let bbox = q
        .bbox
        .as_deref()
        .map(|value| Bbox::parse(value, &default_crs()))
        .transpose()?
        .map(|bbox| [bbox.min_x, bbox.min_y, bbox.max_x, bbox.max_y]);
    let visible = ptolemy_storage::visible_datasets_sql("d", 1, 2);
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{PUBLISHED_LISTINGS}
         WHERE {visible}
           AND NOT EXISTS (
               SELECT 1 FROM unnest($3::text[]) AS word
                WHERE strpos(lower(concat_ws(E'\\n', d.name, m.description, m.attribution,
                                             array_to_string(m.keywords, E'\\n'))),
                             lower(word)) = 0)
           AND ($4::text IS NULL OR EXISTS (
               SELECT 1 FROM dataset_tags t WHERE t.dataset_id = d.id AND t.tag = $4))
           AND ($5::float8[] IS NULL OR (
               ST_YMin(m.coverage) <= $5[4] AND ST_YMax(m.coverage) >= $5[2]
               AND CASE WHEN $5[1] <= $5[3]
                        THEN ST_XMin(m.coverage) <= $5[3] AND ST_XMax(m.coverage) >= $5[1]
                        ELSE ST_XMin(m.coverage) <= $5[3] OR ST_XMax(m.coverage) >= $5[1]
                   END))
         ORDER BY d.name
         LIMIT $6"
    )))
    .bind(reader.bypass)
    .bind(reader.id.as_deref())
    .bind(&words)
    .bind(&q.tag)
    .bind(bbox)
    .bind(q.limit.clamp(1, MAX_SEARCH_LIMIT))
    .fetch_all(store.read_pool())
    .await?;

    Ok(Json(rows.iter().map(listing_from_row).collect()))
}

// ─── Listings ───────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishRequest {
    version: String,
}

async fn publish_listing(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Json(req): Json<PublishRequest>,
) -> Result<Json<Listing>, CatalogError> {
    store.publish_dataset(&grant, &req.version).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{PUBLISHED_LISTINGS} WHERE d.id = $1"
    )))
    .bind(grant.id())
    .fetch_one(store.read_pool())
    .await?;
    Ok(Json(listing_from_row(&row)))
}

async fn remove_listing(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
) -> Result<StatusCode, CatalogError> {
    store.unpublish_dataset(&grant).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── Tags ───────────────────────────────────────────────────────────

async fn list_tags(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
) -> Result<Json<Vec<String>>, CatalogError> {
    let tags = sqlx::query_scalar(
        "SELECT ARRAY(SELECT tag FROM dataset_tags WHERE dataset_id = d.id ORDER BY tag)
           FROM datasets d WHERE d.id = $1",
    )
    .bind(dataset_id)
    .fetch_optional(store.read_pool())
    .await?
    .ok_or(CatalogError::NotFound)?;

    Ok(Json(tags))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddTagRequest {
    tag: String,
}

async fn add_tag(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Json(req): Json<AddTagRequest>,
) -> Result<StatusCode, CatalogError> {
    store.add_dataset_tag(&grant, &req.tag).await?;
    Ok(StatusCode::CREATED)
}

/// `{tag}` is the free-text segment the route-template rule exists for: it is
/// only ever a tag string, never the write target.
async fn remove_tag(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Path((_dataset_id, tag)): Path<(Uuid, String)>,
) -> Result<StatusCode, CatalogError> {
    store.remove_dataset_tag(&grant, &tag).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── Metadata ───────────────────────────────────────────────────────

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DatasetMetadata {
    description: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    license_url: Option<String>,
    #[serde(default)]
    attribution: Option<String>,
    #[serde(default)]
    keywords: Vec<String>,
}

async fn get_metadata(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
) -> Result<Json<DatasetMetadata>, CatalogError> {
    let row = sqlx::query(
        "SELECT COALESCE(m.description, '') AS description, m.source, m.license, m.license_url,
                m.attribution, COALESCE(m.keywords, '{}') AS keywords
           FROM datasets d LEFT JOIN dataset_metadata m ON m.dataset_id = d.id
          WHERE d.id = $1",
    )
    .bind(dataset_id)
    .fetch_optional(store.read_pool())
    .await?
    .ok_or(CatalogError::NotFound)?;

    Ok(Json(DatasetMetadata {
        description: row.get("description"),
        source: row.get("source"),
        license: row.get("license"),
        license_url: row.get("license_url"),
        attribution: row.get("attribution"),
        keywords: row.get("keywords"),
    }))
}

async fn set_metadata(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Json(req): Json<DatasetMetadata>,
) -> Result<StatusCode, CatalogError> {
    if let Some(url) = &req.license_url
        && !url.starts_with("https://")
        && !url.starts_with("http://")
    {
        return Err(CatalogError::BadRequest(format!(
            "invalid license_url: {url}, expected an http or https address"
        )));
    }
    store
        .set_dataset_metadata(
            &grant,
            &DatasetMetadataInput {
                description: &req.description,
                source: req.source.as_deref(),
                license: req.license.as_deref(),
                license_url: req.license_url.as_deref(),
                attribution: req.attribution.as_deref(),
                keywords: &req.keywords,
            },
        )
        .await?;
    Ok(StatusCode::OK)
}

// ─── Error Handling ─────────────────────────────────────────────────

enum CatalogError {
    NotFound,
    BadRequest(String),
    Ogc(OgcError),
    Db(sqlx::Error),
    Store(ptolemy_storage::StoreError),
}

impl From<sqlx::Error> for CatalogError {
    fn from(e: sqlx::Error) -> Self {
        CatalogError::Db(e)
    }
}

impl From<ptolemy_storage::StoreError> for CatalogError {
    fn from(e: ptolemy_storage::StoreError) -> Self {
        CatalogError::Store(e)
    }
}

impl From<OgcError> for CatalogError {
    fn from(e: OgcError) -> Self {
        CatalogError::Ogc(e)
    }
}

impl IntoResponse for CatalogError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            CatalogError::Ogc(e) => return e.into_response(),
            CatalogError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
            CatalogError::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            CatalogError::Store(e) => crate::errors::store_error_status(&e),
            CatalogError::Db(e) => {
                crate::errors::log_db_error("catalog", &e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal error".to_string(),
                )
            }
        };
        (status, Json(serde_json::json!({"error": message}))).into_response()
    }
}
