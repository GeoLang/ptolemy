// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::collections::HashMap;
use std::fmt;

use ptolemy_core::diff::DiffOp;
use ptolemy_core::schema::{
    CodedValue, DatasetSchema, DatasetWriteRules, Domain, DomainConstraint, DomainFieldType,
    ResolvedVersion, Subtype, Subtypes, ValidationError, VersionOperation, unreadable_geometry,
    violation_lines,
};
use serde::Serialize;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Postgres, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::attribute_rules::{
    CalculationRules, ParentVersion, RuleRun, SentProperties, load_attribute_rules,
    native_from_columns,
};
use crate::permission::Writer;
use crate::postgres::{
    PgStore, StoreError, branch_features_subquery, op_feature_id, parse_geometry_type,
};
use crate::topology::{
    CommittedBranch, Scope, StagedTopologyRule, Touched, check_commit, check_rule,
    validate_topology_rule,
};
use ptolemy_core::topology::TopologyRuleBody;

pub(crate) struct LockedBranch {
    pub branch_id: Uuid,
    pub dataset_id: Uuid,
    pub head: Option<Uuid>,
}

pub(crate) struct OpenChangeset {
    pub branch_id: Uuid,
    pub dataset_id: Uuid,
    pub changeset_id: Uuid,
    pub created_at: OffsetDateTime,
}

pub(crate) async fn open_changeset(
    conn: &mut PgConnection,
    branch: LockedBranch,
    merge_parent: Option<Uuid>,
    message: &str,
    author: &str,
    operations: &[DiffOp],
) -> Result<OpenChangeset, StoreError> {
    // content_named_by looks a feature id up across every dataset
    let claimed_ids: Vec<Uuid> = operations
        .iter()
        .filter(|op| !matches!(op, DiffOp::Update { .. }))
        .map(op_feature_id)
        .collect();
    let taken_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT feature_id FROM feature_versions
         WHERE feature_id = ANY($1) AND dataset_id <> $2
         LIMIT 1",
    )
    .bind(&claimed_ids)
    .bind(branch.dataset_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(taken_id) = taken_id {
        return Err(StoreError::Conflict(format!(
            "feature id {taken_id} is already used in another dataset"
        )));
    }

    // The time comes from the database rather than from this process, and is
    // read back so the answer says what was stored. An attachment's time comes
    // from there too, and the ArcGIS facade's change tracking compares the two.
    //
    // postgres now() is the time of BEGIN, which can be before the parent was committed
    let changeset_id = Uuid::now_v7();
    let created_at: OffsetDateTime = sqlx::query(
        "INSERT INTO changesets (id, branch_id, parent_id, merge_parent_id, message, author, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp())
         RETURNING created_at",
    )
    .bind(changeset_id)
    .bind(branch.branch_id)
    .bind(branch.head)
    .bind(merge_parent)
    .bind(message)
    .bind(author)
    .fetch_one(&mut *conn)
    .await?
    .get("created_at");

    sqlx::query("UPDATE branches SET head = $1 WHERE id = $2")
        .bind(changeset_id)
        .bind(branch.branch_id)
        .execute(&mut *conn)
        .await?;

    Ok(OpenChangeset {
        branch_id: branch.branch_id,
        dataset_id: branch.dataset_id,
        changeset_id,
        created_at,
    })
}

#[derive(Clone, Copy)]
pub(crate) struct WriteContext<'a> {
    pub writer: &'a Writer,
    pub merge_parent: Option<Uuid>,
    pub calculation_rules: CalculationRules,
}

