// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::collections::BTreeSet;
use std::sync::Arc;

use ptolemy_arcade::rule_result::{self, Calculation, Constraint};
use ptolemy_arcade::value::{
    Feature, FeatureClass, FeatureSet, FeatureSetQuery, FeatureSetSource, Geometry,
    SpatialReference, field_value, keys_match,
};
use ptolemy_arcade::{FeatureSetName, Globals, Program, Value as ArcadeValue, evaluate};
use ptolemy_core::Crs;
use ptolemy_core::diff::NativeGeometry;
use ptolemy_core::schema::{
    DatasetWriteRules, FieldType, ResolvedVersion, ValidationError, VersionOperation,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::arcade_host::{ArcadeHost, datasets_titled};
use crate::crs::Projection;
use crate::grant::WriteGrant;
use crate::postgres::{PgStore, StoreError, branch_features_subquery};
use crate::relationships::relationship_classes_of;
use crate::write_rules::{
    BranchViolation, dataset_write_rules, lock_dataset_branches, stored_features_conflict,
    stored_value_error,
};

mod batch;

pub use batch::{BatchSelection, CalculationRun, RuleError, RuleErrorFilter, ValidationRun};

// ─── Definitions ────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleType {
    Calculation,
    Constraint,
    Validation,
}

impl RuleType {
    fn as_str(self) -> &'static str {
        match self {
            RuleType::Calculation => "calculation",
            RuleType::Constraint => "constraint",
            RuleType::Validation => "validation",
        }
    }
}

