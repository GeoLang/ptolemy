// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{delete, get},
};
use ptolemy_core::topology::{TopologyRule, TopologyRuleBody};
use ptolemy_storage::{StoreError, WriteGrant};
use serde::Serialize;
use uuid::Uuid;

use crate::{Actor, AppState};

pub fn topology_rule_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/datasets/{id}/topology-rules",
            get(list_topology_rules).post(create_topology_rule),
        )
        .route("/topology-rules/{id}", delete(delete_topology_rule))
        .route(
            "/checks/{id}/topology-rules",
            axum::routing::post(add_check_topology_rules),
        )
}

#[derive(Serialize)]
struct TopologyRuleResponse {
    id: Uuid,
    dataset_id: Uuid,
    #[serde(flatten)]
    body: TopologyRuleBody,
}

async fn list_topology_rules(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
) -> Result<Json<Vec<TopologyRuleResponse>>, TopologyRuleError> {
    let rules = store.topology_rules(dataset_id).await?;
    Ok(Json(
        rules
            .iter()
            .map(|stored| TopologyRuleResponse {
                id: stored.id,
                dataset_id: stored.rule.dataset_id,
                body: TopologyRuleBody::from(&stored.rule),
            })
            .collect(),
    ))
}

async fn ensure_covering_readable(
    store: &AppState,
    actor: &Actor,
    rule: &TopologyRule,
) -> Result<(), StoreError> {
    match rule.covering {
        Some(covering) => {
            crate::visibility::ensure_readable(store, actor, &[covering.dataset_id]).await
        }
        None => Ok(()),
    }
}

async fn create_topology_rule(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    actor: Actor,
    Json(body): Json<TopologyRuleBody>,
) -> Result<(StatusCode, Json<TopologyRuleResponse>), TopologyRuleError> {
    let rule = body
        .into_rule(grant.id())
        .map_err(TopologyRuleError::BadRequest)?;
    ensure_covering_readable(&store, &actor, &rule).await?;
    let id = store.create_topology_rule(&grant, &rule).await?;
    Ok((
        StatusCode::CREATED,
        Json(TopologyRuleResponse {
            id,
            dataset_id: rule.dataset_id,
            body: TopologyRuleBody::from(&rule),
        }),
    ))
}

async fn delete_topology_rule(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
) -> Result<StatusCode, TopologyRuleError> {
    store.delete_topology_rule(&grant).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn staged_rule(mut value: serde_json::Value) -> Result<TopologyRule, String> {
    let fields = value
        .as_object_mut()
        .ok_or("a topology rule is a JSON object")?;
    let dataset_id = fields
        .remove("dataset_id")
        .ok_or("a topology rule sent with a check needs dataset_id")?;
    let dataset_id: Uuid =
        serde_json::from_value(dataset_id).map_err(|e| format!("dataset_id: {e}"))?;
    serde_json::from_value::<TopologyRuleBody>(value)
        .map_err(|e| e.to_string())?
        .into_rule(dataset_id)
}

async fn add_check_topology_rules(
    State(store): State<AppState>,
    Path(check_id): Path<Uuid>,
    actor: Actor,
    Json(bodies): Json<Vec<serde_json::Value>>,
) -> Result<StatusCode, TopologyRuleError> {
    let rules = bodies
        .into_iter()
        .map(staged_rule)
        .collect::<Result<Vec<_>, _>>()
        .map_err(TopologyRuleError::BadRequest)?;
    for rule in &rules {
        crate::visibility::ensure_writable(&store, &actor, rule.dataset_id).await?;
        ensure_covering_readable(&store, &actor, rule).await?;
    }
    store
        .add_rule_check_topology_rules(check_id, &rules)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

enum TopologyRuleError {
    Store(StoreError),
    BadRequest(String),
}

impl From<StoreError> for TopologyRuleError {
    fn from(e: StoreError) -> Self {
        TopologyRuleError::Store(e)
    }
}

impl IntoResponse for TopologyRuleError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            TopologyRuleError::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            TopologyRuleError::Store(e) => crate::errors::store_error_status(&e),
        };
        (status, Json(serde_json::json!({"error": message}))).into_response()
    }
}
