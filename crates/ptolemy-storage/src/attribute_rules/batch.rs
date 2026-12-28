// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_arcade::Value as ArcadeValue;
use ptolemy_arcade::rule_result::{self, Calculation, Constraint};
use ptolemy_core::diff::{DiffOp, NativeGeometry};
use ptolemy_core::schema::{ResolvedVersion, VersionOperation};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{
    ATTRIBUTE_RULE_COLUMNS, CalculationRules, DatasetAttributeRules, FeatureState, LoadedRule,
    RuleRun, RuleType, check_definition, native_from_columns, rule_context, stored_rule_from_row,
};
use crate::grant::WriteGrant;
use crate::permission::Writer;
use crate::postgres::{CommitOptions, ExpectedHead, PgStore, StoreError, branch_features_subquery};
use crate::write_rules::{dataset_write_rules, stored_value_error};

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchSelection {
    #[serde(default)]
    pub rule_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub feature_ids: Option<Vec<Uuid>>,
}

#[derive(Debug, Serialize)]
pub struct ValidationRun {
    pub rules: usize,
    pub features: usize,
    pub errors: usize,
}

#[derive(Debug, Serialize)]
pub struct CalculationRun {
    pub changeset_id: Option<Uuid>,
    pub rules: usize,
    pub features: usize,
    pub updated: usize,
    pub errors: usize,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleErrorFilter {
    pub rule_id: Option<Uuid>,
    pub feature_id: Option<Uuid>,
    pub exceptions: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct RuleError {
    pub id: Uuid,
    pub rule_id: Uuid,
    pub branch_id: Uuid,
    pub feature_id: Uuid,
    pub feature_version_id: i64,
    pub message: String,
    pub error_number: Option<i32>,
    pub severity: Option<i32>,
    pub geometry: Option<Value>,
    pub is_exception: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub current: bool,
}

struct LiveFeature {
    id: Uuid,
    version_id: i64,
    properties: Value,
    geometry: Option<Vec<u8>>,
    native: Option<NativeGeometry>,
}

impl LiveFeature {
    fn state(&self) -> FeatureState<'_> {
        FeatureState {
            feature_id: self.id,
            properties: &self.properties,
            geometry_wkb: self.geometry.as_deref(),
            native: self.native.as_ref(),
        }
    }
}

struct BatchContext {
    head: Option<Uuid>,
    rules: DatasetAttributeRules,
    features: Vec<LiveFeature>,
    now: OffsetDateTime,
}

async fn load_batch_rules(
    conn: &mut PgConnection,
    dataset_id: Uuid,
    rule_type: RuleType,
    rule_ids: Option<&[Uuid]>,
) -> Result<Vec<LoadedRule>, StoreError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {ATTRIBUTE_RULE_COLUMNS} FROM attribute_rules
         WHERE dataset_id = $1 AND enabled AND batch AND rule_type = $2
           AND ($3::uuid[] IS NULL OR id = ANY($3))
         ORDER BY execution_order, id"
    )))
    .bind(dataset_id)
    .bind(rule_type.as_str())
    .bind(rule_ids)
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
    if let Some(missing) =
        rule_ids.and_then(|ids| ids.iter().find(|id| !rules.iter().any(|r| r.id == **id)))
    {
        return Err(StoreError::Invalid(format!(
            "attribute rule {missing} is not an enabled batch {} rule of this dataset",
            rule_type.as_str()
        )));
    }
    Ok(rules)
}

async fn live_features(
    conn: &mut PgConnection,
    branch_id: Uuid,
    feature_ids: Option<&[Uuid]>,
) -> Result<Vec<LiveFeature>, StoreError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT f.id, f.version_id, f.properties, ST_AsBinary(f.geometry) AS geometry,
                ST_AsBinary(f.native_geometry) AS native_geometry,
                ST_SRID(f.native_geometry) AS native_srid, f.native_crs_wkt
         FROM {} f WHERE $2::uuid[] IS NULL OR f.id = ANY($2) ORDER BY f.id",
        branch_features_subquery("$1")
    )))
    .bind(branch_id)
    .bind(feature_ids)
    .fetch_all(&mut *conn)
    .await?;
    let features: Vec<LiveFeature> = rows
        .iter()
        .map(|row| LiveFeature {
            id: row.get("id"),
            version_id: row.get("version_id"),
            properties: row.get("properties"),
            geometry: row.get("geometry"),
            native: native_from_columns(
                row.get("native_geometry"),
                row.get("native_srid"),
                row.get("native_crs_wkt"),
            ),
        })
        .collect();
    if let Some(missing) =
        feature_ids.and_then(|ids| ids.iter().find(|id| !features.iter().any(|f| f.id == **id)))
    {
        return Err(StoreError::Invalid(format!(
            "feature {missing} is not live on branch {branch_id}"
        )));
    }
    Ok(features)
}

