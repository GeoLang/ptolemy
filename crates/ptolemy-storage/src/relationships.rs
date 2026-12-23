// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_arcade::value::{RelatedKeys, keys_match};
use ptolemy_core::Feature;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::esri_sql::{self as esri, Bind, column::placeholder, shown};
use crate::grant::WriteGrant;
use crate::postgres::{PgStore, StoreError, branch_features_among};
use crate::write_rules::load_dataset_schema;

// ─── Definitions ────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationshipMapping {
    pub dataset_id: Uuid,
    #[serde(default)]
    pub destination_primary_key: Option<String>,
    pub destination_foreign_key: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RelationshipClass {
    pub id: Uuid,
    pub name: String,
    pub origin_dataset_id: Uuid,
    pub destination_dataset_id: Uuid,
    pub origin_primary_key: Option<String>,
    pub origin_foreign_key: String,
    pub mapping: Option<RelationshipMapping>,
    pub cardinality: String,
    pub forward_label: String,
    pub backward_label: String,
    pub is_composite: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelatedDirection {
    Forward,
    Backward,
}

pub struct RelationshipClassInput<'a> {
    pub name: &'a str,
    pub origin_primary_key: Option<&'a str>,
    pub origin_foreign_key: &'a str,
    pub mapping: Option<RelationshipMappingInput<'a>>,
    pub cardinality: &'a str,
    pub forward_label: &'a str,
    pub backward_label: &'a str,
    pub is_composite: bool,
}

pub struct RelationshipMappingInput<'a> {
    pub grant: &'a WriteGrant,
    pub destination_primary_key: Option<&'a str>,
    pub destination_foreign_key: &'a str,
}

const RELATIONSHIP_CLASS_COLUMNS: &str = "id, name, origin_dataset_id, destination_dataset_id,
    origin_primary_key, origin_foreign_key, mapping_dataset_id, destination_primary_key,
    destination_foreign_key, cardinality, COALESCE(forward_label, '') AS forward_label,
    COALESCE(backward_label, '') AS backward_label, is_composite";

fn class_from_row(row: &PgRow) -> RelationshipClass {
    RelationshipClass {
        id: row.get("id"),
        name: row.get("name"),
        origin_dataset_id: row.get("origin_dataset_id"),
        destination_dataset_id: row.get("destination_dataset_id"),
        origin_primary_key: row.get("origin_primary_key"),
        origin_foreign_key: row.get("origin_foreign_key"),
        mapping: row
            .get::<Option<Uuid>, _>("mapping_dataset_id")
            .map(|dataset_id| RelationshipMapping {
                dataset_id,
                destination_primary_key: row.get("destination_primary_key"),
                destination_foreign_key: row.get("destination_foreign_key"),
            }),
        cardinality: row.get("cardinality"),
        forward_label: row.get("forward_label"),
        backward_label: row.get("backward_label"),
        is_composite: row.get("is_composite"),
    }
}

pub(crate) async fn relationship_classes_of(
    conn: &mut PgConnection,
    dataset_id: Uuid,
) -> Result<Vec<RelationshipClass>, sqlx::Error> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RELATIONSHIP_CLASS_COLUMNS} FROM relationship_classes
         WHERE origin_dataset_id = $1 OR destination_dataset_id = $1
         ORDER BY name, id"
    )))
    .bind(dataset_id)
    .fetch_all(conn)
    .await?;
    Ok(rows.iter().map(class_from_row).collect())
}

async fn declared_field(
    conn: &mut PgConnection,
    dataset_id: Uuid,
    key: &str,
) -> Result<String, StoreError> {
    let fields = load_dataset_schema(conn, dataset_id)
        .await?
        .map(|schema| schema.fields)
        .unwrap_or_default();
    if fields.is_empty() {
        return Ok(key.to_string());
    }
    fields
        .into_iter()
        .find(|field| keys_match(&field.name, key))
        .map(|field| field.name)
        .ok_or_else(|| {
            StoreError::Invalid(format!(
                "dataset {dataset_id} has no field '{}' to key a relationship class on",
                shown(key)
            ))
        })
}