fn enabled_by_default() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttributeRuleDefinition {
    pub name: String,
    pub rule_type: RuleType,
    pub trigger_event: String,
    #[serde(default)]
    pub field_name: Option<String>,
    pub expression: String,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default)]
    pub execution_order: i32,
    #[serde(default)]
    pub subtype_codes: Option<Vec<i32>>,
    #[serde(default)]
    pub triggering_fields: Option<Vec<String>>,
    #[serde(default = "enabled_by_default")]
    pub is_editable: bool,
    #[serde(default)]
    pub error_number: Option<i32>,
    #[serde(default)]
    pub severity: Option<i32>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub batch: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttributeRulePatch {
    pub name: Option<String>,
    pub trigger_event: Option<String>,
    pub field_name: Option<String>,
    pub expression: Option<String>,
    pub error_message: Option<String>,
    pub enabled: Option<bool>,
    pub execution_order: Option<i32>,
    pub subtype_codes: Option<Vec<i32>>,
    pub triggering_fields: Option<Vec<String>>,
    pub is_editable: Option<bool>,
    pub error_number: Option<i32>,
    pub severity: Option<i32>,
    pub description: Option<String>,
    pub batch: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StoredAttributeRule {
    pub id: Uuid,
    pub dataset_id: Uuid,
    #[serde(flatten)]
    pub definition: AttributeRuleDefinition,
}

const ATTRIBUTE_RULE_COLUMNS: &str = "id, dataset_id, name, rule_type, trigger_event, field_name, expression, error_message, enabled, execution_order, subtype_codes, triggering_fields, is_editable, error_number, severity, description, batch";

fn stored_rule_from_row(row: &PgRow) -> Result<StoredAttributeRule, StoreError> {
    let id: Uuid = row.get("id");
    let rule_type: String = row.get("rule_type");
    Ok(StoredAttributeRule {
        id,
        dataset_id: row.get("dataset_id"),
        definition: AttributeRuleDefinition {
            name: row.get("name"),
            rule_type: serde_json::from_value(Value::String(rule_type))
                .map_err(|e| stored_value_error(format!("attribute rule {id}: {e}")))?,
            trigger_event: row.get("trigger_event"),
            field_name: row.get("field_name"),
            expression: row.get("expression"),
            error_message: row.get("error_message"),
            enabled: row.get("enabled"),
            execution_order: row.get("execution_order"),
            subtype_codes: row.get("subtype_codes"),
            triggering_fields: row.get("triggering_fields"),
            is_editable: row.get("is_editable"),
            error_number: row.get("error_number"),
            severity: row.get("severity"),
            description: row.get("description"),
            batch: row.get("batch"),
        },
    })
}

#[derive(Debug, Clone, Copy, Default)]
struct Triggers {
    insert: bool,
    update: bool,
    delete: bool,
}

fn parse_triggers(trigger_event: &str) -> Result<Triggers, String> {
    let mut triggers = Triggers::default();
    if trigger_event.is_empty() {
        return Ok(triggers);
    }
    for event in trigger_event.split(',') {
        let slot = match event {
            "insert" => &mut triggers.insert,
            "update" => &mut triggers.update,
            "delete" => &mut triggers.delete,
            other => {
                return Err(format!(
                    "trigger_event '{other}' is not insert, update or delete"
                ));
            }
        };
        if *slot {
            return Err(format!("trigger_event names '{event}' twice"));
        }
        *slot = true;
    }
    Ok(triggers)
}

fn parse_expression(expression: &str) -> Result<Program, String> {
    ptolemy_arcade::parse(expression).map_err(|e| format!("the expression does not parse: {e}"))
}

pub fn check_definition(definition: &AttributeRuleDefinition) -> Result<Program, String> {
    parse_triggers(&definition.trigger_event)?;
    // ArcGIS's Add Attribute Rule tool makes validation rules batch and constraint rules not
    match (definition.rule_type, definition.batch) {
        (RuleType::Validation, false) => return Err("a validation rule needs batch true".into()),
        (RuleType::Constraint, true) => {
            return Err("a constraint rule cannot be a batch rule".into());
        }
        _ => {}
    }
    if definition.batch != definition.trigger_event.is_empty() {
        return Err(match definition.batch {
            true => "a batch rule needs an empty trigger_event".into(),
            false => format!(
                "a {} rule needs a trigger_event unless it is a batch rule",
                definition.rule_type.as_str()
            ),
        });
    }
    if definition.rule_type != RuleType::Calculation
        && definition
            .error_message
            .as_deref()
            .is_none_or(|message| message.trim().is_empty())
    {
        return Err(format!(
            "a {} rule needs an error_message",
            definition.rule_type.as_str()
        ));
    }
    if let Some(severity) = definition.severity
        && !(1..=5).contains(&severity)
    {
        return Err(format!("severity {severity} is not between 1 and 5"));
    }
    let program = parse_expression(&definition.expression)?;
    let unsupported = program.unsupported_functions();
    if !unsupported.is_empty() {
        return Err(format!(
            "the expression uses names Ptolemy does not support: {}",
            unsupported.join(", ")
        ));
    }
    Ok(program)
}

fn patched(current: AttributeRuleDefinition, patch: AttributeRulePatch) -> AttributeRuleDefinition {
    AttributeRuleDefinition {
        name: patch.name.unwrap_or(current.name),
        rule_type: current.rule_type,
        trigger_event: patch.trigger_event.unwrap_or(current.trigger_event),
        field_name: patch.field_name.or(current.field_name),
        expression: patch.expression.unwrap_or(current.expression),
        error_message: patch.error_message.or(current.error_message),
        enabled: patch.enabled.unwrap_or(current.enabled),
        execution_order: patch.execution_order.unwrap_or(current.execution_order),
        subtype_codes: patch.subtype_codes.or(current.subtype_codes),
        triggering_fields: patch.triggering_fields.or(current.triggering_fields),
        is_editable: patch.is_editable.unwrap_or(current.is_editable),
        error_number: patch.error_number.or(current.error_number),
        severity: patch.severity.or(current.severity),
        description: patch.description.or(current.description),
        batch: patch.batch.unwrap_or(current.batch),
    }
}

// ─── Routes' storage ────────────────────────────────────────────────

impl PgStore {
    pub async fn attribute_rules(
        &self,
        dataset_id: Uuid,
    ) -> Result<Vec<StoredAttributeRule>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {ATTRIBUTE_RULE_COLUMNS} FROM attribute_rules WHERE dataset_id = $1 ORDER BY name"
        )))
        .bind(dataset_id)
        .fetch_all(self.read_pool())
        .await?
        .iter()
        .map(stored_rule_from_row)
        .collect()
    }

    pub async fn attribute_rule(&self, id: Uuid) -> Result<StoredAttributeRule, StoreError> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {ATTRIBUTE_RULE_COLUMNS} FROM attribute_rules WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(self.read_pool())
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("attribute rule {id}")))?;
        stored_rule_from_row(&row)
    }

    pub async fn datasets_expression_can_read(
        &self,
        dataset_id: Uuid,
        expression: &str,
    ) -> Result<Vec<Uuid>, StoreError> {
        let program = parse_expression(expression).map_err(StoreError::Invalid)?;
        let mut conn = self.read_pool().acquire().await?;
        let mut readable = BTreeSet::from([dataset_id]);

        let titles = program.feature_set_names();
        if !titles.is_empty() {
            let project_id: Option<Uuid> =
                sqlx::query_scalar("SELECT project_id FROM datasets WHERE id = $1")
                    .bind(dataset_id)
                    .fetch_one(&mut *conn)
                    .await?;
            for title in titles {
                readable.extend(match title {
                    FeatureSetName::Literal(title) => {
                        datasets_titled(&mut conn, &title, dataset_id, project_id).await?
                    }
                    FeatureSetName::NotLiteral => {
                        sqlx::query_scalar("SELECT id FROM datasets WHERE project_id = $1")
                            .bind(project_id)
                            .fetch_all(&mut *conn)
                            .await?
                    }
                });
            }
        }

        let relationships = program.relationship_names();
        let any_relationship = relationships.contains(&FeatureSetName::NotLiteral);
        if relationships.is_empty() {
            return Ok(readable.into_iter().collect());
        }
        let mut unvisited: Vec<Uuid> = readable.iter().copied().collect();
        while let Some(dataset_id) = unvisited.pop() {
            for class in relationship_classes_of(&mut conn, dataset_id).await? {
                let named = any_relationship
                    || relationships.contains(&FeatureSetName::Literal(class.name.clone()));
                if named {
                    unvisited.extend(
                        class
                            .dataset_ids()
                            .into_iter()
                            .filter(|id| readable.insert(*id)),
                    );
                }
            }
        }
        Ok(readable.into_iter().collect())
    }

    pub async fn create_attribute_rule(
        &self,
        grant: &WriteGrant,
        definition: &AttributeRuleDefinition,
    ) -> Result<Uuid, StoreError> {
        let program = check_definition(definition).map_err(StoreError::Invalid)?;
        let dataset_id = grant.id();
        let id = Uuid::now_v7();
        let mut tx = self.pool.begin().await?;
        lock_dataset_branches(&mut tx, dataset_id).await?;
        write_rule_row(&mut tx, id, dataset_id, definition, RowWrite::Insert).await?;
        check_constraint_if_enabled(&mut tx, self, id, dataset_id, definition, program).await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn update_attribute_rule(
        &self,
        grant: &WriteGrant,
        patch: AttributeRulePatch,
    ) -> Result<(), StoreError> {
        let id = grant.id();
        let dataset_id = self.attribute_rule(id).await?.dataset_id;
        let mut tx = self.pool.begin().await?;
        lock_dataset_branches(&mut tx, dataset_id).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {ATTRIBUTE_RULE_COLUMNS} FROM attribute_rules WHERE id = $1 FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("attribute rule {id}")))?;
        let current = stored_rule_from_row(&row)?;
        let enabling = patch.enabled == Some(true);
        let new_expression = patch.expression.is_some();
        let definition = patched(current.definition, patch);
        let program = check_definition(&definition).map_err(StoreError::Invalid)?;
        write_rule_row(
            &mut tx,
            id,
            current.dataset_id,
            &definition,
            RowWrite::Update,
        )
        .await?;
        if enabling || new_expression {
            check_constraint_if_enabled(
                &mut tx,
                self,
                id,
                current.dataset_id,
                &definition,
                program,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn delete_attribute_rule(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        let deleted = sqlx::query("DELETE FROM attribute_rules WHERE id = $1")
            .bind(grant.id())
            .execute(&self.pool)
            .await?
            .rows_affected();
        if deleted == 0 {
            return Err(StoreError::NotFound(format!(
                "attribute rule {}",
                grant.id()
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum RowWrite {
    Insert,
    Update,
}

async fn write_rule_row(
    conn: &mut PgConnection,
    id: Uuid,
    dataset_id: Uuid,
    definition: &AttributeRuleDefinition,
    write: RowWrite,
) -> Result<(), StoreError> {
    let sql = match write {
        RowWrite::Insert => {
            "INSERT INTO attribute_rules (id, dataset_id, name, rule_type, trigger_event, field_name,
                 expression, error_message, enabled, execution_order, subtype_codes,
                 triggering_fields, is_editable, error_number, severity, description, batch)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
             ON CONFLICT (dataset_id, name) DO NOTHING"
        }
        RowWrite::Update => {
            "UPDATE attribute_rules SET name = $3, rule_type = $4, trigger_event = $5,
                 field_name = $6, expression = $7, error_message = $8, enabled = $9,
                 execution_order = $10, subtype_codes = $11, triggering_fields = $12,
                 is_editable = $13, error_number = $14, severity = $15, description = $16,
                 batch = $17
             WHERE id = $1 AND dataset_id = $2
               AND NOT EXISTS (SELECT 1 FROM attribute_rules o
                               WHERE o.dataset_id = $2 AND o.name = $3 AND o.id <> $1)"
        }
    };
    let written = sqlx::query(sql)
        .bind(id)
        .bind(dataset_id)
        .bind(&definition.name)
        .bind(definition.rule_type.as_str())
        .bind(&definition.trigger_event)
        .bind(&definition.field_name)
        .bind(&definition.expression)
        .bind(&definition.error_message)
        .bind(definition.enabled)
        .bind(definition.execution_order)
        .bind(&definition.subtype_codes)
        .bind(&definition.triggering_fields)
        .bind(definition.is_editable)
        .bind(definition.error_number)
        .bind(definition.severity)
        .bind(&definition.description)
        .bind(definition.batch)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    if written == 0 {
        return Err(StoreError::AlreadyExists(format!(
            "the dataset already has an attribute rule named '{}'",
            definition.name
        )));
    }
    Ok(())
}

async fn check_constraint_if_enabled(
    conn: &mut PgConnection,
    store: &PgStore,
    rule_id: Uuid,
    dataset_id: Uuid,
    definition: &AttributeRuleDefinition,
    program: Program,
) -> Result<(), StoreError> {
    if !definition.enabled || definition.rule_type != RuleType::Constraint {
        return Ok(());
    }
    let rule = LoadedRule::new(rule_id, definition, program).map_err(StoreError::Invalid)?;
    let violations = check_stored_features(conn, store, dataset_id, rule).await?;
    if !violations.is_empty() {
        return Err(stored_features_conflict(&violations));
    }
    Ok(())
}

// ─── Running rules on a write ───────────────────────────────────────

pub(crate) struct LoadedRule {
    id: Uuid,
    name: String,
    rule_type: RuleType,
    triggers: Triggers,
    field_name: Option<String>,
    subtype_codes: Option<Vec<i32>>,
    triggering_fields: Option<Vec<String>>,
    is_editable: bool,
    error_message: Option<String>,
    program: Program,
}

impl LoadedRule {
    fn new(
        id: Uuid,
        definition: &AttributeRuleDefinition,
        program: Program,
    ) -> Result<LoadedRule, String> {
        Ok(LoadedRule {
            id,
            name: definition.name.clone(),
            rule_type: definition.rule_type,
            triggers: parse_triggers(&definition.trigger_event)?,
            field_name: definition.field_name.clone(),
            subtype_codes: definition.subtype_codes.clone(),
            triggering_fields: definition.triggering_fields.clone(),
            is_editable: definition.is_editable,
            error_message: definition.error_message.clone(),
            program,
        })
    }

    fn triggered_by(&self, operation: VersionOperation) -> bool {
        match operation {
            VersionOperation::Insert => self.triggers.insert,
            VersionOperation::Update => self.triggers.update,
            VersionOperation::Delete => self.triggers.delete,
        }
    }

    fn violation(&self, feature_id: Uuid, message: String) -> ValidationError {
        ValidationError {
            feature_id,
            field: self.field_name.clone(),
            rule: self.name.clone(),
            message,
        }
    }
}

pub(crate) struct RuleRun<'a> {
    pub store: &'a PgStore,
    pub branch_id: Uuid,
    pub now: OffsetDateTime,
    pub hidden_feature: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CalculationRules {
    Run,
    Skip,
}

pub(crate) struct ParentVersion {
    pub geometry_wkb: Option<Vec<u8>>,
    pub properties: Value,
    pub valid_from: Option<OffsetDateTime>,
    pub valid_to: Option<OffsetDateTime>,
    pub native: Option<NativeGeometry>,
    pub deleted: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct SentProperties<'a> {
    pub values: &'a Value,
    pub merge_source: Option<&'a ParentVersion>,
}

pub(crate) fn native_from_columns(
    wkb: Option<Vec<u8>>,
    srid: Option<i32>,
    crs_wkt: Option<String>,
) -> Option<NativeGeometry> {
    let wkb = wkb?;
    match crs_wkt {
        Some(wkt) => NativeGeometry::wkt(wkb, wkt),
        None => NativeGeometry::epsg(wkb, srid?),
    }
}

pub(crate) struct DatasetAttributeRules {
    rules: Vec<LoadedRule>,
    subtype_field: Option<String>,
    pub class: Arc<FeatureClass>,
    crs: Crs,
    // None for EPSG:4326, which needs no transform
    pub projection: Option<Projection>,
    pub project_id: Option<Uuid>,
}

pub(crate) async fn dataset_crs(
    conn: &mut PgConnection,
    dataset_id: Uuid,
) -> Result<Crs, StoreError> {
    let row = sqlx::query("SELECT native_srid, native_crs_wkt FROM datasets WHERE id = $1")
        .bind(dataset_id)
        .fetch_one(&mut *conn)
        .await?;
    Ok(
        match (
            row.get::<Option<i32>, _>("native_srid"),
            row.get::<Option<String>, _>("native_crs_wkt"),
        ) {
            (_, Some(wkt)) => Crs::Wkt(wkt),
            (Some(srid), None) => Crs::Epsg(srid),
            (None, None) => Crs::Epsg(4326),
        },
    )
}

fn spatial_reference(crs: &Crs) -> SpatialReference {
    match crs {
        Crs::Epsg(srid) => SpatialReference::Wkid(*srid),
        Crs::Wkt(wkt) => SpatialReference::Wkt(wkt.clone()),
    }
}

pub(crate) async fn load_attribute_rules(
    conn: &mut PgConnection,
    dataset_id: Uuid,
    write_rules: &DatasetWriteRules,
) -> Result<DatasetAttributeRules, StoreError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {ATTRIBUTE_RULE_COLUMNS} FROM attribute_rules
         WHERE dataset_id = $1 AND enabled AND NOT batch
         ORDER BY execution_order, id"
    )))
    .bind(dataset_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut rules = Vec::with_capacity(rows.len());
    for row in &rows {
        let stored = stored_rule_from_row(row)?;
        let unreadable =
            |e: String| stored_value_error(format!("attribute rule {}: {e}", stored.id));
        let program = check_definition(&stored.definition).map_err(unreadable)?;
        rules.push(LoadedRule::new(stored.id, &stored.definition, program).map_err(unreadable)?);
    }
    rule_context(conn, dataset_id, write_rules, rules).await
}

async fn rule_context(
    conn: &mut PgConnection,
    dataset_id: Uuid,
    write_rules: &DatasetWriteRules,
    rules: Vec<LoadedRule>,
) -> Result<DatasetAttributeRules, StoreError> {
    let crs = dataset_crs(conn, dataset_id).await?;
    let projection = match (&crs, rules.is_empty()) {
        (_, true) | (Crs::Epsg(4326), _) => None,
        (crs, false) => Some(Projection::of(crs)?),
    };
    let project_id: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM datasets WHERE id = $1")
            .bind(dataset_id)
            .fetch_one(&mut *conn)
            .await?;
    Ok(DatasetAttributeRules {
        rules,
        subtype_field: write_rules.subtypes.as_ref().map(|s| s.field.clone()),
        class: Arc::new(feature_class(dataset_id, write_rules, &crs)),
        crs,
        projection,
        project_id,
    })
}

pub(crate) fn feature_class(
    dataset_id: Uuid,
    write_rules: &DatasetWriteRules,
    crs: &Crs,
) -> FeatureClass {
    FeatureClass {
        dataset_id,
        fields: write_rules
            .schema
            .as_ref()
            .map(|schema| schema.fields.clone())
            .unwrap_or_default(),
        domains: write_rules.domains.clone(),
        subtypes: write_rules.subtypes.clone(),
        geometry_type: write_rules.geometry_type,
        spatial_reference: spatial_reference(crs),
    }
}

fn edit_type(operation: VersionOperation) -> &'static str {
    match operation {
        VersionOperation::Insert => "INSERT",
        VersionOperation::Update => "UPDATE",
        VersionOperation::Delete => "DELETE",
    }
}

fn property<'a>(properties: &'a Value, name: &str) -> Option<&'a Value> {
    properties
        .as_object()?
        .iter()
        .find(|(key, _)| keys_match(key, name))
        .map(|(_, value)| value)
}

