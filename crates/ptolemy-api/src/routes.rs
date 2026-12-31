// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use ptolemy_core::branch::Branch;
use ptolemy_core::dataset::{Dataset, GeometryType, Visibility};
use ptolemy_core::diff::{DiffOp, NativeGeometry};
use ptolemy_core::external::ExternalTable;
use ptolemy_storage::{
    BranchCommit, CalculationRules, CommitOptions, DatasetContents, ExpectedHead, StoreError,
    WriteGrant,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{AppState, auth::Actor};

pub fn v1_routes() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/healthz", get(liveness))
        .route("/readyz", get(readiness))
        .route("/capabilities", get(capabilities))
        // Datasets
        .route("/datasets", get(list_datasets).post(create_dataset))
        .route(
            "/datasets/{id}",
            get(get_dataset)
                .patch(update_dataset_visibility)
                .delete(delete_dataset),
        )
        // Branches
        .route("/datasets/{id}/contents", get(get_dataset_contents))
        .route(
            "/datasets/{dataset_id}/branches",
            get(list_branches).post(create_branch),
        )
        .route("/branches/{id}", get(get_branch))
        .route("/branches/{id}/history", get(get_branch_history))
        .route("/branches/{id}/features", get(list_features))
        .route("/branches/{id}/features/{feature_id}", get(get_feature))
        .route(
            "/branches/{id}/features/{feature_id}/native",
            get(feature_native),
        )
        // Spatial queries
        .route("/branches/{id}/features/bbox", get(features_bbox))
        .route(
            "/branches/{id}/features/intersects",
            post(features_intersects),
        )
        .route("/branches/{id}/features/within", post(features_within))
        .route("/branches/{id}/features/count", get(features_count))
        // Temporal query
        .route("/branches/{id}/features/at", get(features_at_time))
        // MVT tiles
        .route("/branches/{id}/tiles/{z}/{x}/{y}", get(mvt_tile))
        // Commits
        .route("/branches/{id}/commit", post(commit))
        .route("/branches/{id}/batch", post(batch_commit))
        .route("/commits", post(commit_branches))
        .route("/checks", post(create_check))
        .route("/checks/{id}", delete(delete_check))
        .route("/checks/{id}/edits", post(add_check_edits))
        .route("/checks/{id}/run", post(run_check))
        // Merge
        .route(
            "/branches/{target_id}/merge/{source_id}",
            post(merge_branches),
        )
        // Diff
        .route("/diff/{from_id}/{to_id}", get(diff_changesets))
}

// ─── Health ─────────────────────────────────────────────────────────

async fn health() -> &'static str {
    "ok"
}

/// Liveness probe — always returns 200 if the process is running.
async fn liveness() -> &'static str {
    "ok"
}

/// Readiness probe — checks database connectivity.
async fn readiness(State(state): State<AppState>) -> (axum::http::StatusCode, &'static str) {
    match sqlx::query("SELECT 1").execute(state.read_pool()).await {
        Ok(_) => (axum::http::StatusCode::OK, "ready"),
        Err(_) => (axum::http::StatusCode::SERVICE_UNAVAILABLE, "not ready"),
    }
}

/// What this deployment can do that another cannot, so a client shows only the
/// controls that will work here.
#[derive(Serialize)]
struct Capabilities {
    email_configured: bool,
}

async fn capabilities(
    axum::Extension(email): axum::Extension<crate::email::EmailConfig>,
) -> Json<Capabilities> {
    Json(Capabilities {
        email_configured: email.is_configured(),
    })
}

// ─── Datasets ───────────────────────────────────────────────────────