pub(crate) async fn apply_operations(
    conn: &mut PgConnection,
    store: &PgStore,
    changeset: &OpenChangeset,
    operations: &[DiffOp],
    context: WriteContext<'_>,
) -> Result<Vec<ValidationError>, StoreError> {
    let rules = dataset_write_rules(conn, changeset.dataset_id).await?;
    let attribute_rules = load_attribute_rules(conn, changeset.dataset_id, &rules).await?;
    let run = RuleRun {
        store,
        branch_id: changeset.branch_id,
        now: changeset.created_at,
        hidden_feature: None,
    };
    let mut violations = Vec::new();
    let mut touched = Touched {
        ids: Vec::new(),
        new_geometries: Vec::new(),
        parent_geometries: Vec::new(),
    };
    for op in operations {
        let feature_id = op_feature_id(op);
        let is_insert = matches!(op, DiffOp::Insert { .. });
        let stored = if is_insert && context.merge_parent.is_none() {
            None
        } else {
            stored_version(conn, changeset.changeset_id, feature_id).await?
        };
        let mut version = resolve(changeset, op, stored.as_ref())?;
        if let Some(violation) = unreadable_geometry(&version) {
            violations.push(violation);
            continue;
        }
        // PgStore::diff takes the newest version of a feature, so a merge writes the target's unchanged ones again
        let rewritten_by_merge =
            context.merge_parent.is_some() && is_stored_content(&version, stored.as_ref());
        let parent = stored.filter(|_| !is_insert);
        if version.operation == VersionOperation::Insert && !rewritten_by_merge {
            rules.apply_insert_defaults(&mut version.properties);
        }
        let runs_attribute_rules = !attribute_rules.is_empty() && !rewritten_by_merge;
        if context.calculation_rules == CalculationRules::Run && runs_attribute_rules {
            let merge_source = match context.merge_parent {
                Some(source_head) => stored_version(conn, source_head, feature_id).await?,
                None => None,
            };
            let sent = match op {
                DiffOp::Update {
                    properties: Some(values),
                    ..
                } => Some(SentProperties {
                    values,
                    merge_source: merge_source.as_ref(),
                }),
                _ => None,
            };
            violations.extend(
                attribute_rules
                    .calculate(conn, &run, &mut version, parent.as_ref(), sent)
                    .await?,
            );
        }
        violations.extend(rules.check(&version));
        if runs_attribute_rules {
            violations.extend(
                attribute_rules
                    .constrain(conn, &run, &version, parent.as_ref())
                    .await?,
            );
        }
        if let Some(geometry) = parent.as_ref().and_then(|p| p.geometry_wkb.clone()) {
            touched.parent_geometries.push((feature_id, geometry));
        }
        if version.operation != VersionOperation::Delete {
            touched.ids.push(feature_id);
            if let Some(geometry) = &version.geometry_wkb {
                touched.new_geometries.push((feature_id, geometry.clone()));
            }
        }
        insert_version(conn, changeset, &version).await?;
    }
    let committed = CommittedBranch {
        branch_id: changeset.branch_id,
        dataset_id: changeset.dataset_id,
    };
    violations.extend(check_commit(conn, committed, &touched, context.writer).await?);
    Ok(violations)
}

fn is_stored_content(version: &ResolvedVersion, stored: Option<&ParentVersion>) -> bool {
    let live = stored.filter(|stored| !stored.deleted);
    match (version.operation, live) {
        (VersionOperation::Delete, live) => live.is_none(),
        (_, None) => false,
        (_, Some(live)) => {
            version.geometry_wkb == live.geometry_wkb
                && version.properties == live.properties
                && version.native == live.native
                && version.valid_from == live.valid_from
                && version.valid_to == live.valid_to
        }
    }
}

async fn stored_version(
    conn: &mut PgConnection,
    changeset_id: Uuid,
    feature_id: Uuid,
) -> Result<Option<ParentVersion>, StoreError> {
    // fill omitted fields from this branch's own chain, never other branches
    let row = sqlx::query(
        "WITH RECURSIVE chain AS (
            SELECT id, parent_id FROM changesets WHERE id = $2
          UNION ALL
            SELECT c.id, c.parent_id FROM changesets c JOIN chain ch ON ch.parent_id = c.id
        )
        SELECT ST_AsBinary(fv.geometry) AS geometry, fv.properties,
               fv.valid_from, fv.valid_to, ST_AsBinary(fv.native_geometry) AS native_geometry,
               ST_SRID(fv.native_geometry) AS native_srid, fv.native_crs_wkt,
               EXISTS (SELECT 1 FROM feature_versions d JOIN chain dc ON d.changeset_id = dc.id
                       WHERE d.feature_id = $1 AND d.operation = 'delete' AND d.id > fv.id) AS deleted
        FROM feature_versions fv
        JOIN chain ch ON fv.changeset_id = ch.id
        WHERE fv.feature_id = $1 AND fv.operation != 'delete'
        ORDER BY fv.id DESC LIMIT 1",
    )
    .bind(feature_id)
    .bind(changeset_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|row| ParentVersion {
        geometry_wkb: row.get("geometry"),
        properties: row.get("properties"),
        valid_from: row.get("valid_from"),
        valid_to: row.get("valid_to"),
        deleted: row.get("deleted"),
        native: native_from_columns(
            row.get("native_geometry"),
            row.get("native_srid"),
            row.get("native_crs_wkt"),
        ),
    }))
}