impl PgStore {
    pub async fn relationship_classes(
        &self,
        dataset_id: Uuid,
    ) -> Result<Vec<RelationshipClass>, StoreError> {
        let mut conn = self.read_pool().acquire().await?;
        Ok(relationship_classes_of(&mut conn, dataset_id).await?)
    }

    pub async fn relationship_class(&self, id: Uuid) -> Result<RelationshipClass, StoreError> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {RELATIONSHIP_CLASS_COLUMNS} FROM relationship_classes WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(self.read_pool())
        .await?
        .ok_or_else(|| StoreError::NotFound("not found".into()))?;
        Ok(class_from_row(&row))
    }

    pub async fn create_relationship_class(
        &self,
        origin: &WriteGrant,
        destination: &WriteGrant,
        input: &RelationshipClassInput<'_>,
    ) -> Result<Uuid, StoreError> {
        if input.cardinality == "many_to_many" && input.mapping.is_none() {
            return Err(StoreError::Invalid(
                "a many_to_many relationship class needs a mapping dataset".into(),
            ));
        }
        let mut conn = self.pool.acquire().await?;
        let origin_primary_key = match input.origin_primary_key {
            Some(key) => Some(declared_field(&mut conn, origin.id(), key).await?),
            None => None,
        };
        let foreign_key_dataset = input
            .mapping
            .as_ref()
            .map_or(destination.id(), |mapping| mapping.grant.id());
        let origin_foreign_key =
            declared_field(&mut conn, foreign_key_dataset, input.origin_foreign_key).await?;
        let mapping = match &input.mapping {
            Some(mapping) => Some(RelationshipMapping {
                dataset_id: mapping.grant.id(),
                destination_primary_key: match mapping.destination_primary_key {
                    Some(key) => Some(declared_field(&mut conn, destination.id(), key).await?),
                    None => None,
                },
                destination_foreign_key: declared_field(
                    &mut conn,
                    mapping.grant.id(),
                    mapping.destination_foreign_key,
                )
                .await?,
            }),
            None => None,
        };
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO relationship_classes
                (id, name, origin_dataset_id, destination_dataset_id, origin_primary_key,
                 origin_foreign_key, mapping_dataset_id, destination_primary_key,
                 destination_foreign_key, cardinality, forward_label, backward_label, is_composite)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(id)
        .bind(input.name)
        .bind(origin.id())
        .bind(destination.id())
        .bind(origin_primary_key)
        .bind(origin_foreign_key)
        .bind(mapping.as_ref().map(|mapping| mapping.dataset_id))
        .bind(
            mapping
                .as_ref()
                .and_then(|mapping| mapping.destination_primary_key.as_deref()),
        )
        .bind(
            mapping
                .as_ref()
                .map(|mapping| mapping.destination_foreign_key.as_str()),
        )
        .bind(input.cardinality)
        .bind(input.forward_label)
        .bind(input.backward_label)
        .bind(input.is_composite)
        .execute(&mut *conn)
        .await?;
        Ok(id)
    }

    pub async fn delete_relationship_class(&self, grant: &WriteGrant) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM relationship_classes WHERE id = $1")
            .bind(grant.id())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn related_feature_ids(
        &self,
        class: &RelationshipClass,
        direction: RelatedDirection,
        feature: &Feature,
        branch_id: Uuid,
    ) -> Result<Vec<Uuid>, StoreError> {
        let mut conn = self.read_pool().acquire().await?;
        let asked = AskedBranch {
            dataset_id: feature.dataset_id,
            branch_id,
        };
        let path = class.key_path(direction);
        let key = match path.near_key {
            None => json!(feature.id),
            Some(field) => feature.properties[field].clone(),
        };
        let keys = path.related_keys(&mut conn, &key, asked).await?;
        let branch_id = branch_to_read(&mut conn, asked, path.far_dataset_id).await?;
        let mut binds = Vec::new();
        let source = related_features_subquery("$1", &keys, &mut 2, &mut binds);
        let sql = format!("SELECT id FROM {source} f ORDER BY id");
        let rows = esri::bound(&sql, branch_id, &binds)
            .fetch_all(&mut *conn)
            .await?;
        Ok(rows.iter().map(|row| row.get("id")).collect())
    }
}