async fn batch_context(
    conn: &mut PgConnection,
    branch_id: Uuid,
    rule_type: RuleType,
    selection: &BatchSelection,
) -> Result<BatchContext, StoreError> {
    let branch = sqlx::query("SELECT dataset_id, head FROM branches WHERE id = $1")
        .bind(branch_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| StoreError::NotFound(format!("branch {branch_id}")))?;
    let dataset_id: Uuid = branch.get("dataset_id");
    let rules =
        load_batch_rules(conn, dataset_id, rule_type, selection.rule_ids.as_deref()).await?;
    let write_rules = dataset_write_rules(conn, dataset_id).await?;
    let rules = rule_context(conn, dataset_id, &write_rules, rules).await?;
    let features = live_features(conn, branch_id, selection.feature_ids.as_deref()).await?;
    let now = sqlx::query_scalar::<_, OffsetDateTime>("SELECT clock_timestamp()")
        .fetch_one(&mut *conn)
        .await?;
    Ok(BatchContext {
        head: branch.get("head"),
        rules,
        features,
        now,
    })
}

struct Finding<'a> {
    rule: &'a LoadedRule,
    feature: &'a LiveFeature,
    message: Option<String>,
}

async fn record_findings(
    conn: &mut PgConnection,
    branch_id: Uuid,
    rules: &[LoadedRule],
    findings: &[Finding<'_>],
) -> Result<(), StoreError> {
    // each error row locks its rule and then its branch, and update_attribute_rule locks the branches first
    sqlx::query("SELECT id FROM branches WHERE id = $1 FOR KEY SHARE")
        .bind(branch_id)
        .fetch_one(&mut *conn)
        .await?;
    let (failed, passed): (Vec<&Finding>, Vec<&Finding>) = findings
        .iter()
        .partition(|finding| finding.message.is_some());
    let rules_of = |findings: &[&Finding]| -> Vec<Uuid> {
        findings.iter().map(|finding| finding.rule.id).collect()
    };
    let features_of = |findings: &[&Finding]| -> Vec<Uuid> {
        findings.iter().map(|finding| finding.feature.id).collect()
    };
    sqlx::query(
        "DELETE FROM attribute_rule_errors e
         USING unnest($2::uuid[], $3::uuid[]) AS passed(rule_id, feature_id)
         WHERE e.branch_id = $1 AND e.rule_id = passed.rule_id
           AND e.feature_id = passed.feature_id",
    )
    .bind(branch_id)
    .bind(rules_of(&passed))
    .bind(features_of(&passed))
    .execute(&mut *conn)
    .await?;
    let ids: Vec<Uuid> = failed.iter().map(|_| Uuid::now_v7()).collect();
    let versions: Vec<i64> = failed.iter().map(|f| f.feature.version_id).collect();
    let messages: Vec<Option<&String>> = failed.iter().map(|f| f.message.as_ref()).collect();
    sqlx::query(
        "INSERT INTO attribute_rule_errors
             (id, rule_id, branch_id, feature_id, feature_version_id, message,
              error_number, severity, geometry)
         SELECT failed.id, r.id, $1, failed.feature_id, fv.id, failed.message,
                r.error_number, r.severity, fv.geometry
           FROM unnest($2::uuid[], $3::uuid[], $4::uuid[], $5::bigint[], $6::text[])
                    AS failed(id, rule_id, feature_id, version_id, message)
           JOIN attribute_rules r ON r.id = failed.rule_id
           JOIN feature_versions fv ON fv.id = failed.version_id
         ON CONFLICT (rule_id, branch_id, feature_id) DO UPDATE
            SET feature_version_id = EXCLUDED.feature_version_id,
                message = EXCLUDED.message,
                error_number = EXCLUDED.error_number,
                severity = EXCLUDED.severity,
                geometry = EXCLUDED.geometry",
    )
    .bind(branch_id)
    .bind(&ids)
    .bind(rules_of(&failed))
    .bind(features_of(&failed))
    .bind(&versions)
    .bind(&messages)
    .execute(&mut *conn)
    .await?;
    let rule_ids: Vec<Uuid> = rules.iter().map(|rule| rule.id).collect();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM attribute_rule_errors e
         WHERE e.branch_id = $1 AND e.rule_id = ANY($2)
           AND NOT EXISTS (SELECT 1 FROM {} f WHERE f.id = e.feature_id)",
        branch_features_subquery("$1")
    )))
    .bind(branch_id)
    .bind(rule_ids)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