fn resolve(
    changeset: &OpenChangeset,
    op: &DiffOp,
    previous: Option<&ParentVersion>,
) -> Result<ResolvedVersion, StoreError> {
    match op {
        DiffOp::Insert {
            feature_id,
            geometry_wkb,
            properties,
            native,
            valid_from,
            valid_to,
        } => Ok(ResolvedVersion {
            feature_id: *feature_id,
            operation: VersionOperation::Insert,
            geometry_wkb: Some(geometry_wkb.clone()),
            properties: properties.clone(),
            native: native.clone(),
            valid_from: *valid_from,
            valid_to: *valid_to,
        }),
        DiffOp::Update {
            feature_id,
            geometry_wkb,
            properties,
            native,
            valid_from,
            valid_to,
        } => {
            let previous = previous.ok_or_else(|| {
                StoreError::NotFound(format!(
                    "feature {feature_id} on branch {}",
                    changeset.branch_id
                ))
            })?;
            let (valid_from, valid_to) = if valid_from.is_none() && valid_to.is_none() {
                (previous.valid_from, previous.valid_to)
            } else {
                (*valid_from, *valid_to)
            };
            Ok(ResolvedVersion {
                feature_id: *feature_id,
                operation: VersionOperation::Update,
                geometry_wkb: geometry_wkb
                    .clone()
                    .or_else(|| previous.geometry_wkb.clone()),
                properties: properties
                    .clone()
                    .unwrap_or_else(|| previous.properties.clone()),
                // native is not inherited the way the fields above are: an
                // omitted one means the new version has no original
                native: native.clone(),
                valid_from,
                valid_to,
            })
        }
        DiffOp::Delete { feature_id } => Ok(ResolvedVersion {
            feature_id: *feature_id,
            operation: VersionOperation::Delete,
            geometry_wkb: None,
            properties: serde_json::json!({}),
            native: None,
            // no valid time on a delete: there is no version to be true
            valid_from: None,
            valid_to: None,
        }),
    }
}

async fn insert_version(
    conn: &mut PgConnection,
    changeset: &OpenChangeset,
    version: &ResolvedVersion,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO feature_versions (feature_id, dataset_id, changeset_id, operation, geometry, properties, valid_from, valid_to, native_geometry, native_crs_wkt, created_at)
         VALUES ($1, $2, $3, $4, ST_GeomFromWKB($5, 4326), $6, $7, $8, ST_GeomFromWKB($9, $10), $11, $12)",
    )
    .bind(version.feature_id)
    .bind(changeset.dataset_id)
    .bind(changeset.changeset_id)
    .bind(version.operation.as_str())
    .bind(&version.geometry_wkb)
    .bind(&version.properties)
    .bind(version.valid_from)
    .bind(version.valid_to)
    .bind(version.native.as_ref().map(|n| n.wkb()))
    .bind(version.native.as_ref().map(|n| n.srid().unwrap_or(0)))
    .bind(version.native.as_ref().and_then(|n| n.crs_wkt()))
    .bind(changeset.created_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// ─── Loading the rules ──────────────────────────────────────────────

pub(crate) fn stored_value_error(message: String) -> StoreError {
    StoreError::Db(sqlx::Error::Decode(message.into()))
}

pub(crate) async fn load_dataset_schema<'c, E>(
    executor: E,
    dataset_id: Uuid,
) -> Result<Option<DatasetSchema>, StoreError>
where
    E: sqlx::Executor<'c, Database = Postgres>,
{
    let Some(row) =
        sqlx::query("SELECT fields, geometry_rules FROM dataset_schemas WHERE dataset_id = $1")
            .bind(dataset_id)
            .fetch_optional(executor)
            .await?
    else {
        return Ok(None);
    };
    let decode = |column: &str, e: serde_json::Error| {
        stored_value_error(format!("dataset_schemas.{column} of {dataset_id}: {e}"))
    };
    Ok(Some(DatasetSchema {
        dataset_id,
        fields: serde_json::from_value(row.get("fields")).map_err(|e| decode("fields", e))?,
        geometry_rules: serde_json::from_value(row.get("geometry_rules"))
            .map_err(|e| decode("geometry_rules", e))?,
    }))
}