// ─── Finding related features ───────────────────────────────────────

#[derive(Clone, Copy)]
pub(crate) struct AskedBranch {
    pub dataset_id: Uuid,
    pub branch_id: Uuid,
}

pub(crate) async fn main_branch_of(
    conn: &mut PgConnection,
    dataset_id: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM branches WHERE dataset_id = $1 AND name = 'main'")
        .bind(dataset_id)
        .fetch_optional(conn)
        .await
}

async fn branch_to_read(
    conn: &mut PgConnection,
    asked: AskedBranch,
    dataset_id: Uuid,
) -> Result<Uuid, StoreError> {
    if dataset_id == asked.dataset_id {
        return Ok(asked.branch_id);
    }
    main_branch_of(conn, dataset_id).await?.ok_or_else(|| {
        StoreError::Conflict(format!("dataset {dataset_id} has no main branch to read"))
    })
}

pub(crate) struct KeyPath<'a> {
    pub near_key: Option<&'a str>,
    mapping: Option<MappingKeys<'a>>,
    pub far_dataset_id: Uuid,
    far_key: Option<&'a str>,
}

struct MappingKeys<'a> {
    dataset_id: Uuid,
    near_key: &'a str,
    far_key: &'a str,
}

impl RelationshipClass {
    pub fn dataset_ids(&self) -> Vec<Uuid> {
        [self.origin_dataset_id, self.destination_dataset_id]
            .into_iter()
            .chain(self.mapping.as_ref().map(|mapping| mapping.dataset_id))
            .collect()
    }

    pub(crate) fn key_path(&self, direction: RelatedDirection) -> KeyPath<'_> {
        let origin_primary_key = self.origin_primary_key.as_deref();
        let origin_foreign_key = self.origin_foreign_key.as_str();
        match (direction, &self.mapping) {
            (RelatedDirection::Forward, None) => KeyPath {
                near_key: origin_primary_key,
                mapping: None,
                far_dataset_id: self.destination_dataset_id,
                far_key: Some(origin_foreign_key),
            },
            (RelatedDirection::Backward, None) => KeyPath {
                near_key: Some(origin_foreign_key),
                mapping: None,
                far_dataset_id: self.origin_dataset_id,
                far_key: origin_primary_key,
            },
            (RelatedDirection::Forward, Some(mapping)) => KeyPath {
                near_key: origin_primary_key,
                mapping: Some(MappingKeys {
                    dataset_id: mapping.dataset_id,
                    near_key: origin_foreign_key,
                    far_key: &mapping.destination_foreign_key,
                }),
                far_dataset_id: self.destination_dataset_id,
                far_key: mapping.destination_primary_key.as_deref(),
            },
            (RelatedDirection::Backward, Some(mapping)) => KeyPath {
                near_key: mapping.destination_primary_key.as_deref(),
                mapping: Some(MappingKeys {
                    dataset_id: mapping.dataset_id,
                    near_key: &mapping.destination_foreign_key,
                    far_key: origin_foreign_key,
                }),
                far_dataset_id: self.origin_dataset_id,
                far_key: origin_primary_key,
            },
        }
    }
}

impl KeyPath<'_> {
    pub(crate) async fn related_keys(
        &self,
        conn: &mut PgConnection,
        near_value: &Value,
        asked: AskedBranch,
    ) -> Result<RelatedKeys, StoreError> {
        let near_values = std::slice::from_ref(near_value);
        let Some(mapping) = &self.mapping else {
            return Ok(matching_keys(self.far_key, near_values));
        };
        let branch_id = branch_to_read(conn, asked, mapping.dataset_id).await?;
        let mut next = 2;
        let mut binds = Vec::new();
        let source = related_features_subquery(
            "$1",
            &matching_keys(Some(mapping.near_key), near_values),
            &mut next,
            &mut binds,
        );
        let far_key = placeholder(
            &mut next,
            &mut binds,
            Bind::Text(Some(mapping.far_key.to_string())),
        );
        let sql = format!(
            "SELECT DISTINCT properties->{far_key} AS value FROM {source} m
             WHERE properties->{far_key} IS NOT NULL"
        );
        let rows = esri::bound(&sql, branch_id, &binds).fetch_all(conn).await?;
        let far_values: Vec<Value> = rows.iter().map(|row| row.get("value")).collect();
        Ok(matching_keys(self.far_key, &far_values))
    }
}