impl DatasetAttributeRules {
    async fn evaluate_batch(
        &self,
        conn: &mut PgConnection,
        rule: &LoadedRule,
        run: &RuleRun<'_>,
        current: &FeatureState<'_>,
        stored: &FeatureState<'_>,
    ) -> Result<ArcadeValue, String> {
        let feature = self.feature(current)?;
        let original = self.feature(stored)?;
        // ArcGIS sets editType to NA when rules run outside an edit
        let globals = self.globals(run, "NA", feature, original);
        self.evaluate_rule(conn, rule, run, &globals).await
    }

    async fn validation_message(
        &self,
        conn: &mut PgConnection,
        rule: &LoadedRule,
        run: &RuleRun<'_>,
        feature: &LiveFeature,
    ) -> Option<String> {
        if !self.in_subtypes(rule, &feature.properties) {
            return None;
        }
        let state = feature.state();
        let outcome = self
            .evaluate_batch(conn, rule, run, &state, &state)
            .await
            .and_then(|value| rule_result::constraint(value).map_err(|e| e.to_string()));
        match outcome {
            Ok(Constraint::Passed) => None,
            Ok(Constraint::Refused(Some(message))) | Err(message) => Some(message),
            Ok(Constraint::Refused(None)) => Some(
                rule.error_message
                    .clone()
                    .unwrap_or_else(|| format!("breaks rule '{}'", rule.name)),
            ),
        }
    }

    async fn calculate_batch(
        &self,
        conn: &mut PgConnection,
        rule: &LoadedRule,
        run: &RuleRun<'_>,
        version: &mut ResolvedVersion,
        stored: &LiveFeature,
    ) -> Option<String> {
        if !self.in_subtypes(rule, &version.properties) {
            return None;
        }
        let current = FeatureState {
            feature_id: version.feature_id,
            properties: &version.properties,
            geometry_wkb: version.geometry_wkb.as_deref(),
            native: version.native.as_ref(),
        };
        let outcome = self
            .evaluate_batch(conn, rule, run, &current, &stored.state())
            .await
            .and_then(|value| rule_result::calculation(value).map_err(|e| e.to_string()));
        match outcome {
            Ok(Calculation::Refused(message)) | Err(message) => Some(message),
            Ok(calculation) => self.apply_calculation(rule, version, calculation).err(),
        }
    }
}

impl PgStore {
    pub async fn validate_branch(
        &self,
        grant: &WriteGrant,
        selection: &BatchSelection,
    ) -> Result<ValidationRun, StoreError> {
        let branch_id = grant.id();
        let mut tx = self.pool.begin().await?;
        let context = batch_context(&mut tx, branch_id, RuleType::Validation, selection).await?;
        let run = RuleRun {
            store: self,
            branch_id,
            now: context.now,
            hidden_feature: None,
        };
        let mut findings = Vec::new();
        for feature in &context.features {
            for rule in &context.rules.rules {
                let message = context
                    .rules
                    .validation_message(&mut tx, rule, &run, feature)
                    .await;
                findings.push(Finding {
                    rule,
                    feature,
                    message,
                });
            }
        }
        record_findings(&mut tx, branch_id, &context.rules.rules, &findings).await?;
        tx.commit().await?;
        Ok(ValidationRun {
            rules: context.rules.rules.len(),
            features: context.features.len(),
            errors: findings.iter().filter(|f| f.message.is_some()).count(),
        })
    }

