// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use ptolemy_storage::relationships::{RelationshipClassInput, RelationshipMappingInput};
use ptolemy_storage::{
    RelatedDirection, RelationshipClass, RelationshipMapping, StoreError, WriteGrant,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{AppState, auth::Actor, visibility};

pub fn relationship_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/datasets/{id}/relationships",
            get(list_classes).post(create_class),
        )
        .route(
            "/relationship-classes/{id}",
            get(get_class).delete(delete_class),
        )
        .route("/features/{id}/related", get(get_related_features))
}

async fn readable_classes(
    store: &AppState,
    actor: &Actor,
    dataset_id: Uuid,
) -> Result<Vec<RelationshipClass>, StoreError> {
    let mut readable = Vec::new();
    for class in store.relationship_classes(dataset_id).await? {
        if visibility::is_readable(store, actor, &class.dataset_ids()).await? {
            readable.push(class);
        }
    }
    Ok(readable)
}

async fn list_classes(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
    actor: Actor,
) -> Result<Json<Vec<RelationshipClass>>, RelError> {
    Ok(Json(readable_classes(&store, &actor, dataset_id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateClassRequest {
    name: String,
    origin_dataset_id: Uuid,
    destination_dataset_id: Uuid,
    #[serde(default)]
    origin_primary_key: Option<String>,
    origin_foreign_key: String,
    #[serde(default)]
    mapping: Option<RelationshipMapping>,
    #[serde(default = "default_cardinality")]
    cardinality: String,
    #[serde(default)]
    forward_label: String,
    #[serde(default)]
    backward_label: String,
    #[serde(default)]
    is_composite: bool,
}
fn default_cardinality() -> String {
    "one_to_many".into()
}

async fn create_class(
    State(store): State<AppState>,
    Path(_dataset_id): Path<Uuid>,
    actor: Actor,
    Json(req): Json<CreateClassRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), RelError> {
    // the class names its own datasets and ignores the path, so the write
    // layer checked the wrong one: all of them have to be writable
    let origin = visibility::ensure_writable(&store, &actor, req.origin_dataset_id).await?;
    let destination =
        visibility::ensure_writable(&store, &actor, req.destination_dataset_id).await?;
    let mapping_grant = match &req.mapping {
        Some(mapping) => {
            Some(visibility::ensure_writable(&store, &actor, mapping.dataset_id).await?)
        }
        None => None,
    };
    let mapping = req
        .mapping
        .as_ref()
        .zip(mapping_grant.as_ref())
        .map(|(mapping, grant)| RelationshipMappingInput {
            grant,
            destination_primary_key: mapping.destination_primary_key.as_deref(),
            destination_foreign_key: &mapping.destination_foreign_key,
        });
    let id = store
        .create_relationship_class(
            &origin,
            &destination,
            &RelationshipClassInput {
                name: &req.name,
                origin_primary_key: req.origin_primary_key.as_deref(),
                origin_foreign_key: &req.origin_foreign_key,
                mapping,
                cardinality: &req.cardinality,
                forward_label: &req.forward_label,
                backward_label: &req.backward_label,
                is_composite: req.is_composite,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({"id": id}))))
}

async fn get_class(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<RelationshipClass>, RelError> {
    Ok(Json(store.relationship_class(id).await?))
}

async fn delete_class(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
) -> Result<StatusCode, RelError> {
    store.delete_relationship_class(&grant).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Default, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AskedDirection {
    Forward,
    Backward,
    #[default]
    Both,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RelatedQuery {
    branch_id: Uuid,
    #[serde(default)]
    direction: AskedDirection,
}

#[derive(Serialize)]
struct RelatedFeature {
    feature_id: Uuid,
    dataset_id: Uuid,
    class: String,
    label: String,
}

#[derive(Default, Serialize)]
struct RelatedFeatures {
    forward: Vec<RelatedFeature>,
    backward: Vec<RelatedFeature>,
}

async fn get_related_features(
    State(store): State<AppState>,
    Path(feature_id): Path<Uuid>,
    Query(query): Query<RelatedQuery>,
    actor: Actor,
) -> Result<Json<RelatedFeatures>, RelError> {
    let feature = store.feature_on_branch(query.branch_id, feature_id).await?;
    let mut related = RelatedFeatures::default();
    for class in readable_classes(&store, &actor, feature.dataset_id).await? {
        if class.origin_dataset_id == feature.dataset_id
            && query.direction != AskedDirection::Backward
        {
            let ids = store
                .related_feature_ids(&class, RelatedDirection::Forward, &feature, query.branch_id)
                .await?;
            related
                .forward
                .extend(ids.into_iter().map(|feature_id| RelatedFeature {
                    feature_id,
                    dataset_id: class.destination_dataset_id,
                    class: class.name.clone(),
                    label: class.forward_label.clone(),
                }));
        }
        if class.destination_dataset_id == feature.dataset_id
            && query.direction != AskedDirection::Forward
        {
            let ids = store
                .related_feature_ids(
                    &class,
                    RelatedDirection::Backward,
                    &feature,
                    query.branch_id,
                )
                .await?;
            related
                .backward
                .extend(ids.into_iter().map(|feature_id| RelatedFeature {
                    feature_id,
                    dataset_id: class.origin_dataset_id,
                    class: class.name.clone(),
                    label: class.backward_label.clone(),
                }));
        }
    }
    Ok(Json(related))
}

struct RelError(StoreError);

impl From<StoreError> for RelError {
    fn from(e: StoreError) -> Self {
        RelError(e)
    }
}
impl IntoResponse for RelError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = crate::errors::store_error_status(&self.0);
        (status, Json(serde_json::json!({"error": message}))).into_response()
    }
}