pub const DOMAIN_COLUMNS: &str = "id, name, domain_type, field_type, coded_values, range_min, range_max, range_min_date, range_max_date";

pub(crate) fn domain_from_row(row: &PgRow) -> Result<Domain, StoreError> {
    let id: Uuid = row.get("id");
    let bad = |what: String| stored_value_error(format!("domain {id}: {what}"));
    let field_type: DomainFieldType =
        serde_json::from_value(serde_json::Value::String(row.get("field_type")))
            .map_err(|e| bad(e.to_string()))?;
    let domain_type: String = row.get("domain_type");
    let constraint = match (domain_type.as_str(), field_type) {
        ("coded_value", _) => {
            let values: Option<serde_json::Value> = row.get("coded_values");
            let values: Vec<CodedValue> =
                serde_json::from_value(values.ok_or_else(|| bad("no coded_values".into()))?)
                    .map_err(|e| bad(e.to_string()))?;
            DomainConstraint::Coded(values)
        }
        ("range", DomainFieldType::Date) => DomainConstraint::DateRange {
            min: row
                .get::<Option<OffsetDateTime>, _>("range_min_date")
                .ok_or_else(|| bad("no range_min_date".into()))?,
            max: row
                .get::<Option<OffsetDateTime>, _>("range_max_date")
                .ok_or_else(|| bad("no range_max_date".into()))?,
        },
        ("range", _) => DomainConstraint::Range {
            min: row
                .get::<Option<f64>, _>("range_min")
                .ok_or_else(|| bad("no range_min".into()))?,
            max: row
                .get::<Option<f64>, _>("range_max")
                .ok_or_else(|| bad("no range_max".into()))?,
        },
        (other, _) => return Err(bad(format!("domain_type {other}"))),
    };
    Domain::new(id, row.get("name"), field_type, constraint).map_err(bad)
}

pub(crate) async fn dataset_write_rules(
    conn: &mut PgConnection,
    dataset_id: Uuid,
) -> Result<DatasetWriteRules, StoreError> {
    let dataset =
        sqlx::query("SELECT geometry_type, default_subtype_code FROM datasets WHERE id = $1")
            .bind(dataset_id)
            .fetch_one(&mut *conn)
            .await?;
    let schema = load_dataset_schema(&mut *conn, dataset_id).await?;
    let domains = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {DOMAIN_COLUMNS} FROM domains WHERE dataset_id = $1"
    )))
    .bind(dataset_id)
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(domain_from_row)
    .collect::<Result<Vec<_>, _>>()?;
    let subtype_rows = sqlx::query(
        "SELECT subtype_field, code, name, default_values, domain_assignments
         FROM subtypes WHERE dataset_id = $1 ORDER BY code",
    )
    .bind(dataset_id)
    .fetch_all(&mut *conn)
    .await?;
    let subtypes = match subtype_rows.first() {
        None => None,
        Some(first) => {
            let field: String = first.get("subtype_field");
            let mut subtypes = Vec::new();
            for row in &subtype_rows {
                let code: i32 = row.get("code");
                let bad = |what: String| {
                    stored_value_error(format!("subtype {code} of {dataset_id}: {what}"))
                };
                if row.get::<String, _>("subtype_field") != field {
                    return Err(bad("a second subtype_field".into()));
                }
                let default_values: serde_json::Map<String, serde_json::Value> =
                    serde_json::from_value(row.get("default_values"))
                        .map_err(|e| bad(e.to_string()))?;
                let domain_assignments: HashMap<String, Uuid> =
                    serde_json::from_value(row.get("domain_assignments"))
                        .map_err(|e| bad(e.to_string()))?;
                subtypes.push(Subtype {
                    code,
                    name: row.get("name"),
                    default_values,
                    domain_assignments,
                });
            }
            Some(Subtypes {
                field,
                default_code: dataset.get("default_subtype_code"),
                subtypes,
            })
        }
    };
    Ok(DatasetWriteRules {
        schema,
        geometry_type: parse_geometry_type(dataset.get("geometry_type"))?,
        domains,
        subtypes,
    })
}

