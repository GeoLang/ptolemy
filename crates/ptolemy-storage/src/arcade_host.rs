// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

use ptolemy_arcade::memory::{MEMORY_LIMIT_BYTES, over_memory_limit, read_feature_bytes};
use ptolemy_arcade::value::{
    Feature, FeatureClass, FeatureSetQuery, FeatureSetSource, SpatialFilter, SpatialReference,
    SpatialRelation, Value as ArcadeValue, WhereTerm, date_only_text, date_text, field_value,
    keys_match, time_text,
};
use ptolemy_arcade::{Answer, Bind, GeometryQuery, Host, Output, Statistic};
use ptolemy_core::external::ExternalSource;
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{Connection, PgConnection, Row};
use tokio_stream::StreamExt;
use uuid::Uuid;

use crate::attribute_rules::{
    DatasetAttributeRules, FeatureState, RuleRun, dataset_crs, feature_class, native_from_columns,
};
use crate::esri_sql::column::{Cell, Column, Out, Read, placeholder};
use crate::esri_sql::where_clause::{self, Columns, Variable};
use crate::esri_sql::{self as esri, Field, Kind, order_by, shown};
use crate::postgres::branch_features_subquery;
use crate::relationships::{
    AskedBranch, RelatedDirection, main_branch_of, related_features_subquery,
    relationship_classes_of,
};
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
                related_keys: None,
            }));
        }
        let branch_id = main_branch_of(self.conn, dataset_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("dataset '{title}' has no main branch to read"))?;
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
            related_keys: None,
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
        let mut source = match (external, &query.source.related_keys) {
            (Some(external), None) => external.features_subquery("$1", None),
            (None, None) => branch_features_subquery("$1"),
            (None, Some(keys)) => related_features_subquery("$1", keys, next, binds),
            (Some(_), Some(_)) => {
                return Err("an external dataset has no relationship classes".to_string());
            }
        };
        let columns = DatasetColumns {
            class: &query.source.class,
        };
        if let Some(hidden) = query.source.hidden_feature {
            let place = placeholder(next, binds, esri::Bind::Uuids(vec![hidden]));
            source = format!("(SELECT * FROM {source} s WHERE NOT (id = ANY({place}::uuid[])))");
        }
        // postgres applies LIMIT last, so whatever follows Top reads the limited rows
        for rows in &query.limited {
            let selection = Selection {
                filters: &rows.filters,
                spatial_filters: &rows.spatial_filters,
                order: rows.order.as_deref(),
            };
            let rest = self.selection_sql(&selection, &columns, next, binds)?;
            source = format!("(SELECT f.* FROM {source} f {rest} LIMIT {})", rows.limit);
        }
        let selection = Selection {
            filters: &query.filters,
            spatial_filters: &query.spatial_filters,
            order: query.order.as_deref(),
        };
        let rest = self.selection_sql(&selection, &columns, next, binds)?;
        let limit = query
            .limit
            .map(|limit| format!(" LIMIT {limit}"))
            .unwrap_or_default();
        Ok(format!("SELECT {select} FROM {source} f {rest}{limit}"))
    }

    fn selection_sql(
        &self,
        selection: &Selection<'_>,
        columns: &DatasetColumns<'_>,
        next: &mut i32,
        binds: &mut Vec<esri::Bind>,
    ) -> Result<String, String> {
        let mut predicates = Vec::new();
        for term in selection.filters {
            predicates.push(match term {
                WhereTerm::Sql { clause, variables } => {
                    let variables = variables
                        .iter()
                        .map(|(name, value)| Ok((name.clone(), variable(name, value)?)))
                        .collect::<Result<Vec<_>, String>>()?;
                    where_clause::parse(clause, columns, &variables)?.sql(next, binds)
                }
                WhereTerm::Equals { field, value } => {
                    let column = columns.column(field)?;
                    where_clause::equals(Cell::Field(column), &variable(field, value)?)
                        .sql(next, binds)
                }
            });
        }
        for filter in selection.spatial_filters {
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
        let order = match selection.order {
            Some(clause) => {
                order_by::rows_sql(&order_by::parse(clause)?, columns, "id", next, binds)?
            }
            None => "id".to_string(),
        };
        Ok(format!("WHERE {condition} ORDER BY {order}"))
    }

    async fn external(&self, query: &FeatureSetQuery) -> Result<Option<ExternalSource>, String> {
        self.run
            .store
            .external_for_branch(query.source.branch_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn fetch<T>(
        &mut self,
        query: &FeatureSetQuery,
        external: Option<&ExternalSource>,
        sql: &str,
        binds: &[esri::Bind],
        read: impl Fn(&PgRow) -> Result<ReadRow<T>, String>,
    ) -> Result<Vec<T>, String> {
        let statement = esri::bound(sql, query.source.branch_id, binds);
        if external.is_some() {
            let pool = self
                .run
                .store
                .external_pool()
                .await
                .map_err(|e| e.to_string())?;
            return read_rows(statement.fetch(pool), read).await;
        }
        // postgres aborts the whole transaction on a failed statement
        let mut savepoint = self.conn.begin().await.map_err(|e| e.to_string())?;
        let rows = read_rows(statement.fetch(&mut *savepoint), read).await?;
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
        let rows = self
            .fetch(query, external, sql, binds, |row| {
                row.try_get::<Option<f64>, _>(0)
                    .map(|value| ReadRow { value, bytes: 0 })
                    .map_err(|e| e.to_string())
            })
            .await?;
        rows.first()
            .copied()
            .ok_or_else(|| "the aggregate answered no row".to_string())
    }
}

fn feature_of(
    rules: &DatasetAttributeRules,
    query: &FeatureSetQuery,
    row: &PgRow,
) -> Result<Feature, String> {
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
    let geometry = rules.geometry(&FeatureState {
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

struct Selection<'a> {
    filters: &'a [WhereTerm],
    spatial_filters: &'a [SpatialFilter],
    order: Option<&'a str>,
}

struct ReadRow<T> {
    value: T,
    bytes: usize,
}

fn feature_row(feature: Feature) -> ReadRow<Feature> {
    ReadRow {
        bytes: read_feature_bytes(&feature),
        value: feature,
    }
}

// read one at a time, so a FeatureSet past the memory limit is refused before all of it arrives
async fn read_rows<T>(
    mut rows: impl tokio_stream::Stream<Item = Result<PgRow, sqlx::Error>> + Unpin,
    read: impl Fn(&PgRow) -> Result<ReadRow<T>, String>,
) -> Result<Vec<T>, String> {
    let mut values = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next().await {
        let row = read(&row.map_err(|e| e.to_string())?)?;
        bytes += row.bytes;
        if bytes > MEMORY_LIMIT_BYTES {
            return Err(over_memory_limit().message);
        }
        values.push(row.value);
    }
    Ok(values)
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
        ArcadeValue::Text(text) => Variable::Text(text.to_string()),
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

// a geometry's size is read beside it, so one past the memory limit stays in postgres
fn limited_geometry_sql(select: &str) -> String {
    // offset 0 stops postgres from computing the geometry once for each use of it
    format!(
        "SELECT CASE WHEN octet_length(answer) <= {MEMORY_LIMIT_BYTES} THEN answer END,
                octet_length(answer) > {MEMORY_LIMIT_BYTES}
         FROM (SELECT {select} AS answer OFFSET 0) s"
    )
}

fn limited_geometry(row: &PgRow) -> Result<Option<Vec<u8>>, String> {
    let unreadable = |e: sqlx::Error| e.to_string();
    let too_large: Option<bool> = row.try_get(1).map_err(unreadable)?;
    if too_large == Some(true) {
        return Err(over_memory_limit().message);
    }
    row.try_get(0).map_err(unreadable)
}

pub(crate) async fn datasets_titled(
    conn: &mut PgConnection,
    title: &str,
    rule_dataset_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<Vec<Uuid>, sqlx::Error> {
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
    lookup
        .bind(rule_dataset_id)
        .bind(project_id)
        .fetch_all(conn)
        .await
}

impl Host for ArcadeHost<'_> {
    fn spatial_reference(&self) -> Option<SpatialReference> {
        Some(self.rules.class.spatial_reference.clone())
    }

    async fn run_geometry_query(&mut self, query: GeometryQuery) -> Result<Answer, String> {
        let mut binds = Vec::with_capacity(query.binds.len());
        for bind in query.binds {
            binds.push(match bind {
                Bind::GeodeticGeometry(wkb) => Bind::GeodeticGeometry(self.storage_wkb(wkb)?),
                other => other,
            });
        }
        let sql = match query.output {
            Output::PlanarGeometry | Output::GeodeticGeometry => {
                limited_geometry_sql(&query.select)
            }
            Output::Boolean | Output::Number | Output::Text => format!("SELECT {}", query.select),
        };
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
            Output::PlanarGeometry => {
                limited_geometry(&row)?.map_or(Answer::Null, Answer::Geometry)
            }
            Output::GeodeticGeometry => match limited_geometry(&row)? {
                Some(wkb) => Answer::Geometry(self.crs_wkb(wkb)?),
                None => Answer::Null,
            },
        })
    }

    async fn feature_set_by_name(&mut self, title: &str) -> Result<Arc<FeatureSetSource>, String> {
        let found = datasets_titled(
            self.conn,
            title,
            self.rules.class.dataset_id,
            self.rules.project_id,
        )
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
    ) -> Result<Arc<FeatureSetSource>, String> {
        let dataset_id = feature
            .class
            .as_ref()
            .map(|class| class.dataset_id)
            .ok_or_else(|| "the feature belongs to no dataset".to_string())?;
        let classes = relationship_classes_of(self.conn, dataset_id)
            .await
            .map_err(|e| e.to_string())?;
        let mut named = classes.iter().filter(|class| class.name == relationship);
        let class = match (named.next(), named.next()) {
            (Some(class), None) => class,
            (None, _) => {
                return Err(format!(
                    "the feature's dataset has no relationship named '{}'",
                    shown(relationship)
                ));
            }
            (Some(_), Some(_)) => {
                return Err(format!(
                    "the feature's dataset has more than one relationship named '{}'",
                    shown(relationship)
                ));
            }
        };
        let path = class.key_path(match class.origin_dataset_id == dataset_id {
            true => RelatedDirection::Forward,
            false => RelatedDirection::Backward,
        });
        let key = match path.near_key {
            None => json!(feature.id),
            Some(field) => {
                let value = feature
                    .attribute(field)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("the feature has no attribute '{field}'"))?;
                match variable(field, &value)? {
                    Variable::Null => Value::Null,
                    Variable::Number(number) => json!(number),
                    Variable::Text(text) => json!(text),
                }
            }
        };
        let asked = AskedBranch {
            dataset_id: self.rules.class.dataset_id,
            branch_id: self.run.branch_id,
        };
        let keys = path
            .related_keys(self.conn, &key, asked)
            .await
            .map_err(|e| e.to_string())?;
        let source = self.source_of(path.far_dataset_id, relationship).await?;
        Ok(Arc::new(FeatureSetSource {
            related_keys: Some(keys),
            ..(*source).clone()
        }))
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
        let rules = self.rules;
        self.fetch(query, external.as_ref(), &sql, &binds, |row| {
            feature_of(rules, query, row).map(feature_row)
        })
        .await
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
        self.fetch(query, external.as_ref(), &sql, &binds, |row| {
            Ok(feature_row(Feature {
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
            }))
        })
        .await
    }
}