fn same_value(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a.unwrap_or(&Value::Null), b.unwrap_or(&Value::Null)) {
        // serde_json compares 12 and 12.0 as different
        (Value::Number(a), Value::Number(b)) if a.is_f64() || b.is_f64() => {
            a.as_f64() == b.as_f64()
        }
        (a, b) => a == b,
    }
}

pub(crate) struct FeatureState<'a> {
    pub feature_id: Uuid,
    pub properties: &'a Value,
    pub geometry_wkb: Option<&'a [u8]>,
    pub native: Option<&'a NativeGeometry>,
}

fn edited_calculated_field(
    rule: &LoadedRule,
    parent: Option<&ParentVersion>,
    sent: Option<SentProperties<'_>>,
) -> Option<String> {
    if rule.is_editable {
        return None;
    }
    let field = rule.field_name.as_deref()?;
    let sent = sent?;
    let value = property(sent.values, field)?;
    let is_held = [parent, sent.merge_source]
        .into_iter()
        .flatten()
        .any(|held| same_value(Some(value), property(&held.properties, field)));
    (!is_held).then(|| {
        format!(
            "'{field}' is calculated by rule '{}' and cannot be edited",
            rule.name
        )
    })
}

impl DatasetAttributeRules {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn geometry(&self, state: &FeatureState<'_>) -> Result<Option<Geometry>, String> {
        let wkb = match (state.native, state.geometry_wkb) {
            (Some(native), _) if self.crs.names_native(native.srid(), native.crs_wkt()) => {
                native.wkb().to_vec()
            }
            (_, Some(wkb)) => match &self.projection {
                Some(projection) => projection.wkb_in_crs(wkb)?,
                None => wkb.to_vec(),
            },
            (_, None) => return Ok(None),
        };
        Ok(Some(Geometry {
            wkb,
            spatial_reference: Some(self.class.spatial_reference.clone()),
            is_extent: false,
        }))
    }

