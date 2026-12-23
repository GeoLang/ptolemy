// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

//! Domains, subtypes, and attribute rules.

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, patch, post},
};
use ptolemy_core::schema::{
    CodedValue, Domain as DomainRule, DomainConstraint, DomainFieldType, Subtype as SubtypeRule,
};
use ptolemy_storage::{
    AttributeRuleDefinition, AttributeRulePatch, BatchSelection, CalculationRun, RuleError,
    RuleErrorFilter, StoreError, StoredAttributeRule, ValidationRun, WriteGrant,
    write_rules::DOMAIN_COLUMNS, writes::SubtypeInput,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::collections::HashMap;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Actor, AppState, visibility};

pub fn domain_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/datasets/{id}/domains",
            get(list_domains).post(create_domain),
        )
        .route("/domains/{id}", get(get_domain).delete(delete_domain))
        .route(
            "/datasets/{id}/subtypes",
            get(list_subtypes).post(create_subtype),
        )
        .route("/subtypes/{id}", get(get_subtype).delete(delete_subtype))
        .route(
            "/datasets/{id}/attribute-rules",
            get(list_rules).post(create_rule),
        )
        .route(
            "/attribute-rules/{id}",
            get(get_rule).put(update_rule).delete(delete_rule),
        )
        .route("/branches/{id}/validate", post(validate_branch))
        .route("/branches/{id}/calculate", post(calculate_branch))
        .route(
            "/branches/{id}/rule-errors",
            get(list_rule_errors).delete(delete_branch_rule_errors),
        )
        .route(
            "/rule-errors/{id}",
            patch(set_rule_error_exception).delete(delete_rule_error),
        )
}

// ─── Domains ────────────────────────────────────────────────────────

#[derive(Serialize)]
struct Domain {
    id: Uuid,
    name: String,
    domain_type: String,
    field_type: String,
    coded_values: Option<serde_json::Value>,
    range_min: Option<f64>,
    range_max: Option<f64>,
    #[serde(with = "time::serde::rfc3339::option")]
    range_min_date: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    range_max_date: Option<OffsetDateTime>,
}

fn domain_of(r: sqlx::postgres::PgRow) -> Domain {
    Domain {
        id: r.get("id"),
        name: r.get("name"),
        domain_type: r.get("domain_type"),
        field_type: r.get("field_type"),
        coded_values: r.get("coded_values"),
        range_min: r.get("range_min"),
        range_max: r.get("range_max"),
        range_min_date: r.get("range_min_date"),
        range_max_date: r.get("range_max_date"),
    }
}

async fn list_domains(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
) -> Result<Json<Vec<Domain>>, DomainError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {DOMAIN_COLUMNS} FROM domains WHERE dataset_id = $1 ORDER BY name"
    )))
    .bind(dataset_id)
    .fetch_all(store.read_pool())
    .await?;
    Ok(Json(rows.into_iter().map(domain_of).collect()))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DomainType {
    CodedValue,
    Range,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateDomainRequest {
    name: String,
    domain_type: DomainType,
    field_type: DomainFieldType,
    coded_values: Option<Vec<CodedValue>>,
    range_min: Option<f64>,
    range_max: Option<f64>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    range_min_date: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    range_max_date: Option<OffsetDateTime>,
}

async fn create_domain(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Json(req): Json<CreateDomainRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), DomainError> {
    let missing = |what: &str| DomainError::BadRequest(format!("this domain needs {what}"));
    let constraint = match (req.domain_type, req.field_type) {
        (DomainType::CodedValue, _) => DomainConstraint::Coded(
            req.coded_values
                .ok_or_else(|| missing("coded_values as [{\"code\": .., \"name\": ..}]"))?,
        ),
        (DomainType::Range, DomainFieldType::Date) => DomainConstraint::DateRange {
            min: req
                .range_min_date
                .ok_or_else(|| missing("range_min_date"))?,
            max: req
                .range_max_date
                .ok_or_else(|| missing("range_max_date"))?,
        },
        (DomainType::Range, _) => DomainConstraint::Range {
            min: req.range_min.ok_or_else(|| missing("range_min"))?,
            max: req.range_max.ok_or_else(|| missing("range_max"))?,
        },
    };
    let domain = DomainRule::new(Uuid::now_v7(), req.name, req.field_type, constraint)
        .map_err(DomainError::BadRequest)?;
    store.create_domain(&grant, &domain).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({"id": domain.id})),
    ))
}

async fn get_domain(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Domain>, DomainError> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {DOMAIN_COLUMNS} FROM domains WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(store.read_pool())
    .await?
    .ok_or(DomainError::NotFound)?;
    Ok(Json(domain_of(r)))
}

