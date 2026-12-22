// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

use ptolemy_arcade::value::{
    Feature, FeatureClass, FeatureSetQuery, FeatureSetSource, SpatialRelation,
    Value as ArcadeValue, WhereTerm, date_only_text, date_text, field_value, keys_match, time_text,
};
use ptolemy_arcade::{Answer, Bind, GeometryQuery, Host, Output, RelatedRows, Statistic};
use ptolemy_core::external::ExternalSource;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{Connection, PgConnection, Row};
use uuid::Uuid;

use crate::attribute_rules::{
    DatasetAttributeRules, FeatureState, RuleRun, dataset_crs, feature_class, native_from_columns,
};
use crate::esri_sql::column::{Cell, Column, Out, Read, placeholder};
use crate::esri_sql::where_clause::{self, Columns, Variable};
use crate::esri_sql::{self as esri, Field, Kind, order_by, shown};
use crate::postgres::branch_features_subquery;
use crate::write_rules::dataset_write_rules;

pub(crate) struct ArcadeHost<'a> {
    pub conn: &'a mut PgConnection,
    pub rules: &'a DatasetAttributeRules,
    pub run: &'a RuleRun<'a>,
}

impl ArcadeHost<'_> {
    fn storage_wkb(&self, wkb: Vec<u8>) -> Result<Vec<u8>, String> {
        match &self.rules.projection {
            Some(projection) => projection.wkb_in_storage(&wkb),
            None => Ok(wkb),
        }
    }

    fn crs_wkb(&self, wkb: Vec<u8>) -> Result<Vec<u8>, String> {
        match &self.rules.projection {
            Some(projection) => projection.wkb_in_crs(&wkb),
            None => Ok(wkb),
        }
    }

    async fn source_of(
        &mut self,
        dataset_id: Uuid,
        title: &str,
    ) -> Result<Arc<FeatureSetSource>, String> {
        let rule_class = &self.rules.class;
        if dataset_id == rule_class.dataset_id {
            return Ok(Arc::new(FeatureSetSource {
                class: rule_class.clone(),
                branch_id: self.run.branch_id,
                hidden_feature: self.run.hidden_feature,
            }));
        }
        let main: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM branches WHERE dataset_id = $1 AND name = 'main'")
                .bind(dataset_id)
                .fetch_optional(&mut *self.conn)
                .await
                .map_err(|e| e.to_string())?;
        let branch_id =
            main.ok_or_else(|| format!("dataset '{title}' has no main branch to read"))?;
        let write_rules = dataset_write_rules(self.conn, dataset_id)
            .await
            .map_err(|e| e.to_string())?;
        let crs = dataset_crs(self.conn, dataset_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(FeatureSetSource {
            class: Arc::new(feature_class(dataset_id, &write_rules, &crs)),
            branch_id,
            hidden_feature: None,
        }))
    }

    fn rows_sql(
        &self,
        query: &FeatureSetQuery,
        external: Option<&ExternalSource>,
        select: &str,
        next: &mut i32,
        binds: &mut Vec<esri::Bind>,
    ) -> Result<String, String> {
        let source = match external {
            Some(external) => external.features_subquery("$1", None),
            None => branch_features_subquery("$1"),
        };
        let columns = DatasetColumns {
            class: &query.source.class,
        };
        let mut predicates = Vec::new();
        for term in &query.filters {
            predicates.push(match term {
                WhereTerm::Sql { clause, variables } => {
                    let variables = variables
                        .iter()
                        .map(|(name, value)| Ok((name.clone(), variable(name, value)?)))
                        .collect::<Result<Vec<_>, String>>()?;
                    where_clause::parse(clause, &columns, &variables)?.sql(next, binds)
                }
                WhereTerm::Equals { field, value } => {
                    let column = columns.column(field)?;
                    where_clause::equals(Cell::Field(column), &variable(field, value)?)
                        .sql(next, binds)
                }
            });
        }
        if let Some(hidden) = query.source.hidden_feature {
            let place = placeholder(next, binds, esri::Bind::Uuids(vec![hidden]));
            predicates.push(format!("NOT (id = ANY({place}::uuid[]))"));
        }
        for filter in &query.spatial_filters {
            let wkb = self.storage_wkb(filter.geometry.wkb.clone())?;
            let place = placeholder(next, binds, esri::Bind::Wkb(wkb));
            let shape = format!("ST_GeomFromWKB({place}, 4326)");
            predicates.push(match filter.relation {
                SpatialRelation::Intersects => format!("ST_Intersects(f.geometry, {shape})"),
                SpatialRelation::Contains => format!("ST_Contains({shape}, f.geometry)"),
                SpatialRelation::Within => format!("ST_Within({shape}, f.geometry)"),
                SpatialRelation::Touches => format!("ST_Touches(f.geometry, {shape})"),
                SpatialRelation::Crosses => format!("ST_Crosses(f.geometry, {shape})"),
                SpatialRelation::Overlaps => format!("ST_Overlaps(f.geometry, {shape})"),
                SpatialRelation::EnvelopeIntersects => format!("f.geometry && {shape}"),
            });
        }
        let condition = match predicates.is_empty() {
            true => "TRUE".to_string(),
            false => predicates.join(" AND "),
        };
        let order = match &query.order {
            Some(clause) => {
                order_by::rows_sql(&order_by::parse(clause)?, &columns, "id", next, binds)?
            }
            None => "id".to_string(),
        };
        let limit = query
            .limit
            .map(|limit| format!(" LIMIT {limit}"))
            .unwrap_or_default();
        Ok(format!(
            "SELECT {select} FROM {source} f WHERE {condition} ORDER BY {order}{limit}"
        ))
    }

    async fn external(&self, query: &FeatureSetQuery) -> Result<Option<ExternalSource>, String> {
        self.run
            .store
            .external_for_branch(query.source.branch_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn fetch(
        &mut self,
        query: &FeatureSetQuery,
        external: Option<&ExternalSource>,
        sql: &str,
        binds: &[esri::Bind],
    ) -> Result<Vec<PgRow>, String> {
        let statement = esri::bound(sql, query.source.branch_id, binds);
        if external.is_some() {
            let pool = self
                .run
                .store
                .external_pool()
                .await
                .map_err(|e| e.to_string())?;
            return statement.fetch_all(pool).await.map_err(|e| e.to_string());
        }
        // postgres aborts the whole transaction on a failed statement
        let mut savepoint = self.conn.begin().await.map_err(|e| e.to_string())?;
        let rows = statement
            .fetch_all(&mut *savepoint)
            .await
            .map_err(|e| e.to_string())?;
        savepoint.commit().await.map_err(|e| e.to_string())?;
        Ok(rows)
    }

    async fn aggregate(
        &mut self,
        query: &FeatureSetQuery,
        external: Option<&ExternalSource>,
        sql: &str,
        binds: &[esri::Bind],
    ) -> Result<Option<f64>, String> {
        let rows = self.fetch(query, external, sql, binds).await?;
        let row = rows
            .first()
            .ok_or_else(|| "the aggregate answered no row".to_string())?;
        row.try_get::<Option<f64>, _>(0).map_err(|e| e.to_string())
    }

    fn feature_of(&self, query: &FeatureSetQuery, row: &PgRow) -> Result<Feature, String> {
        let class = &query.source.class;
        let feature_id: Uuid = row.get("id");
        let properties: Value = row.get("properties");
        let attributes = properties
            .as_object()
            .map(|map| {
                map.iter()
                    .filter(|(key, _)| match &query.fields {
                        Some(fields) => fields.iter().any(|field| keys_match(field, key)),
                        None => true,
                    })
                    .map(|(key, json)| {
                        let field = class.fields.iter().find(|f| keys_match(&f.name, key));
                        (key.clone(), field_value(field, json))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let geometry_wkb: Option<Vec<u8>> = row.get("geometry");
        let native = native_from_columns(
            row.get("native_geometry"),
            row.get("native_srid"),
            row.get("native_crs_wkt"),
        );
        let geometry = self.rules.geometry(&FeatureState {
            feature_id,
            properties: &properties,
            geometry_wkb: geometry_wkb.as_deref(),
            native: native.as_ref(),
        })?;
        Ok(Feature {
            id: Some(feature_id),
            attributes,
            geometry,
            class: Some(class.clone()),
        })
    }
}

struct DatasetColumns<'a> {
    class: &'a FeatureClass,
}

impl DatasetColumns<'_> {
    fn column(&self, name: &str) -> Result<Column, String> {
        let fields = &self.class.fields;
        let column = |name: &str, kind| {
            Ok(Column {
                name: name.to_string(),
                kind,
            })
        };
        if let Some(field) = fields.iter().find(|f| keys_match(&f.name, name)) {
            return column(&field.name, Kind::of(&field.field_type));
        }
        if keys_match(name, "globalid") {
            return column(name, Kind::GlobalId);
        }
        // a dataset with no schema has no field types, so every property reads as text
        if fields.is_empty() {
            return column(name, Kind::Text);
        }
        Err(self.missing(name))
    }
}

impl Columns for DatasetColumns<'_> {
    fn cell(&self, name: &str) -> Option<Cell> {
        self.column(name).ok().map(Cell::Field)
    }

    fn missing(&self, name: &str) -> String {
        format!("the dataset has no field '{}'", shown(name))
    }
}

fn variable(name: &str, value: &ArcadeValue) -> Result<Variable, String> {
    Ok(match value {
        ArcadeValue::Null => Variable::Null,
        ArcadeValue::Number(n) => Variable::Number(*n),
        ArcadeValue::Text(text) => Variable::Text(text.clone()),
        ArcadeValue::Boolean(b) => Variable::Text(b.to_string()),
        ArcadeValue::Date(date) => Variable::Text(date_text(*date)),
        ArcadeValue::DateOnly(date) => Variable::Text(date_only_text(*date)),
        ArcadeValue::Time(time) => Variable::Text(time_text(*time)),
        other => {
            return Err(format!(
                "@{name} is a {}, which a where clause cannot compare",
                other.type_name()
            ));
        }
    })
}

fn statistic_sql(statistic: Statistic) -> &'static str {
    match statistic {
        Statistic::Sum => "sum",
        Statistic::Min => "min",
        Statistic::Max => "max",
        Statistic::Average => "avg",
        // arcade's Stdev and Variance over an Array are the population forms
        Statistic::Stdev => "stddev_pop",
        Statistic::Variance => "var_pop",
    }
}

const ROW_COLUMNS: &str = "f.id, f.properties, ST_AsBinary(f.geometry) AS geometry,
    ST_AsBinary(f.native_geometry) AS native_geometry,
    ST_SRID(f.native_geometry) AS native_srid, f.native_crs_wkt";
// external relations have no native geometry
const EXTERNAL_ROW_COLUMNS: &str = "f.id, f.properties, ST_AsBinary(f.geometry) AS geometry,
    NULL::bytea AS native_geometry, NULL::int AS native_srid, NULL::text AS native_crs_wkt";
const NO_GEOMETRY_COLUMNS: &str = "f.id, f.properties, NULL::bytea AS geometry,
    NULL::bytea AS native_geometry, NULL::int AS native_srid, NULL::text AS native_crs_wkt";

impl Host for ArcadeHost<'_> {
    async fn run_geometry_query(&mut self, query: GeometryQuery) -> Result<Answer, String> {
        let mut binds = Vec::with_capacity(query.binds.len());
        for bind in query.binds {
            binds.push(match bind {
                Bind::GeodeticGeometry(wkb) => Bind::GeodeticGeometry(self.storage_wkb(wkb)?),
                other => other,
            });
        }
        let sql = format!("SELECT {}", query.select);
        let mut statement = sqlx::query(sqlx::AssertSqlSafe(sql));
        for bind in binds {
            statement = match bind {
                Bind::PlanarGeometry(wkb) | Bind::GeodeticGeometry(wkb) => statement.bind(wkb),
                Bind::Number(n) => statement.bind(n),
                Bind::Text(text) => statement.bind(text),
            };
        }
        // postgres aborts the whole transaction on a failed statement
        let mut savepoint = self.conn.begin().await.map_err(|e| e.to_string())?;
        let row = statement
            .fetch_one(&mut *savepoint)
            .await
            .map_err(|e| e.to_string())?;
        savepoint.commit().await.map_err(|e| e.to_string())?;
        let unreadable = |e: sqlx::Error| e.to_string();
        Ok(match query.output {
            Output::Boolean => row
                .try_get::<Option<bool>, _>(0)
                .map_err(unreadable)?
                .map_or(Answer::Null, Answer::Boolean),
            Output::Number => row
                .try_get::<Option<f64>, _>(0)
                .map_err(unreadable)?
                .map_or(Answer::Null, Answer::Number),
            Output::Text => row
                .try_get::<Option<String>, _>(0)
                .map_err(unreadable)?
                .map_or(Answer::Null, Answer::Text),
            Output::PlanarGeometry => row
                .try_get::<Option<Vec<u8>>, _>(0)
                .map_err(unreadable)?
                .map_or(Answer::Null, Answer::Geometry),
            Output::GeodeticGeometry => {
                match row.try_get::<Option<Vec<u8>>, _>(0).map_err(unreadable)? {
                    Some(wkb) => Answer::Geometry(self.crs_wkb(wkb)?),
                    None => Answer::Null,
                }
            }
        })
    }

    async fn feature_set_by_name(&mut self, title: &str) -> Result<Arc<FeatureSetSource>, String> {
        // arcgis writes the class's GDB_Items UUID in braces
        let catalog_id = title
            .strip_prefix('{')
            .and_then(|inner| inner.strip_suffix('}'))
            .and_then(|inner| Uuid::parse_str(inner).ok());
        let datastore = "AND (id = $2 OR project_id = $3)";
        let lookup = match catalog_id {
            Some(id) => sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT id FROM datasets WHERE source_catalog_id = $1 {datastore}"
            )))
            .bind(id),
            None => sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT id FROM datasets WHERE name = $1 {datastore}"
            )))
            .bind(title),
        };
        let found: Vec<Uuid> = lookup
            .bind(self.rules.class.dataset_id)
            .bind(self.rules.project_id)
            .fetch_all(&mut *self.conn)
            .await
            .map_err(|e| e.to_string())?;
        match found.as_slice() {
            [dataset_id] => self.source_of(*dataset_id, title).await,
            [] => Err(format!(
                "FeatureSetByName finds no dataset '{}' in the rule's datastore",
                shown(title)
            )),
            _ => Err(format!(
                "FeatureSetByName finds more than one dataset '{}' in the rule's datastore",
                shown(title)
            )),
        }
    }

    async fn related_rows(
        &mut self,
        feature: &Feature,
        relationship: &str,
    ) -> Result<RelatedRows, String> {
        let dataset_id = feature
            .class
            .as_ref()
            .map(|class| class.dataset_id)
            .ok_or_else(|| "the feature belongs to no dataset".to_string())?;
        let rows = sqlx::query(
            "SELECT origin_dataset_id, destination_dataset_id, origin_primary_key,
                    origin_foreign_key
             FROM relationship_classes
             WHERE name = $1 AND $2 IN (origin_dataset_id, destination_dataset_id)",
        )
        .bind(relationship)
        .bind(dataset_id)
        .fetch_all(&mut *self.conn)
        .await
        .map_err(|e| e.to_string())?;
        let row = match rows.as_slice() {
            [row] => row,
            [] => {
                return Err(format!(
                    "the feature's dataset has no relationship named '{}'",
                    shown(relationship)
                ));
            }
            _ => {
                return Err(format!(
                    "the feature's dataset has more than one relationship named '{}'",
                    shown(relationship)
                ));
            }
        };
        let origin: Uuid = row.get("origin_dataset_id");
        let destination: Uuid = row.get("destination_dataset_id");
        let primary_key: String = row.get("origin_primary_key");
        let foreign_key: String = row.get("origin_foreign_key");
        // relationship_classes names the feature id 'id'
        let key_field = |key: &str| match key {
            "id" => "GlobalID".to_string(),
            other => other.to_string(),
        };
        let key_value = |key: &str| -> Result<ArcadeValue, String> {
            match (key, feature.id) {
                ("id", Some(id)) => Ok(ArcadeValue::Text(id.to_string())),
                _ => feature
                    .attribute(key)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("the feature has no attribute '{key}'")),
            }
        };
        let (other, filter) = match origin == dataset_id {
            true => (
                destination,
                WhereTerm::Equals {
                    field: foreign_key,
                    value: key_value(&primary_key)?,
                },
            ),
            false => (
                origin,
                WhereTerm::Equals {
                    field: key_field(&primary_key),
                    value: key_value(&foreign_key)?,
                },
            ),
        };
        let source = self.source_of(other, relationship).await?;
        Ok(RelatedRows { source, filter })
    }

    async fn features(&mut self, query: &FeatureSetQuery) -> Result<Vec<Feature>, String> {
        let external = self.external(query).await?;
        let select = match (query.include_geometry, &external) {
            (false, _) => NO_GEOMETRY_COLUMNS,
            (true, Some(_)) => EXTERNAL_ROW_COLUMNS,
            (true, None) => ROW_COLUMNS,
        };
        let mut next = 2;
        let mut binds = Vec::new();
        let sql = self.rows_sql(query, external.as_ref(), select, &mut next, &mut binds)?;
        let rows = self.fetch(query, external.as_ref(), &sql, &binds).await?;
        rows.iter().map(|row| self.feature_of(query, row)).collect()
    }

    async fn count(&mut self, query: &FeatureSetQuery) -> Result<f64, String> {
        let external = self.external(query).await?;
        let mut next = 2;
        let mut binds = Vec::new();
        let rows = self.rows_sql(query, external.as_ref(), "f.id", &mut next, &mut binds)?;
        let sql = format!("SELECT count(*)::float8 FROM ({rows}) s");
        let count = self
            .aggregate(query, external.as_ref(), &sql, &binds)
            .await?;
        count.ok_or_else(|| "count answered null".to_string())
    }

    async fn statistic(
        &mut self,
        query: &FeatureSetQuery,
        statistic: Statistic,
        field: &str,
    ) -> Result<Option<f64>, String> {
        let columns = DatasetColumns {
            class: &query.source.class,
        };
        let column = columns.column(field)?;
        if !column.numeric() {
            return Err(format!("'{}' is not a numeric field", shown(field)));
        }
        let external = self.external(query).await?;
        let mut next = 2;
        let mut binds = Vec::new();
        let value = column.sql(true, &mut next, &mut binds);
        let select = format!("{value} AS value");
        let rows = self.rows_sql(query, external.as_ref(), &select, &mut next, &mut binds)?;
        let sql = format!(
            "SELECT {}(value)::float8 FROM ({rows}) s",
            statistic_sql(statistic)
        );
        self.aggregate(query, external.as_ref(), &sql, &binds).await
    }

    async fn distinct(
        &mut self,
        query: &FeatureSetQuery,
        fields: &[String],
    ) -> Result<Vec<Feature>, String> {
        if fields.is_empty() {
            return Err("Distinct takes at least one field".into());
        }
        let class = &query.source.class;
        let columns = DatasetColumns { class };
        let external = self.external(query).await?;
        let mut next = 2;
        let mut binds = Vec::new();
        let mut outputs = Vec::with_capacity(fields.len());
        let mut selected = Vec::with_capacity(fields.len());
        for name in fields {
            let column = columns.column(name)?;
            selected.push(column.natural(&mut next, &mut binds));
            outputs.push(Out {
                field: Field {
                    name: name.clone(),
                    alias: name.clone(),
                    kind: column.kind,
                },
                read: Read::of(column.kind),
            });
        }
        let rows = self.rows_sql(
            query,
            external.as_ref(),
            "f.id, f.properties",
            &mut next,
            &mut binds,
        )?;
        let order: Vec<String> = (1..=selected.len()).map(|at| at.to_string()).collect();
        let sql = format!(
            "SELECT DISTINCT {} FROM ({rows}) s ORDER BY {}",
            selected.join(", "),
            order.join(", ")
        );
        let rows = self.fetch(query, external.as_ref(), &sql, &binds).await?;
        Ok(rows
            .iter()
            .map(|row| Feature {
                id: None,
                attributes: outputs
                    .iter()
                    .enumerate()
                    .map(|(at, out)| {
                        let field = class
                            .fields
                            .iter()
                            .find(|f| keys_match(&f.name, &out.field.name));
                        (
                            out.field.name.clone(),
                            field_value(field, &out.value(row, at)),
                        )
                    })
                    .collect(),
                geometry: None,
                class: Some(class.clone()),
            })
            .collect())
    }
}