fn matching_keys(key: Option<&str>, values: &[Value]) -> RelatedKeys {
    match key {
        None => RelatedKeys::FeatureIds(
            values
                .iter()
                .filter_map(|value| Uuid::parse_str(value.as_str()?).ok())
                .collect(),
        ),
        Some(field) => RelatedKeys::FieldValues {
            field: field.to_string(),
            values: values.iter().flat_map(equal_key_values).collect(),
        },
    }
}

fn equal_key_values(value: &Value) -> Vec<Value> {
    match value {
        Value::Number(number) => {
            // arcade numbers are floats, and an integer field in a geodatabase can be a double
            const LARGEST_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;
            let whole = number
                .as_f64()
                .filter(|n| number.is_f64() && n.fract() == 0.0 && n.abs() < LARGEST_EXACT_INTEGER);
            let number = whole.map_or(value.clone(), |n| json!(n as i64));
            vec![json!(number.to_string()), number]
        }
        Value::String(text) => {
            // arcgis writes one guid with or without braces and in either case
            if let Ok(guid) = Uuid::parse_str(text) {
                let lower = guid.to_string();
                let upper = lower.to_uppercase();
                return vec![
                    json!(format!("{{{lower}}}")),
                    json!(format!("{{{upper}}}")),
                    json!(lower),
                    json!(upper),
                ];
            }
            let number = text
                .parse::<i64>()
                .ok()
                .filter(|number| number.to_string() == *text);
            std::iter::once(value.clone())
                .chain(number.map(|number| json!(number)))
                .collect()
        }
        Value::Bool(_) => vec![value.clone()],
        Value::Null | Value::Array(_) | Value::Object(_) => Vec::new(),
    }
}

pub(crate) fn related_features_subquery(
    branch_expr: &str,
    keys: &RelatedKeys,
    next: &mut i32,
    binds: &mut Vec<Bind>,
) -> String {
    match keys {
        RelatedKeys::FeatureIds(ids) => {
            let ids = placeholder(next, binds, Bind::Uuids(ids.clone()));
            branch_features_among(branch_expr, &format!("SELECT unnest({ids}::uuid[])"))
        }
        RelatedKeys::FieldValues { field, values } => {
            let field = placeholder(next, binds, Bind::Text(Some(field.clone())));
            let values = placeholder(next, binds, Bind::JsonValues(values.clone()));
            // an older version of a feature can have the key that its newest version no longer has
            let candidates = format!(
                "SELECT v.feature_id FROM unnest({values}::jsonb[]) AS wanted (value)
                   JOIN feature_versions v
                     ON v.properties @> jsonb_build_object({field}::text, wanted.value)"
            );
            let source = branch_features_among(branch_expr, &candidates);
            format!(
                "(SELECT * FROM {source} s
                  WHERE properties->{field}::text IN (SELECT unnest({values}::jsonb[])))"
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_equals_itself_as_a_number_and_as_text() {
        for (value, equal) in [
            (json!(5), vec![json!("5"), json!(5)]),
            (json!(5.0), vec![json!("5"), json!(5)]),
            (json!("5"), vec![json!("5"), json!(5)]),
            (json!("007"), vec![json!("007")]),
            (json!("A-1"), vec![json!("A-1")]),
            (json!(null), vec![]),
        ] {
            assert_eq!(equal_key_values(&value), equal, "{value}");
        }
    }

    #[test]
    fn a_guid_key_equals_every_spelling_arcgis_writes() {
        let lower = "6b5a2e31-0f4e-4f79-9e5c-3c1e9b7a0001";
        let braced = format!("{{{}}}", lower.to_uppercase());
        let from_lower = equal_key_values(&json!(lower));
        assert!(from_lower.contains(&json!(braced)), "{from_lower:?}");
        assert_eq!(equal_key_values(&json!(braced)), from_lower);
    }
}