async fn delete_domain(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
) -> Result<StatusCode, DomainError> {
    store.delete_domain(&grant).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── Subtypes ───────────────────────────────────────────────────────

#[derive(Serialize)]
struct Subtype {
    id: Uuid,
    subtype_field: String,
    name: String,
    code: i32,
    default_values: serde_json::Value,
    domain_assignments: serde_json::Value,
}

async fn list_subtypes(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
) -> Result<Json<Vec<Subtype>>, DomainError> {
    let rows = sqlx::query(
        "SELECT id, subtype_field, name, code, default_values, domain_assignments
         FROM subtypes WHERE dataset_id = $1 ORDER BY code",
    )
    .bind(dataset_id)
    .fetch_all(store.read_pool())
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| Subtype {
                id: r.get("id"),
                subtype_field: r.get("subtype_field"),
                name: r.get("name"),
                code: r.get("code"),
                default_values: r.get("default_values"),
                domain_assignments: r.get("domain_assignments"),
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSubtypeRequest {
    subtype_field: String,
    name: String,
    code: i32,
    #[serde(default)]
    default_values: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    domain_assignments: HashMap<String, Uuid>,
    #[serde(default)]
    is_default: bool,
}

async fn create_subtype(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Json(req): Json<CreateSubtypeRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), DomainError> {
    let id = store
        .create_subtype(
            &grant,
            &SubtypeInput {
                subtype_field: &req.subtype_field,
                subtype: &SubtypeRule {
                    code: req.code,
                    name: req.name,
                    default_values: req.default_values,
                    domain_assignments: req.domain_assignments,
                },
                is_default: req.is_default,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({"id": id}))))
}

async fn get_subtype(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Subtype>, DomainError> {
    let r = sqlx::query(
        "SELECT id, subtype_field, name, code, default_values, domain_assignments FROM subtypes WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(store.read_pool())
    .await?
    .ok_or(DomainError::NotFound)?;
    Ok(Json(Subtype {
        id: r.get("id"),
        subtype_field: r.get("subtype_field"),
        name: r.get("name"),
        code: r.get("code"),
        default_values: r.get("default_values"),
        domain_assignments: r.get("domain_assignments"),
    }))
}

async fn delete_subtype(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
) -> Result<StatusCode, DomainError> {
    store.delete_subtype(&grant).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── Attribute Rules ────────────────────────────────────────────────

async fn list_rules(
    State(store): State<AppState>,
    Path(dataset_id): Path<Uuid>,
) -> Result<Json<Vec<StoredAttributeRule>>, DomainError> {
    Ok(Json(store.attribute_rules(dataset_id).await?))
}

async fn ensure_expression_readable(
    store: &AppState,
    actor: &Actor,
    dataset_id: Uuid,
    expression: &str,
) -> Result<(), StoreError> {
    let datasets = store
        .datasets_expression_can_read(dataset_id, expression)
        .await?;
    match visibility::is_readable(store, actor, &datasets).await? {
        true => Ok(()),
        false => Err(StoreError::Forbidden(
            "the expression can read a dataset you have no read access to".into(),
        )),
    }
}

async fn create_rule(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    actor: Actor,
    Json(definition): Json<AttributeRuleDefinition>,
) -> Result<(StatusCode, Json<serde_json::Value>), DomainError> {
    ensure_expression_readable(&store, &actor, grant.id(), &definition.expression).await?;
    let id = store.create_attribute_rule(&grant, &definition).await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({"id": id}))))
}

async fn get_rule(
    State(store): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<StoredAttributeRule>, DomainError> {
    Ok(Json(store.attribute_rule(id).await?))
}

async fn update_rule(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    actor: Actor,
    Json(patch): Json<AttributeRulePatch>,
) -> Result<StatusCode, DomainError> {
    let rule = store.attribute_rule(grant.id()).await?;
    let expression = patch
        .expression
        .as_ref()
        .unwrap_or(&rule.definition.expression);
    ensure_expression_readable(&store, &actor, rule.dataset_id, expression).await?;
    store.update_attribute_rule(&grant, patch).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_rule(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
) -> Result<StatusCode, DomainError> {
    store.delete_attribute_rule(&grant).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── Batch rules and their errors ───────────────────────────────────

async fn validate_branch(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Json(selection): Json<BatchSelection>,
) -> Result<Json<ValidationRun>, DomainError> {
    Ok(Json(store.validate_branch(&grant, &selection).await?))
}

async fn calculate_branch(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    actor: Actor,
    Json(selection): Json<BatchSelection>,
) -> Result<Json<CalculationRun>, DomainError> {
    let run = store
        .calculate_branch(&grant, &selection, actor.or_body("api"), &actor.writer())
        .await?;
    Ok(Json(run))
}

async fn list_rule_errors(
    State(store): State<AppState>,
    Path(branch_id): Path<Uuid>,
    Query(filter): Query<RuleErrorFilter>,
) -> Result<Json<Vec<RuleError>>, DomainError> {
    Ok(Json(store.rule_errors(branch_id, &filter).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BranchRuleErrorsQuery {
    rule_id: Option<Uuid>,
}

async fn delete_branch_rule_errors(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Query(query): Query<BranchRuleErrorsQuery>,
) -> Result<StatusCode, DomainError> {
    store
        .delete_branch_rule_errors(&grant, query.rule_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleErrorPatch {
    is_exception: bool,
}

async fn set_rule_error_exception(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
    Json(patch): Json<RuleErrorPatch>,
) -> Result<StatusCode, DomainError> {
    store
        .set_rule_error_exception(&grant, patch.is_exception)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_rule_error(
    State(store): State<AppState>,
    Extension(grant): Extension<WriteGrant>,
) -> Result<StatusCode, DomainError> {
    store.delete_rule_error(&grant).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── Error ──────────────────────────────────────────────────────────

enum DomainError {
    Db(sqlx::Error),
    Store(ptolemy_storage::StoreError),
    NotFound,
    BadRequest(String),
}
impl From<sqlx::Error> for DomainError {
    fn from(e: sqlx::Error) -> Self {
        DomainError::Db(e)
    }
}
impl From<ptolemy_storage::StoreError> for DomainError {
    fn from(e: ptolemy_storage::StoreError) -> Self {
        DomainError::Store(e)
    }
}
impl IntoResponse for DomainError {
    fn into_response(self) -> axum::response::Response {
        let (s, m) = match self {
            DomainError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
            DomainError::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            DomainError::Store(e) => crate::errors::store_error_status(&e),
            DomainError::Db(e) => {
                crate::errors::log_db_error("domains", &e);
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
            }
        };
        (s, Json(serde_json::json!({"error": m}))).into_response()
    }
}