async fn list_datasets(
    State(store): State<AppState>,
    actor: Actor,
) -> Result<Json<Vec<Dataset>>, AppError> {
    let datasets = store.list_datasets(&actor.reader()).await?;
    Ok(Json(datasets))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateDatasetRequest {
    name: String,
    #[serde(default = "default_srid")]
    srid: i32,
    geometry_type: String,
    created_by: String,
    /// Set all three to register a read-only view over an existing PostGIS
    /// relation instead of an empty versioned dataset.
    #[serde(default)]
    external_table: Option<String>,
    #[serde(default)]
    external_id_column: Option<String>,
    #[serde(default)]
    external_geometry_column: Option<String>,
    /// `private` (default) limits reads to callers holding a permission row on
    /// the dataset or one of its branches; `public` allows anonymous reads.
    #[serde(default)]
    visibility: Option<String>,
    #[serde(default)]
    native_srid: Option<i32>,
    #[serde(default)]
    native_crs_wkt: Option<String>,
    #[serde(default)]
    source_catalog_id: Option<Uuid>,
}

impl CreateDatasetRequest {
    /// The three external fields only mean anything together, so a partial set
    /// is a request error rather than a silently ordinary dataset.
    fn external(&self) -> Result<Option<ExternalTable>, AppError> {
        match (
            &self.external_table,
            &self.external_id_column,
            &self.external_geometry_column,
        ) {
            (None, None, None) => Ok(None),
            (Some(table), Some(id), Some(geom)) => ExternalTable::parse(table, id, geom)
                .map(Some)
                .map_err(|e| AppError::BadRequest(e.to_string())),
            _ => Err(AppError::BadRequest(
                "external_table, external_id_column and external_geometry_column must be set together".into(),
            )),
        }
    }
}

fn default_srid() -> i32 {
    4326
}

async fn create_dataset(
    State(store): State<AppState>,
    actor: Actor,
    Json(req): Json<CreateDatasetRequest>,
) -> Result<(StatusCode, Json<Dataset>), AppError> {
    let external = req.external()?;
    // the relation is read through the external pool, not this caller's grants
    if external.is_some() && actor.enforces() && !actor.is_instance_admin() {
        return Err(AppError::Store(ptolemy_storage::StoreError::Forbidden(
            "registering an external dataset needs the admin role".into(),
        )));
    }
    let geometry_type = GeometryType::parse(&req.geometry_type).map_err(AppError::BadRequest)?;
    let visibility = parse_visibility(req.visibility.as_deref())?;
    if req.native_srid.is_some() && req.native_crs_wkt.is_some() {
        return Err(AppError::BadRequest(
            "a dataset's native CRS is native_srid or native_crs_wkt, not both".into(),
        ));
    }
    let ds = Dataset {
        id: Uuid::now_v7(),
        name: req.name,
        srid: req.srid,
        geometry_type,
        created_at: OffsetDateTime::now_utc(),
        created_by: actor.or_body(&req.created_by).to_string(),
        external,
        visibility,
        // a new dataset belongs to no project. Attaching is its own endpoint
        // because it needs a role on the project, which a create cannot check
        project_id: None,
        native_srid: req.native_srid,
        native_crs_wkt: req.native_crs_wkt,
        source_catalog_id: req.source_catalog_id,
    };
    // with auth on the creator gets an admin permission row, which also flips
    // the dataset to enforced: from here on only granted users may write to it
    let creator = actor.enforced_id();
    // registering probes the relation and creates the main branch, so the
    // dataset is browsable the moment the call returns
    let ds = if ds.external.is_some() {
        // a failed probe is a bad request, not the 409 the read-only guard uses
        store
            .register_external_dataset(&ds, creator)
            .await
            .map_err(|e| match e {
                ptolemy_storage::StoreError::Conflict(msg) => AppError::BadRequest(msg),
                other => AppError::Store(other),
            })?
    } else {
        store.create_dataset(&ds, creator).await?;
        ds
    };
    Ok((StatusCode::CREATED, Json(ds)))
}

async fn get_dataset(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Dataset>, AppError> {
    let ds = store.get_dataset(id).await?;
    Ok(Json(ds))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateDatasetRequest {
    visibility: String,
}

async fn ensure_dataset_admin(
    store: &AppState,
    actor: &Actor,
    id: Uuid,
    action: &str,
) -> Result<(), AppError> {
    if !actor.enforces() || actor.is_instance_admin() {
        return Ok(());
    }
    let is_admin = match actor.id() {
        Some(user_id) => store.is_dataset_admin(id, user_id).await?,
        None => false,
    };
    if !is_admin {
        return Err(AppError::Store(StoreError::Forbidden(format!(
            "{action} dataset {id} needs an admin grant on it"
        ))));
    }
    Ok(())
}

/// Flipping a dataset between public and private is a dataset-admin operation,
/// not an ordinary write: an editor with a write grant must not be able to
/// publish data someone else marked private.
async fn update_dataset_visibility(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
    actor: Actor,
    Json(req): Json<UpdateDatasetRequest>,
) -> Result<Json<Dataset>, AppError> {
    let visibility = parse_visibility(Some(&req.visibility))?;
    ensure_dataset_admin(&store, &actor, id, "changing visibility of").await?;
    let ds = store.set_dataset_visibility(id, visibility).await?;
    Ok(Json(ds))
}

async fn get_dataset_contents(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
    actor: Actor,
) -> Result<Json<DatasetContents>, AppError> {
    ensure_dataset_admin(&store, &actor, id, "counting the contents of").await?;
    Ok(Json(store.dataset_contents(id).await?))
}

async fn delete_dataset(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    actor: Actor,
) -> Result<StatusCode, AppError> {
    ensure_dataset_admin(&store, &actor, grant.id(), "deleting").await?;
    store.delete_dataset(&grant).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── Branches ───────────────────────────────────────────────────────

async fn list_branches(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
) -> Result<Json<Vec<Branch>>, AppError> {
    let branches = store.list_branches(dataset_id).await?;
    Ok(Json(branches))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBranchRequest {
    name: String,
    created_by: String,
    #[serde(default)]
    fork_from_branch: Option<Uuid>,
}

async fn create_branch(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
    actor: Actor,
    Json(req): Json<CreateBranchRequest>,
) -> Result<(StatusCode, Json<Branch>), AppError> {
    // If forking, copy the head from the source branch
    let head = if let Some(source_id) = req.fork_from_branch {
        let source = store.get_branch(source_id).await?;
        if source.dataset_id != dataset_id {
            return Err(
                ptolemy_storage::StoreError::NotFound(format!("branch {source_id}")).into(),
            );
        }
        source.head
    } else {
        None
    };

    let branch = Branch {
        id: Uuid::now_v7(),
        dataset_id,
        name: req.name,
        head,
        created_at: OffsetDateTime::now_utc(),
        created_by: actor.or_body(&req.created_by).to_string(),
    };
    store.create_branch(&branch, &actor.writer()).await?;
    Ok((StatusCode::CREATED, Json(branch)))
}

async fn get_branch(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Branch>, AppError> {
    let branch = store.get_branch(id).await?;
    Ok(Json(branch))
}

async fn get_branch_history(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<ptolemy_core::changeset::Changeset>>, AppError> {
    let history = store.get_branch_history(id, 100).await?;
    Ok(Json(history))
}

// ─── Features ───────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeatureListParams {
    /// Cursor for pagination (feature UUID)
    #[serde(default)]
    cursor: Option<Uuid>,
    /// Page size (default 100, max 10000)
    #[serde(default = "default_limit")]
    limit: i64,
    /// RFC 3339 instant; keeps only features whose valid time covers it.
    /// A feature with no valid time recorded always matches.
    #[serde(default)]
    valid_at: Option<String>,
}

fn default_limit() -> i64 {
    100
}

pub const MAX_FEATURE_PAGE: i64 = 10_000;

async fn list_features(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
    Query(params): Query<FeatureListParams>,
) -> Result<Json<FeaturePage>, AppError> {
    let limit = params.limit.clamp(1, MAX_FEATURE_PAGE);
    let valid_at = params
        .valid_at
        .as_deref()
        .map(|s| {
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
                .map_err(|e| AppError::BadRequest(format!("invalid valid_at (use RFC 3339): {e}")))
        })
        .transpose()?;
    let features = store
        .list_features_paginated(id, params.cursor, limit, valid_at)
        .await?;
    let next_cursor = if features.len() as i64 == limit {
        features.last().map(|f| f.id)
    } else {
        None
    };
    Ok(Json(FeaturePage {
        features,
        next_cursor,
    }))
}

#[derive(Serialize)]
struct FeaturePage {
    features: Vec<ptolemy_core::Feature>,
    next_cursor: Option<Uuid>,
}

/// One live feature, geometry as hex WKB beside its properties. 404 for a
/// feature that is not live on the branch.
async fn get_feature(
    State(store): State<AppState>,
    Path((id, feature_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<FeatureResponse>, AppError> {
    let feature = store.feature_on_branch(id, feature_id).await?;
    Ok(Json(FeatureResponse {
        feature_id: feature.id,
        geometry_wkb_hex: hex::encode(&feature.geometry_wkb),
        properties: feature.properties,
    }))
}

#[derive(Serialize)]
struct FeatureResponse {
    feature_id: Uuid,
    geometry_wkb_hex: String,
    properties: serde_json::Value,
}

/// The coordinates as the source recorded them, before reprojection to 4326.
/// 404 for a feature that is not live on the branch, null fields for one whose
/// current version has no distinct original.
async fn feature_native(
    State(store): State<AppState>,
    Path((id, feature_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<NativeGeometryResponse>, AppError> {
    let native = store.native_geometry(id, feature_id).await?;
    Ok(Json(NativeGeometryResponse {
        feature_id,
        native_geometry_wkb_hex: native.as_ref().map(|n| hex::encode(n.wkb())),
        native_srid: native.as_ref().and_then(|n| n.srid()),
        native_crs_wkt: native
            .as_ref()
            .and_then(|n| n.crs_wkt().map(str::to_string)),
    }))
}

#[derive(Serialize)]
struct NativeGeometryResponse {
    feature_id: Uuid,
    native_geometry_wkb_hex: Option<String>,
    native_srid: Option<i32>,
    native_crs_wkt: Option<String>,
}

// ─── Spatial Queries ────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BboxParams {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    #[serde(default = "default_limit")]
    limit: i64,
}

async fn features_bbox(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Query(params): Query<BboxParams>,
) -> Result<Json<Vec<ptolemy_core::Feature>>, AppError> {
    let limit = params.limit.clamp(1, MAX_FEATURE_PAGE);
    let features = store
        .features_in_bbox(
            branch_id,
            params.min_x,
            params.min_y,
            params.max_x,
            params.max_y,
            limit,
        )
        .await?;
    Ok(Json(features))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpatialFilterRequest {
    /// GeoJSON geometry to test against
    geometry: serde_json::Value,
    #[serde(default = "default_limit")]
    limit: i64,
}

async fn features_intersects(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Json(req): Json<SpatialFilterRequest>,
) -> Result<Json<Vec<ptolemy_core::Feature>>, AppError> {
    let geojson_str = serde_json::to_string(&req.geometry)
        .map_err(|e| AppError::BadRequest(format!("invalid geometry: {e}")))?;
    let limit = req.limit.clamp(1, MAX_FEATURE_PAGE);
    let features = store
        .features_intersecting(branch_id, &geojson_str, limit)
        .await?;
    Ok(Json(features))
}

async fn features_within(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Json(req): Json<SpatialFilterRequest>,
) -> Result<Json<Vec<ptolemy_core::Feature>>, AppError> {
    let geojson_str = serde_json::to_string(&req.geometry)
        .map_err(|e| AppError::BadRequest(format!("invalid geometry: {e}")))?;
    let limit = req.limit.clamp(1, MAX_FEATURE_PAGE);
    let features = store
        .features_within(branch_id, &geojson_str, limit)
        .await?;
    Ok(Json(features))
}

async fn features_count(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, AppError> {
    let count = store.count_features_at_head(branch_id).await?;
    Ok(Json(serde_json::json!({"count": count})))
}

// ─── Temporal Query ─────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TemporalParams {
    /// ISO 8601 timestamp to query features "as of"
    at: String,
    #[serde(default = "default_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

async fn features_at_time(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Query(params): Query<TemporalParams>,
) -> Result<Json<serde_json::Value>, AppError> {
    let at =
        time::OffsetDateTime::parse(&params.at, &time::format_description::well_known::Rfc3339)
            .map_err(|e| AppError::BadRequest(format!("invalid timestamp (use RFC 3339): {e}")))?;

    store.ensure_branch_versioned(branch_id).await?;
    let limit = params.limit.clamp(1, MAX_FEATURE_PAGE);
    let features = store
        .features_at_time(branch_id, at, limit, params.offset)
        .await?;

    Ok(Json(serde_json::json!({
        "branch_id": branch_id,
        "at": params.at,
        "features": features,
        "count": features.len(),
    })))
}

// ─── MVT Tiles ──────────────────────────────────────────────────────

async fn mvt_tile(
    State(store): State<AppState>,
    Path((branch_id, z, x, y)): Path<(Uuid, u32, u32, u32)>,
) -> Result<Response, AppError> {
    let tile_data = store.get_mvt_tile(branch_id, z, x, y).await?;
    Ok((
        StatusCode::OK,
        [
            ("content-type", "application/vnd.mapbox-vector-tile"),
            ("cache-control", "private, max-age=300"),
            ("vary", "authorization"),
        ],
        tile_data,
    )
        .into_response())
}

// ─── Batch Operations ───────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchCommitRequest {
    message: String,
    author: String,
    operations: Vec<DiffOpRequest>,
}

async fn batch_commit(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    actor: Actor,
    Json(req): Json<BatchCommitRequest>,
) -> Result<(StatusCode, Json<BatchCommitResponse>), AppError> {
    let ops = diff_ops(req.operations)?;
    let op_count = ops.len();
    let changeset = store
        .commit(
            branch_id,
            &req.message,
            actor.or_body(&req.author),
            &ops,
            &actor.writer(),
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(BatchCommitResponse {
            changeset,
            operations_applied: op_count,
        }),
    ))
}

#[derive(Serialize)]
struct BatchCommitResponse {
    changeset: ptolemy_core::changeset::Changeset,
    operations_applied: usize,
}

// ─── Commit ─────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitRequest {
    message: String,
    author: String,
    operations: Vec<DiffOpRequest>,
    #[serde(default)]
    skip_calculation_rules: bool,
}

fn calculation_rules(actor: &Actor, skip: bool) -> Result<CalculationRules, AppError> {
    if !skip {
        return Ok(CalculationRules::Run);
    }
    if !actor.has_tool_scope(crate::auth::ARCGIS_DELTA_SCOPE) {
        return Err(AppError::Store(StoreError::Forbidden(format!(
            "skip_calculation_rules needs a tool token with the {} scope",
            crate::auth::ARCGIS_DELTA_SCOPE
        ))));
    }
    Ok(CalculationRules::Skip)
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum DiffOpRequest {
    Insert {
        feature_id: Option<Uuid>,
        geometry_wkb_hex: String,
        properties: serde_json::Value,
        /// The geometry before reprojection to 4326, with its reference as
        /// exactly one of an EPSG code or a WKT definition; see
        /// [`native_from`].
        #[serde(default)]
        native_geometry_wkb_hex: Option<String>,
        #[serde(default)]
        native_srid: Option<i32>,
        #[serde(default)]
        native_crs_wkt: Option<String>,
        #[serde(default, with = "time::serde::rfc3339::option")]
        valid_from: Option<time::OffsetDateTime>,
        #[serde(default, with = "time::serde::rfc3339::option")]
        valid_to: Option<time::OffsetDateTime>,
    },
    Update {
        feature_id: Uuid,
        #[serde(default)]
        geometry_wkb_hex: Option<String>,
        #[serde(default)]
        properties: Option<serde_json::Value>,
        /// Omitted means the new version has no original, never inherited.
        #[serde(default)]
        native_geometry_wkb_hex: Option<String>,
        #[serde(default)]
        native_srid: Option<i32>,
        #[serde(default)]
        native_crs_wkt: Option<String>,
        #[serde(default, with = "time::serde::rfc3339::option")]
        valid_from: Option<time::OffsetDateTime>,
        #[serde(default, with = "time::serde::rfc3339::option")]
        valid_to: Option<time::OffsetDateTime>,
    },
    Delete {
        feature_id: Uuid,
    },
}

/// The optional pre-reprojection original of a commit operation: the geometry
/// with its reference as exactly one of an EPSG code or a WKT definition. Any
/// other combination is a client bug and is refused rather than guessed at.
/// srid 4326 and a blank WKT come back None: neither names a distinct
/// original, and NULL is how that is said everywhere.
fn native_from(
    wkb_hex: Option<String>,
    srid: Option<i32>,
    crs_wkt: Option<String>,
) -> Result<Option<NativeGeometry>, AppError> {
    let decode = |hex_str: String| {
        hex::decode(&hex_str).map_err(|e| AppError::BadRequest(format!("invalid native hex: {e}")))
    };
    match (wkb_hex, srid, crs_wkt) {
        (None, None, None) => Ok(None),
        (Some(hex_str), Some(srid), None) => Ok(NativeGeometry::epsg(decode(hex_str)?, srid)),
        (Some(hex_str), None, Some(wkt)) => Ok(NativeGeometry::wkt(decode(hex_str)?, wkt)),
        _ => Err(AppError::BadRequest(
            "a native original is native_geometry_wkb_hex with exactly one of native_srid or native_crs_wkt".into(),
        )),
    }
}

fn diff_ops(requests: Vec<DiffOpRequest>) -> Result<Vec<DiffOp>, AppError> {
    requests
        .into_iter()
        .map(|op| match op {
            DiffOpRequest::Insert {
                feature_id,
                geometry_wkb_hex,
                properties,
                native_geometry_wkb_hex,
                native_srid,
                native_crs_wkt,
                valid_from,
                valid_to,
            } => {
                let wkb = hex::decode(&geometry_wkb_hex)
                    .map_err(|e| AppError::BadRequest(format!("invalid hex: {e}")))?;
                Ok(DiffOp::Insert {
                    feature_id: feature_id.unwrap_or_else(Uuid::now_v7),
                    geometry_wkb: wkb,
                    properties,
                    native: native_from(native_geometry_wkb_hex, native_srid, native_crs_wkt)?,
                    valid_from,
                    valid_to,
                })
            }
            DiffOpRequest::Update {
                feature_id,
                geometry_wkb_hex,
                properties,
                native_geometry_wkb_hex,
                native_srid,
                native_crs_wkt,
                valid_from,
                valid_to,
            } => {
                let wkb = geometry_wkb_hex
                    .map(|h| hex::decode(&h))
                    .transpose()
                    .map_err(|e| AppError::BadRequest(format!("invalid hex: {e}")))?;
                Ok(DiffOp::Update {
                    feature_id,
                    geometry_wkb: wkb,
                    properties,
                    native: native_from(native_geometry_wkb_hex, native_srid, native_crs_wkt)?,
                    valid_from,
                    valid_to,
                })
            }
            DiffOpRequest::Delete { feature_id } => Ok(DiffOp::Delete { feature_id }),
        })
        .collect()
}

async fn commit(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    actor: Actor,
    Json(req): Json<CommitRequest>,
) -> Result<(StatusCode, Json<ptolemy_core::changeset::Changeset>), AppError> {
    let calculation_rules = calculation_rules(&actor, req.skip_calculation_rules)?;
    let ops = diff_ops(req.operations)?;

    let changeset = store
        .commit_onto(
            branch_id,
            &req.message,
            actor.or_body(&req.author),
            &ops,
            CommitOptions {
                expected_head: ExpectedHead::Any,
                merge_parent: None,
                calculation_rules,
            },
            &actor.writer(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(changeset)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitBranchesRequest {
    message: String,
    author: String,
    branches: Vec<BranchCommitRequest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BranchCommitRequest {
    branch_id: Uuid,
    expected_head: Option<Uuid>,
    operations: Vec<DiffOpRequest>,
}

async fn commit_branches(
    State(store): State<AppState>,
    actor: Actor,
    Json(req): Json<CommitBranchesRequest>,
) -> Result<(StatusCode, Json<Vec<ptolemy_core::changeset::Changeset>>), AppError> {
    let branch_ids: Vec<Uuid> = req.branches.iter().map(|branch| branch.branch_id).collect();
    crate::visibility::ensure_readable(&store, &actor, &branch_ids).await?;
    let commits = req
        .branches
        .into_iter()
        .map(|branch| {
            Ok(BranchCommit {
                branch_id: branch.branch_id,
                expected_head: branch.expected_head,
                operations: diff_ops(branch.operations)?,
            })
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    let changesets = store
        .commit_branches(
            &req.message,
            actor.or_body(&req.author),
            &commits,
            &actor.writer(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(changesets)))
}

// ─── Check-only commits ─────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateCheckRequest {
    #[serde(default)]
    skip_calculation_rules: bool,
}

async fn create_check(
    State(store): State<AppState>,
    actor: Actor,
    Json(req): Json<CreateCheckRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    let calculation_rules = calculation_rules(&actor, req.skip_calculation_rules)?;
    let id = store
        .create_rule_check(actor.or_body("api"), calculation_rules)
        .await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({"id": id}))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckEditsRequest {
    branch_id: Uuid,
    operations: Vec<DiffOpRequest>,
}

async fn add_check_edits(
    State(store): State<AppState>,
    Path(check_id): Path<Uuid>,
    actor: Actor,
    Json(req): Json<CheckEditsRequest>,
) -> Result<StatusCode, AppError> {
    crate::visibility::ensure_writable(&store, &actor, req.branch_id).await?;
    let ops = diff_ops(req.operations)?;
    store
        .add_rule_check_operations(check_id, actor.or_body("api"), req.branch_id, &ops)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct CheckResponse {
    violations: Vec<ptolemy_storage::BranchViolation>,
}

async fn run_check(
    State(store): State<AppState>,
    Path(check_id): Path<Uuid>,
    actor: Actor,
) -> Result<Json<CheckResponse>, AppError> {
    let violations = store
        .run_rule_check(check_id, actor.or_body("api"), &actor.writer())
        .await?;
    Ok(Json(CheckResponse { violations }))
}

async fn delete_check(
    State(store): State<AppState>,
    Path(check_id): Path<Uuid>,
    actor: Actor,
) -> Result<StatusCode, AppError> {
    store
        .delete_rule_check(check_id, actor.or_body("api"))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── Merge ──────────────────────────────────────────────────────────

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum MergeResponse {
    Success {
        /// Absent when the merge was already up to date: nothing was committed.
        changeset: Option<ptolemy_core::changeset::Changeset>,
        up_to_date: bool,
    },
    Conflicts {
        conflicts: Vec<ConflictResponse>,
    },
}

#[derive(Serialize)]
struct ConflictResponse {
    feature_id: Uuid,
    ours: String,
    theirs: String,
}

async fn merge_branches(
    State(store): State<AppState>,
    Path((target_id, source_id)): Path<(Uuid, Uuid)>,
    actor: Actor,
) -> Result<Json<MergeResponse>, AppError> {
    let result = store
        .merge(source_id, target_id, actor.or_body("api"), &actor.writer())
        .await?;
    match result {
        ptolemy_storage::MergeResult::Success(changeset) => Ok(Json(MergeResponse::Success {
            changeset: Some(changeset),
            up_to_date: false,
        })),
        ptolemy_storage::MergeResult::AlreadyUpToDate => Ok(Json(MergeResponse::Success {
            changeset: None,
            up_to_date: true,
        })),
        ptolemy_storage::MergeResult::Conflicts(conflicts) => {
            let resp: Vec<ConflictResponse> = conflicts
                .into_iter()
                .map(|c| ConflictResponse {
                    feature_id: c.feature_id,
                    ours: format!("{:?}", c.ours),
                    theirs: format!("{:?}", c.theirs),
                })
                .collect();
            Ok(Json(MergeResponse::Conflicts { conflicts: resp }))
        }
    }
}

// ─── Diff ───────────────────────────────────────────────────────────

async fn diff_changesets(
    State(store): State<AppState>,
    Path((from_id, to_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ptolemy_core::diff::Diff>, AppError> {
    let diff = store.diff(Some(from_id), to_id).await?;
    Ok(Json(diff))
}

// ─── Error Handling ─────────────────────────────────────────────────

enum AppError {
    Store(ptolemy_storage::StoreError),
    BadRequest(String),
}

impl From<ptolemy_storage::StoreError> for AppError {
    fn from(e: ptolemy_storage::StoreError) -> Self {
        AppError::Store(e)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            AppError::Store(e) => crate::errors::store_error_status(&e),
            AppError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
        };
        (status, Json(serde_json::json!({"error": message}))).into_response()
    }
}

// ─── Helpers ────────────────────────────────────────────────────────

fn parse_visibility(s: Option<&str>) -> Result<Visibility, AppError> {
    match s {
        None => Ok(Visibility::default()),
        Some(v) => Visibility::parse(v).ok_or_else(|| {
            AppError::BadRequest(format!(
                "invalid visibility: '{v}'. Must be 'public' or 'private'"
            ))
        }),
    }
}