    pub async fn calculate_branch(
        &self,
        grant: &WriteGrant,
        selection: &BatchSelection,
        author: &str,
        writer: &Writer,
    ) -> Result<CalculationRun, StoreError> {
        let branch_id = grant.id();
        let mut tx = self.pool.begin().await?;
        let context = batch_context(&mut tx, branch_id, RuleType::Calculation, selection).await?;
        let run = RuleRun {
            store: self,
            branch_id,
            now: context.now,
            hidden_feature: None,
        };
        let mut operations = Vec::new();
        let mut findings = Vec::new();
        for feature in &context.features {
            let mut version = ResolvedVersion {
                feature_id: feature.id,
                operation: VersionOperation::Update,
                geometry_wkb: feature.geometry.clone(),
                properties: feature.properties.clone(),
                native: feature.native.clone(),
                valid_from: None,
                valid_to: None,
            };
            let mut refused = false;
            for rule in &context.rules.rules {
                let message = context
                    .rules
                    .calculate_batch(&mut tx, rule, &run, &mut version, feature)
                    .await;
                refused |= message.is_some();
                findings.push(Finding {
                    rule,
                    feature,
                    message,
                });
            }
            let changed = version.properties != feature.properties
                || version.geometry_wkb != feature.geometry;
            if changed && !refused {
                operations.push(DiffOp::Update {
                    feature_id: feature.id,
                    geometry_wkb: version.geometry_wkb,
                    properties: Some(version.properties),
                    native: version.native,
                    valid_from: None,
                    valid_to: None,
                });
            }
        }
        tx.rollback().await?;

        let changeset_id = match operations.is_empty() {
            true => None,
            false => Some(
                self.commit_onto(
                    branch_id,
                    "batch calculation rules",
                    author,
                    &operations,
                    CommitOptions {
                        expected_head: ExpectedHead::At(context.head),
                        merge_parent: None,
                        calculation_rules: CalculationRules::Run,
                    },
                    writer,
                )
                .await?
                .id,
            ),
        };
        let mut tx = self.pool.begin().await?;
        record_findings(&mut tx, branch_id, &context.rules.rules, &findings).await?;
        tx.commit().await?;
        Ok(CalculationRun {
            changeset_id,
            rules: context.rules.rules.len(),
            features: context.features.len(),
            updated: operations.len(),
            errors: findings.iter().filter(|f| f.message.is_some()).count(),
        })
    }

    pub async fn rule_errors(
        &self,
        branch_id: Uuid,
        filter: &RuleErrorFilter,
    ) -> Result<Vec<RuleError>, StoreError> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT e.id, e.rule_id, e.branch_id, e.feature_id, e.feature_version_id, e.message,
                    e.error_number, e.severity, ST_AsGeoJSON(e.geometry)::jsonb AS geometry,
                    e.is_exception, e.created_at,
                    f.version_id IS NOT DISTINCT FROM e.feature_version_id AS current
             FROM attribute_rule_errors e
             LEFT JOIN {} f ON f.id = e.feature_id
             WHERE e.branch_id = $1
               AND ($2::uuid IS NULL OR e.rule_id = $2)
               AND ($3::uuid IS NULL OR e.feature_id = $3)
               AND ($4::boolean IS NULL OR e.is_exception = $4)
             ORDER BY e.rule_id, e.feature_id",
            branch_features_subquery("$1")
        )))
        .bind(branch_id)
        .bind(filter.rule_id)
        .bind(filter.feature_id)
        .bind(filter.exceptions)
        .fetch_all(self.read_pool())
        .await?;
        Ok(rows
            .iter()
            .map(|row| RuleError {
                id: row.get("id"),
                rule_id: row.get("rule_id"),
                branch_id: row.get("branch_id"),
                feature_id: row.get("feature_id"),
                feature_version_id: row.get("feature_version_id"),
                message: row.get("message"),
                error_number: row.get("error_number"),
                severity: row.get("severity"),
                geometry: row.get("geometry"),
                is_exception: row.get("is_exception"),
                created_at: row.get("created_at"),
                current: row.get("current"),
            })
            .collect())
    }

    pub async fn set_rule_error_exception(
        &self,
        grant: &WriteGrant,
        is_exception: bool,
    ) -> Result<(), StoreError> {
        let updated =
            sqlx::query("UPDATE attribute_rule_errors SET is_exception = $2 WHERE id = $1")
                .bind(grant.id())
                .bind(is_exception)
                .execute(&self.pool)
                .await?
                .rows_affected();
        if updated == 0 {
            return Err(StoreError::NotFound(format!("rule error {}", grant.id())));
        }
        Ok(())
    }

    pub async fn delete_rule_error(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        let deleted = sqlx::query("DELETE FROM attribute_rule_errors WHERE id = $1")
            .bind(grant.id())
            .execute(&self.pool)
            .await?
            .rows_affected();
        if deleted == 0 {
            return Err(StoreError::NotFound(format!("rule error {}", grant.id())));
        }
        Ok(())
    }

    pub async fn delete_branch_rule_errors(
        &self,
        grant: &WriteGrant,
        rule_id: Option<Uuid>,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "DELETE FROM attribute_rule_errors
             WHERE branch_id = $1 AND ($2::uuid IS NULL OR rule_id = $2)",
        )
        .bind(grant.id())
        .bind(rule_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