    fn feature(&self, state: &FeatureState<'_>) -> Result<ArcadeValue, String> {
        let attributes = state
            .properties
            .as_object()
            .map(|map| {
                map.iter()
                    .map(|(key, json)| {
                        let field = self.class.fields.iter().find(|f| keys_match(&f.name, key));
                        (key.clone(), field_value(field, json))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(ArcadeValue::Feature(Arc::new(Feature {
            id: Some(state.feature_id),
            attributes,
            geometry: self.geometry(state)?,
            class: Some(self.class.clone()),
        })))
    }

    fn subtype_code(&self, properties: &Value) -> Option<i64> {
        let field = self.subtype_field.as_deref()?;
        property(properties, field)?.as_i64()
    }

    fn in_subtypes(&self, rule: &LoadedRule, properties: &Value) -> bool {
        let Some(codes) = &rule.subtype_codes else {
            return true;
        };
        self.subtype_code(properties)
            .is_some_and(|code| codes.iter().any(|c| i64::from(*c) == code))
    }

    fn applies(
        &self,
        rule: &LoadedRule,
        operation: VersionOperation,
        properties: &Value,
        parent: Option<&ParentVersion>,
    ) -> bool {
        if !rule.triggered_by(operation) || !self.in_subtypes(rule, properties) {
            return false;
        }
        match (&rule.triggering_fields, operation, parent) {
            (Some(fields), VersionOperation::Update, Some(parent)) => fields.iter().any(|field| {
                !same_value(
                    property(properties, field),
                    property(&parent.properties, field),
                )
            }),
            _ => true,
        }
    }

    async fn evaluate_rule(
        &self,
        conn: &mut PgConnection,
        rule: &LoadedRule,
        run: &RuleRun<'_>,
        globals: &Globals,
    ) -> Result<ArcadeValue, String> {
        let mut host = ArcadeHost {
            conn,
            rules: self,
            run,
        };
        evaluate(&rule.program, globals, &mut host)
            .await
            .map_err(|e| format!("the expression failed: {e}"))
    }

    fn globals(
        &self,
        run: &RuleRun<'_>,
        edit_type: &str,
        feature: ArcadeValue,
        original: ArcadeValue,
    ) -> Globals {
        let own_features = FeatureSetQuery::every_feature(Arc::new(FeatureSetSource {
            class: self.class.clone(),
            branch_id: run.branch_id,
            hidden_feature: run.hidden_feature,
            related_keys: None,
        }));
        Globals::new(run.now)
            .with("$feature", feature)
            .with("$originalfeature", original)
            .with(
                "$editcontext",
                ArcadeValue::dictionary(vec![
                    ("editType".into(), ArcadeValue::text(edit_type)),
                    ("editTag".into(), ArcadeValue::text("")),
                ]),
            )
            .with(
                "$featureset",
                ArcadeValue::FeatureSet(Arc::new(FeatureSet::Query(own_features))),
            )
            .with("$datastore", ArcadeValue::Datastore)
    }

    fn parent_feature(
        &self,
        feature_id: Uuid,
        parent: Option<&ParentVersion>,
    ) -> Result<ArcadeValue, String> {
        match parent {
            Some(parent) => self.feature(&FeatureState {
                feature_id,
                properties: &parent.properties,
                geometry_wkb: parent.geometry_wkb.as_deref(),
                native: parent.native.as_ref(),
            }),
            None => Ok(ArcadeValue::Null),
        }
    }

    fn current_feature(
        &self,
        version: &ResolvedVersion,
        parent: Option<&ParentVersion>,
    ) -> Result<ArcadeValue, String> {
        match version.operation {
            VersionOperation::Delete => self.parent_feature(version.feature_id, parent),
            _ => self.feature(&FeatureState {
                feature_id: version.feature_id,
                properties: &version.properties,
                geometry_wkb: version.geometry_wkb.as_deref(),
                native: version.native.as_ref(),
            }),
        }
    }

    fn scope_properties<'a>(
        version: &'a ResolvedVersion,
        parent: Option<&'a ParentVersion>,
    ) -> &'a Value {
        match (version.operation, parent) {
            (VersionOperation::Delete, Some(parent)) => &parent.properties,
            _ => &version.properties,
        }
    }

    pub async fn calculate(
        &self,
        conn: &mut PgConnection,
        run: &RuleRun<'_>,
        version: &mut ResolvedVersion,
        parent: Option<&ParentVersion>,
        sent: Option<SentProperties<'_>>,
    ) -> Result<Vec<ValidationError>, StoreError> {
        let mut violations = Vec::new();
        for rule in self
            .rules
            .iter()
            .filter(|rule| rule.rule_type == RuleType::Calculation)
        {
            let properties = Self::scope_properties(version, parent);
            if self.in_subtypes(rule, properties)
                && let Some(message) = edited_calculated_field(rule, parent, sent)
            {
                violations.push(rule.violation(version.feature_id, message));
                continue;
            }
            if !self.applies(rule, version.operation, properties, parent) {
                continue;
            }
            let outcome = match self.evaluate_on(conn, rule, run, version, parent).await {
                Ok(value) => rule_result::calculation(value).map_err(|e| e.to_string()),
                Err(message) => Err(message),
            };
            let applied = match outcome {
                Ok(Calculation::Refused(message)) => Err(message),
                Ok(_) if version.operation == VersionOperation::Delete => Ok(()),
                Ok(calculation) => self.apply_calculation(rule, version, calculation),
                Err(message) => Err(message),
            };
            if let Err(message) = applied {
                violations.push(rule.violation(version.feature_id, message));
            }
        }
        Ok(violations)
    }

    async fn evaluate_on(
        &self,
        conn: &mut PgConnection,
        rule: &LoadedRule,
        run: &RuleRun<'_>,
        version: &ResolvedVersion,
        parent: Option<&ParentVersion>,
    ) -> Result<ArcadeValue, String> {
        let feature = self.current_feature(version, parent)?;
        let original = self.parent_feature(version.feature_id, parent)?;
        let globals = self.globals(run, edit_type(version.operation), feature, original);
        self.evaluate_rule(conn, rule, run, &globals).await
    }

    fn apply_calculation(
        &self,
        rule: &LoadedRule,
        version: &mut ResolvedVersion,
        calculation: Calculation,
    ) -> Result<(), String> {
        match calculation {
            Calculation::Field(value) => {
                let field = rule.field_name.as_deref().ok_or_else(|| {
                    "the rule returns a value and has no field_name to write it to".to_string()
                })?;
                self.set_property(&mut version.properties, field, &value)
            }
            Calculation::Attributes {
                attributes,
                geometry,
            } => {
                for (name, value) in &attributes {
                    self.set_property(&mut version.properties, name, value)?;
                }
                match geometry {
                    Some(geometry) => self.set_geometry(version, &geometry),
                    None => Ok(()),
                }
            }
            Calculation::Refused(message) => Err(message),
        }
    }

    fn set_property(
        &self,
        properties: &mut Value,
        name: &str,
        value: &ArcadeValue,
    ) -> Result<(), String> {
        let field = self.class.fields.iter().find(|f| keys_match(&f.name, name));
        let json = match (field.map(|f| &f.field_type), value) {
            (Some(FieldType::Integer), ArcadeValue::Number(n))
                if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 =>
            {
                Value::from(*n as i64)
            }
            _ => value.to_json().map_err(|e| e.to_string())?,
        };
        let Some(map) = properties.as_object_mut() else {
            return Err("the feature's properties are not an object".into());
        };
        let key = match field {
            Some(field) => field.name.clone(),
            None => map
                .keys()
                .find(|key| keys_match(key, name))
                .cloned()
                .unwrap_or_else(|| name.to_string()),
        };
        map.insert(key, json);
        Ok(())
    }

    fn set_geometry(
        &self,
        version: &mut ResolvedVersion,
        geometry: &Geometry,
    ) -> Result<(), String> {
        let wkb = geometry.wkb.clone();
        let (storage, native) = match (&self.crs, &self.projection) {
            (Crs::Epsg(srid), Some(projection)) => (
                projection.wkb_in_storage(&wkb)?,
                NativeGeometry::epsg(wkb, *srid),
            ),
            (Crs::Wkt(definition), Some(projection)) => (
                projection.wkb_in_storage(&wkb)?,
                NativeGeometry::wkt(wkb, definition.clone()),
            ),
            (_, None) => (wkb, None),
        };
        version.geometry_wkb = Some(storage);
        version.native = native;
        Ok(())
    }

    pub async fn constrain(
        &self,
        conn: &mut PgConnection,
        run: &RuleRun<'_>,
        version: &ResolvedVersion,
        parent: Option<&ParentVersion>,
    ) -> Result<Vec<ValidationError>, StoreError> {
        let mut violations = Vec::new();
        for rule in self
            .rules
            .iter()
            .filter(|rule| rule.rule_type == RuleType::Constraint)
        {
            let properties = Self::scope_properties(version, parent);
            if !self.applies(rule, version.operation, properties, parent) {
                continue;
            }
            let outcome = match self.evaluate_on(conn, rule, run, version, parent).await {
                Ok(value) => rule_result::constraint(value).map_err(|e| e.to_string()),
                Err(message) => Err(message),
            };
            let refusal = match outcome {
                Ok(Constraint::Passed) => continue,
                Ok(Constraint::Refused(Some(message))) | Err(message) => message,
                Ok(Constraint::Refused(None)) => rule
                    .error_message
                    .clone()
                    .unwrap_or_else(|| format!("breaks rule '{}'", rule.name)),
            };
            violations.push(rule.violation(version.feature_id, refusal));
        }
        Ok(violations)
    }
}

// ─── Checking stored features ───────────────────────────────────────

async fn check_stored_features(
    conn: &mut PgConnection,
    store: &PgStore,
    dataset_id: Uuid,
    rule: LoadedRule,
) -> Result<Vec<BranchViolation>, StoreError> {
    let operation = match (rule.triggers.update, rule.triggers.insert) {
        (true, _) => VersionOperation::Update,
        (false, true) => VersionOperation::Insert,
        (false, false) => return Ok(Vec::new()),
    };
    let branch_ids = lock_dataset_branches(conn, dataset_id).await?;
    let write_rules = dataset_write_rules(conn, dataset_id).await?;
    let context = rule_context(conn, dataset_id, &write_rules, vec![rule]).await?;
    let Some(rule) = context.rules.first() else {
        return Ok(Vec::new());
    };
    let now = sqlx::query_scalar::<_, OffsetDateTime>("SELECT clock_timestamp()")
        .fetch_one(&mut *conn)
        .await?;
    let mut violations = Vec::new();
    for branch_id in branch_ids {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT f.id, f.properties, ST_AsBinary(f.geometry) AS geometry,
                    ST_AsBinary(f.native_geometry) AS native_geometry,
                    ST_SRID(f.native_geometry) AS native_srid, f.native_crs_wkt
             FROM {} f ORDER BY f.id",
            branch_features_subquery("$1")
        )))
        .bind(branch_id)
        .fetch_all(&mut *conn)
        .await?;
        for row in &rows {
            let feature_id: Uuid = row.get("id");
            let properties: Value = row.get("properties");
            let geometry: Option<Vec<u8>> = row.get("geometry");
            let native = native_from_columns(
                row.get("native_geometry"),
                row.get("native_srid"),
                row.get("native_crs_wkt"),
            );
            let state = FeatureState {
                feature_id,
                properties: &properties,
                geometry_wkb: geometry.as_deref(),
                native: native.as_ref(),
            };
            if !context.in_subtypes(rule, &properties) {
                continue;
            }
            // an insert's rules run before its version is stored, so they never read it
            let hidden_feature = match operation {
                VersionOperation::Insert => Some(feature_id),
                _ => None,
            };
            let run = RuleRun {
                store,
                branch_id,
                now,
                hidden_feature,
            };
            let outcome = match context.feature(&state) {
                Ok(feature) => {
                    let original = match operation {
                        VersionOperation::Update => feature.clone(),
                        _ => ArcadeValue::Null,
                    };
                    let globals = context.globals(&run, edit_type(operation), feature, original);
                    context
                        .evaluate_rule(conn, rule, &run, &globals)
                        .await
                        .and_then(|value| rule_result::constraint(value).map_err(|e| e.to_string()))
                }
                Err(message) => Err(message),
            };
            let refusal = match outcome {
                Ok(Constraint::Passed) => continue,
                Ok(Constraint::Refused(Some(message))) | Err(message) => message,
                Ok(Constraint::Refused(None)) => rule
                    .error_message
                    .clone()
                    .unwrap_or_else(|| format!("breaks rule '{}'", rule.name)),
            };
            violations.push(BranchViolation {
                branch_id,
                violation: rule.violation(feature_id, refusal),
            });
        }
    }
    Ok(violations)
}