// ─── Checking stored features ───────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct BranchViolation {
    pub branch_id: Uuid,
    #[serde(flatten)]
    pub violation: ValidationError,
}

impl fmt::Display for BranchViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "branch {}: {}", self.branch_id, self.violation)
    }
}

pub(crate) async fn check_branch_features(
    conn: &mut PgConnection,
    branch_id: Uuid,
    rules: &DatasetWriteRules,
) -> Result<Vec<ValidationError>, StoreError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT f.id, ST_AsBinary(f.geometry) AS geometry, f.properties
         FROM {} f ORDER BY f.id",
        branch_features_subquery("$1")
    )))
    .bind(branch_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .flat_map(|row| {
            rules.check(&ResolvedVersion {
                feature_id: row.get("id"),
                operation: VersionOperation::Update,
                geometry_wkb: row.get("geometry"),
                properties: row.get("properties"),
                native: None,
                valid_from: None,
                valid_to: None,
            })
        })
        .collect())
}

pub(crate) async fn lock_dataset_branches(
    conn: &mut PgConnection,
    dataset_id: Uuid,
) -> Result<Vec<Uuid>, StoreError> {
    // commits lock branches first, then the dataset row through the foreign key of feature_versions
    Ok(
        sqlx::query_scalar("SELECT id FROM branches WHERE dataset_id = $1 ORDER BY id FOR UPDATE")
            .bind(dataset_id)
            .fetch_all(&mut *conn)
            .await?,
    )
}

pub(crate) async fn check_stored_features(
    conn: &mut PgConnection,
    dataset_id: Uuid,
) -> Result<Vec<BranchViolation>, StoreError> {
    let branch_ids = lock_dataset_branches(conn, dataset_id).await?;
    let rules = dataset_write_rules(conn, dataset_id).await?;
    let mut violations = Vec::new();
    for branch_id in branch_ids {
        for violation in check_branch_features(conn, branch_id, &rules).await? {
            violations.push(BranchViolation {
                branch_id,
                violation,
            });
        }
    }
    Ok(violations)
}

pub(crate) fn stored_features_conflict(violations: &[BranchViolation]) -> StoreError {
    StoreError::Conflict(violation_lines(violations))
}

// ─── Check-only route ───────────────────────────────────────────────

async fn lock_check(
    conn: &mut PgConnection,
    check_id: Uuid,
    caller: &str,
) -> Result<CalculationRules, StoreError> {
    let skips_calculation_rules: bool = sqlx::query_scalar(
        "SELECT skip_calculation_rules FROM rule_checks
         WHERE id = $1 AND created_by = $2 FOR UPDATE",
    )
    .bind(check_id)
    .bind(caller)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| StoreError::NotFound(format!("check {check_id}")))?;
    Ok(match skips_calculation_rules {
        true => CalculationRules::Skip,
        false => CalculationRules::Run,
    })
}

// the overlap check of 100,000 lots takes 12 seconds, and Postgres cancels a statement after 30
const MAX_FEATURES_OF_A_STORED_BRANCH_CHECK: i64 = 100_000;

async fn refuse_large_branch(conn: &mut PgConnection, branch_id: Uuid) -> Result<(), StoreError> {
    let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM {} f",
        branch_features_subquery("$1")
    )))
    .bind(branch_id)
    .fetch_one(&mut *conn)
    .await?;
    if count <= MAX_FEATURES_OF_A_STORED_BRANCH_CHECK {
        return Ok(());
    }
    Err(StoreError::Conflict(format!(
        "the branch has {count} features, and a check takes up to \
         {MAX_FEATURES_OF_A_STORED_BRANCH_CHECK}. Split the dataset by area and check each part"
    )))
}

const QUERY_CANCELED: &str = "57014";
const CHECK_TOOK_TOO_LONG: &str = "the check took longer than the server allows. Split the \
     dataset by area and check each part";

pub(crate) fn time_limit_named(error: StoreError, refusal: &str) -> StoreError {
    let StoreError::Db(sqlx::Error::Database(database)) = &error else {
        return error;
    };
    // PostGIS reports a statement timeout inside GEOS as XX000 with this text
    let is_timeout = database.code().as_deref() == Some(QUERY_CANCELED)
        || database.message().contains("InterruptedException");
    match is_timeout {
        true => StoreError::Conflict(refusal.into()),
        false => error,
    }
}

async fn refuse_branch_of_another_dataset(
    conn: &mut PgConnection,
    branch_id: Uuid,
    dataset_id: Uuid,
) -> Result<(), StoreError> {
    let is_of_dataset: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM branches WHERE id = $1 AND dataset_id = $2)",
    )
    .bind(branch_id)
    .bind(dataset_id)
    .fetch_one(&mut *conn)
    .await?;
    match is_of_dataset {
        true => Ok(()),
        false => Err(StoreError::NotFound(format!(
            "branch {branch_id} of dataset {dataset_id}"
        ))),
    }
}

impl PgStore {
    pub async fn create_rule_check(
        &self,
        created_by: &str,
        calculation_rules: CalculationRules,
    ) -> Result<Uuid, StoreError> {
        sqlx::query("DELETE FROM rule_checks WHERE created_at < now() - interval '1 day'")
            .execute(&self.pool)
            .await?;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO rule_checks (id, created_by, skip_calculation_rules) VALUES ($1, $2, $3)",
        )
        .bind(id)
        .bind(created_by)
        .bind(calculation_rules == CalculationRules::Skip)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn add_rule_check_operations(
        &self,
        check_id: Uuid,
        caller: &str,
        branch_id: Uuid,
        operations: &[DiffOp],
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        lock_check(&mut tx, check_id, caller).await?;
        let encoded = operations
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| StoreError::Db(sqlx::Error::Encode(e.into())))?;
        sqlx::query(
            "INSERT INTO rule_check_operations (check_id, branch_id, operation)
             SELECT $1, $2, operation FROM unnest($3::jsonb[]) WITH ORDINALITY AS o(operation, n)
             ORDER BY n",
        )
        .bind(check_id)
        .bind(branch_id)
        .bind(&encoded)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn add_rule_check_topology_rules(
        &self,
        check_id: Uuid,
        caller: &str,
        rules: &[StagedTopologyRule],
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        lock_check(&mut tx, check_id, caller).await?;
        let mut encoded = Vec::with_capacity(rules.len());
        for StagedTopologyRule { rule, branch_id } in rules {
            validate_topology_rule(&mut tx, rule).await?;
            if let Some(branch_id) = branch_id {
                refuse_branch_of_another_dataset(&mut tx, *branch_id, rule.dataset_id).await?;
            }
            let mut value = serde_json::to_value(TopologyRuleBody::from(rule))
                .map_err(|e| StoreError::Db(sqlx::Error::Encode(e.into())))?;
            value["dataset_id"] = serde_json::json!(rule.dataset_id);
            value["branch_id"] = serde_json::json!(branch_id);
            encoded.push(value);
        }
        sqlx::query(
            "INSERT INTO rule_check_topology_rules (check_id, rule)
             SELECT $1, rule FROM unnest($2::jsonb[]) AS rule",
        )
        .bind(check_id)
        .bind(&encoded)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn delete_rule_check(&self, check_id: Uuid, caller: &str) -> Result<(), StoreError> {
        let deleted = sqlx::query("DELETE FROM rule_checks WHERE id = $1 AND created_by = $2")
            .bind(check_id)
            .bind(caller)
            .execute(&self.pool)
            .await?
            .rows_affected();
        if deleted == 0 {
            return Err(StoreError::NotFound(format!("check {check_id}")));
        }
        Ok(())
    }

    pub async fn run_rule_check(
        &self,
        check_id: Uuid,
        caller: &str,
        writer: &Writer,
    ) -> Result<Vec<BranchViolation>, StoreError> {
        let checks_a_stored_branch: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM rule_check_topology_rules
              WHERE check_id = $1 AND rule->>'branch_id' IS NOT NULL)",
        )
        .bind(check_id)
        .fetch_one(&self.pool)
        .await?;
        let _slot = match checks_a_stored_branch {
            true => Some(self.stored_branch_checks.try_acquire().map_err(|_| {
                StoreError::Conflict(
                    "other dataset checks are running. Try again in a minute".into(),
                )
            })?),
            false => None,
        };
        let mut tx = self.pool.begin().await?;
        let calculation_rules = lock_check(&mut tx, check_id, caller).await?;
        let rows = sqlx::query(
            "SELECT branch_id, operation FROM rule_check_operations
             WHERE check_id = $1 ORDER BY position",
        )
        .bind(check_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut edits: Vec<(Uuid, Vec<DiffOp>)> = Vec::new();
        for row in rows {
            let branch_id: Uuid = row.get("branch_id");
            let operation: DiffOp = serde_json::from_value(row.get("operation")).map_err(|e| {
                stored_value_error(format!("rule_check_operations of {check_id}: {e}"))
            })?;
            match edits.iter_mut().find(|(id, _)| *id == branch_id) {
                Some((_, operations)) => operations.push(operation),
                None => edits.push((branch_id, vec![operation])),
            }
        }
        let branch_ids: Vec<Uuid> = edits.iter().map(|(id, _)| *id).collect();
        let locked = sqlx::query(
            "SELECT b.id, b.head, b.dataset_id, d.external_table IS NOT NULL AS external
             FROM branches b JOIN datasets d ON d.id = b.dataset_id
             WHERE b.id = ANY($1) ORDER BY b.id FOR UPDATE OF b",
        )
        .bind(&branch_ids)
        .fetch_all(&mut *tx)
        .await?;
        let context = WriteContext {
            writer,
            merge_parent: None,
            calculation_rules,
        };
        let mut violations = Vec::new();
        for (branch_id, operations) in &edits {
            let row = locked
                .iter()
                .find(|row| row.get::<Uuid, _>("id") == *branch_id)
                .ok_or_else(|| StoreError::NotFound(format!("branch {branch_id}")))?;
            if row.get::<bool, _>("external") {
                return Err(StoreError::Conflict(
                    crate::postgres::EXTERNAL_READ_ONLY.into(),
                ));
            }
            let changeset = open_changeset(
                &mut tx,
                LockedBranch {
                    branch_id: *branch_id,
                    dataset_id: row.get("dataset_id"),
                    head: row.get("head"),
                },
                None,
                "rule check",
                caller,
                operations,
            )
            .await?;
            for violation in
                apply_operations(&mut tx, self, &changeset, operations, context).await?
            {
                violations.push(BranchViolation {
                    branch_id: *branch_id,
                    violation,
                });
            }
        }
        let staged: Vec<serde_json::Value> =
            sqlx::query_scalar("SELECT rule FROM rule_check_topology_rules WHERE check_id = $1")
                .bind(check_id)
                .fetch_all(&mut *tx)
                .await?;
        for mut value in staged {
            let unreadable =
                |e: String| stored_value_error(format!("staged rule of {check_id}: {e}"));
            let dataset_id: Uuid = serde_json::from_value(value["dataset_id"].take())
                .map_err(|e| unreadable(e.to_string()))?;
            let branch_id: Option<Uuid> = serde_json::from_value(value["branch_id"].take())
                .map_err(|e| unreadable(e.to_string()))?;
            if let Some(fields) = value.as_object_mut() {
                fields.remove("dataset_id");
                fields.remove("branch_id");
            }
            let rule = serde_json::from_value::<TopologyRuleBody>(value)
                .map_err(|e| unreadable(e.to_string()))?
                .into_rule(dataset_id)
                .map_err(unreadable)?;
            let branches: Vec<Uuid> = match branch_id {
                Some(branch_id) => {
                    refuse_large_branch(&mut tx, branch_id).await?;
                    vec![branch_id]
                }
                None => locked
                    .iter()
                    .filter(|row| row.get::<Uuid, _>("dataset_id") == dataset_id)
                    .map(|row| row.get("id"))
                    .collect(),
            };
            if branches.is_empty() {
                return Err(StoreError::Conflict(format!(
                    "the check sends a {} rule for dataset {dataset_id} and edits no branch of it",
                    rule.kind.as_str()
                )));
            }
            for branch_id in branches {
                for violation in check_rule(&mut tx, &rule, branch_id, Scope::Branch, writer)
                    .await
                    .map_err(|error| time_limit_named(error, CHECK_TOOK_TOO_LONG))?
                {
                    violations.push(BranchViolation {
                        branch_id,
                        violation,
                    });
                }
            }
        }
        tx.rollback().await?;
        self.delete_rule_check(check_id, caller).await?;
        Ok(violations)
    }
}
