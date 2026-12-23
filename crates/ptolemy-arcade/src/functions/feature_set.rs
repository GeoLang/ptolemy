// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

use super::{Context, feature, takes};
use crate::ArcadeError;
use crate::host::{Host, Statistic};
use crate::value::{
    Feature, FeatureSet, FeatureSetQuery, FeatureSetSource, LimitedRows, SpatialFilter,
    SpatialRelation, Value, WhereTerm, lock,
};

pub const FEATURE_SET: &[&str] = &[
    "featuresetbyname",
    "featuresetbyrelationshipname",
    "filterbysubtypecode",
    "orderby",
];

const SET_FIRST: &[&str] = &[
    "top",
    "first",
    "count",
    "distinct",
    "sum",
    "min",
    "max",
    "average",
    "mean",
    "stdev",
    "variance",
    "intersects",
    "envelopeintersects",
    "touches",
    "crosses",
    "overlaps",
    "schema",
    "domain",
    "domainname",
    "domaincode",
    "subtypes",
];

const SET_SECOND: &[&str] = &["contains", "within"];

pub fn handles(name: &str, arguments: &[Value]) -> bool {
    let is_set = |at: usize| matches!(arguments.get(at), Some(Value::FeatureSet(_)));
    FEATURE_SET.contains(&name)
        || (SET_FIRST.contains(&name) && is_set(0))
        || (SET_SECOND.contains(&name) && is_set(1))
}

pub async fn call<H: Host>(
    name: &str,
    arguments: &[Value],
    context: &mut Context,
    host: &mut H,
) -> Result<Value, ArcadeError> {
    match name {
        "featuresetbyname" => by_name(arguments, host).await,
        "featuresetbyrelationshipname" => by_relationship(arguments, host).await,
        "filterbysubtypecode" => filter_by_subtype_code(arguments),
        "orderby" => order_by(arguments),
        "top" => top(arguments),
        "first" => first(arguments, host).await,
        "count" => count(arguments, host).await,
        "distinct" => distinct(arguments, host).await,
        "sum" | "min" | "max" | "average" | "mean" | "stdev" | "variance" => {
            statistic(name, arguments, host).await
        }
        "intersects" | "envelopeintersects" | "touches" | "crosses" | "overlaps" => {
            spatial(name, arguments, SetAt::First)
        }
        "contains" | "within" => spatial(name, arguments, SetAt::Second),
        _ => class_function(name, arguments, context),
    }
}

impl FeatureSetQuery {
    pub fn every_feature(source: Arc<FeatureSetSource>) -> FeatureSetQuery {
        FeatureSetQuery {
            source,
            limited: Vec::new(),
            filters: Vec::new(),
            spatial_filters: Vec::new(),
            order: None,
            limit: None,
            fields: None,
            include_geometry: true,
        }
    }
}

fn set_value(query: FeatureSetQuery) -> Value {
    Value::FeatureSet(Arc::new(FeatureSet::Query(query)))
}

fn read_query<'a>(name: &str, value: &'a Value) -> Result<&'a FeatureSetQuery, ArcadeError> {
    match value {
        Value::FeatureSet(set) => match &**set {
            FeatureSet::Query(query) => Ok(query),
            FeatureSet::DistinctRows(_) => Err(ArcadeError::new(format!(
                "{name} takes a FeatureSet read from a dataset, not the answer of Distinct"
            ))),
        },
        other => Err(ArcadeError::new(format!(
            "{name} takes a FeatureSet, not a {}",
            other.type_name()
        ))),
    }
}

// postgres parses each limited query inside the next one
const MAX_LIMITED_QUERIES: usize = 32;

fn selected(
    query: &FeatureSetQuery,
    change: impl FnOnce(&mut FeatureSetQuery),
) -> Result<Value, ArcadeError> {
    let mut query = query.clone();
    if let Some(limit) = query.limit.take() {
        if query.limited.len() == MAX_LIMITED_QUERIES {
            return Err(ArcadeError::new(format!(
                "a FeatureSet is filtered or ordered after Top more than {MAX_LIMITED_QUERIES} \
                 times"
            )));
        }
        query.limited.push(LimitedRows {
            filters: std::mem::take(&mut query.filters),
            spatial_filters: std::mem::take(&mut query.spatial_filters),
            order: query.order.clone(),
            limit,
        });
    }
    change(&mut query);
    Ok(set_value(query))
}

struct ReadOptions {
    fields: Option<Vec<String>>,
    include_geometry: bool,
}

fn read_options(name: &str, rest: &[Value]) -> Result<ReadOptions, ArcadeError> {
    let fields = match rest.first() {
        None => None,
        Some(Value::Array(items)) => {
            let items = lock(items).clone();
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::Text(text) => names.push(text.to_string()),
                    other => {
                        return Err(ArcadeError::new(format!(
                            "{name}'s field names are Text, not a {}",
                            other.type_name()
                        )));
                    }
                }
            }
            match names.iter().any(|name| name == "*") {
                true => None,
                false => Some(names),
            }
        }
        Some(other) => {
            return Err(ArcadeError::new(format!(
                "{name}'s field names are an Array, not a {}",
                other.type_name()
            )));
        }
    };
    let include_geometry = match rest.get(1) {
        None => true,
        Some(Value::Boolean(include)) => *include,
        Some(other) => {
            return Err(ArcadeError::new(format!(
                "{name}'s includeGeometry is a Boolean, not a {}",
                other.type_name()
            )));
        }
    };
    Ok(ReadOptions {
        fields,
        include_geometry,
    })
}

fn opened(source: Arc<FeatureSetSource>, options: ReadOptions) -> FeatureSetQuery {
    FeatureSetQuery {
        fields: options.fields,
        include_geometry: options.include_geometry,
        ..FeatureSetQuery::every_feature(source)
    }
}

async fn by_name<H: Host>(arguments: &[Value], host: &mut H) -> Result<Value, ArcadeError> {
    let [Value::Datastore, Value::Text(title), rest @ ..] = arguments else {
        return Err(takes(
            "FeatureSetByName",
            "$datastore, a title, and optional field names and includeGeometry",
        ));
    };
    if rest.len() > 2 {
        return Err(takes(
            "FeatureSetByName",
            "$datastore, a title, and optional field names and includeGeometry",
        ));
    }
    let options = read_options("FeatureSetByName", rest)?;
    let source = host
        .feature_set_by_name(title)
        .await
        .map_err(ArcadeError::new)?;
    Ok(set_value(opened(source, options)))
}

async fn by_relationship<H: Host>(arguments: &[Value], host: &mut H) -> Result<Value, ArcadeError> {
    let expected = "a Feature, a relationship name, and optional field names and includeGeometry";
    let [Value::Feature(feature), Value::Text(name), rest @ ..] = arguments else {
        return Err(takes("FeatureSetByRelationshipName", expected));
    };
    if rest.len() > 2 {
        return Err(takes("FeatureSetByRelationshipName", expected));
    }
    let options = read_options("FeatureSetByRelationshipName", rest)?;
    let source = host
        .related_rows(feature, name)
        .await
        .map_err(ArcadeError::new)?;
    Ok(set_value(opened(source, options)))
}

pub fn variable_names(clause: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = clause;
    while let Some(at) = rest.find('@') {
        rest = &rest[at + 1..];
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        if end > 0 {
            names.push(rest[..end].to_string());
        }
        rest = &rest[end..];
    }
    names
}

pub fn filter(arguments: &[Value], variables: Vec<(String, Value)>) -> Result<Value, ArcadeError> {
    let [set, Value::Text(clause)] = arguments else {
        return Err(takes("Filter", "a FeatureSet and an SQL-92 condition"));
    };
    let query = read_query("Filter", set)?;
    selected(query, |query| {
        query.filters.push(WhereTerm::Sql {
            clause: clause.to_string(),
            variables,
        })
    })
}

fn filter_by_subtype_code(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let [set, Value::Number(code)] = arguments else {
        return Err(takes(
            "FilterBySubtypeCode",
            "a FeatureSet and a subtype code",
        ));
    };
    let query = read_query("FilterBySubtypeCode", set)?;
    let field = match &query.source.class.subtypes {
        Some(subtypes) => subtypes.field.clone(),
        None => return Err(ArcadeError::new("the FeatureSet's dataset has no subtypes")),
    };
    selected(query, |query| {
        query.filters.push(WhereTerm::Equals {
            field,
            value: Value::Number(*code),
        })
    })
}

fn order_by(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let [set, Value::Text(clause)] = arguments else {
        return Err(takes("OrderBy", "a FeatureSet and an order clause"));
    };
    let query = read_query("OrderBy", set)?;
    selected(query, |query| query.order = Some(clause.to_string()))
}

fn top(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let [Value::FeatureSet(set), Value::Number(count)] = arguments else {
        return Err(takes("Top", "a FeatureSet and a count"));
    };
    if count.fract() != 0.0 || *count < 0.0 {
        return Err(ArcadeError::new(format!(
            "Top takes a whole count, not {count}"
        )));
    }
    let count = *count as u64;
    Ok(match &**set {
        FeatureSet::Query(query) => set_value(FeatureSetQuery {
            limit: Some(query.limit.map_or(count, |limit| limit.min(count))),
            ..query.clone()
        }),
        FeatureSet::DistinctRows(rows) => Value::FeatureSet(Arc::new(FeatureSet::DistinctRows(
            rows.iter().take(count as usize).cloned().collect(),
        ))),
    })
}

fn single_set<'a>(name: &str, arguments: &'a [Value]) -> Result<&'a FeatureSet, ArcadeError> {
    match arguments {
        [Value::FeatureSet(set)] => Ok(set),
        _ => Err(takes(name, "a FeatureSet")),
    }
}

pub async fn rows<H: Host>(set: &FeatureSet, host: &mut H) -> Result<Vec<Value>, ArcadeError> {
    match set {
        FeatureSet::Query(query) => Ok(read_features(query, host)
            .await?
            .into_iter()
            .map(|feature| Value::Feature(Arc::new(feature)))
            .collect()),
        FeatureSet::DistinctRows(rows) => Ok(rows.iter().cloned().map(Value::Feature).collect()),
    }
}

async fn read_features<H: Host>(
    query: &FeatureSetQuery,
    host: &mut H,
) -> Result<Vec<Feature>, ArcadeError> {
    host.features(query)
        .await
        .map_err(|e| ArcadeError::new(format!("reading the FeatureSet failed: {e}")))
}

async fn first<H: Host>(arguments: &[Value], host: &mut H) -> Result<Value, ArcadeError> {
    let first = match single_set("First", arguments)? {
        FeatureSet::Query(query) => {
            let mut query = query.clone();
            query.limit = Some(query.limit.map_or(1, |limit| limit.min(1)));
            read_features(&query, host)
                .await?
                .into_iter()
                .next()
                .map(Arc::new)
        }
        FeatureSet::DistinctRows(rows) => rows.first().cloned(),
    };
    Ok(first.map_or(Value::Null, Value::Feature))
}

async fn count<H: Host>(arguments: &[Value], host: &mut H) -> Result<Value, ArcadeError> {
    let count = match single_set("Count", arguments)? {
        FeatureSet::Query(query) => host
            .count(query)
            .await
            .map_err(|e| ArcadeError::new(format!("Count failed in the database: {e}")))?,
        FeatureSet::DistinctRows(rows) => rows.len() as f64,
    };
    Ok(Value::Number(count))
}

fn field_names(name: &str, value: &Value) -> Result<Vec<String>, ArcadeError> {
    match value {
        Value::Text(field) => Ok(vec![field.to_string()]),
        Value::Array(items) => lock(items)
            .iter()
            .map(|item| match item {
                Value::Text(field) => Ok(field.to_string()),
                other => Err(ArcadeError::new(format!(
                    "{name} takes field names, not a {}",
                    other.type_name()
                ))),
            })
            .collect(),
        other => Err(ArcadeError::new(format!(
            "{name} takes a field name or an Array of them, not a {}",
            other.type_name()
        ))),
    }
}

async fn distinct<H: Host>(arguments: &[Value], host: &mut H) -> Result<Value, ArcadeError> {
    let [set, fields] = arguments else {
        return Err(takes("Distinct", "a FeatureSet and field names"));
    };
    let query = read_query("Distinct", set)?;
    let fields = field_names("Distinct", fields)?;
    let rows = host
        .distinct(query, &fields)
        .await
        .map_err(|e| ArcadeError::new(format!("Distinct failed in the database: {e}")))?;
    Ok(Value::FeatureSet(Arc::new(FeatureSet::DistinctRows(
        rows.into_iter().map(Arc::new).collect(),
    ))))
}

async fn statistic<H: Host>(
    name: &str,
    arguments: &[Value],
    host: &mut H,
) -> Result<Value, ArcadeError> {
    let statistic = match name {
        "sum" => Statistic::Sum,
        "min" => Statistic::Min,
        "max" => Statistic::Max,
        "average" | "mean" => Statistic::Average,
        "stdev" => Statistic::Stdev,
        _ => Statistic::Variance,
    };
    let [set, Value::Text(field)] = arguments else {
        return Err(takes(name, "a FeatureSet and a field name"));
    };
    let query = read_query(name, set)?;
    let answer = host
        .statistic(query, statistic, field)
        .await
        .map_err(|e| ArcadeError::new(format!("{name} failed in the database: {e}")))?;
    Ok(answer.map_or(Value::Null, Value::Number))
}

#[derive(Clone, Copy)]
enum SetAt {
    First,
    Second,
}

fn spatial(name: &str, arguments: &[Value], set_at: SetAt) -> Result<Value, ArcadeError> {
    let relation = match name {
        "intersects" => SpatialRelation::Intersects,
        "envelopeintersects" => SpatialRelation::EnvelopeIntersects,
        "touches" => SpatialRelation::Touches,
        "crosses" => SpatialRelation::Crosses,
        "overlaps" => SpatialRelation::Overlaps,
        "contains" => SpatialRelation::Contains,
        _ => SpatialRelation::Within,
    };
    let (set, shape) = match (set_at, arguments) {
        (SetAt::First, [set, shape]) | (SetAt::Second, [shape, set]) => (set, shape),
        _ => return Err(takes(name, "a FeatureSet and a geometry")),
    };
    let geometry = match shape {
        Value::Geometry(geometry) => geometry.clone(),
        Value::Feature(feature) => match &feature.geometry {
            Some(geometry) => Arc::new(geometry.clone()),
            None => {
                return Err(ArcadeError::new(format!(
                    "{name}'s feature has no geometry"
                )));
            }
        },
        other => {
            return Err(ArcadeError::new(format!(
                "{name} takes a geometry, not a {}",
                other.type_name()
            )));
        }
    };
    let query = read_query(name, set)?;
    selected(query, |query| {
        query
            .spatial_filters
            .push(SpatialFilter { relation, geometry })
    })
}

fn class_function(
    name: &str,
    arguments: &[Value],
    context: &mut Context,
) -> Result<Value, ArcadeError> {
    let Some((set, rest)) = arguments.split_first() else {
        return Err(takes(name, "a FeatureSet"));
    };
    let query = read_query(name, set)?;
    let empty = Feature {
        id: None,
        attributes: Vec::new(),
        geometry: None,
        class: Some(query.source.class.clone()),
    };
    if name == "domain" {
        let [Value::Text(field), subtype @ ..] = rest else {
            return Err(takes(
                "Domain",
                "a FeatureSet, a field name and an optional subtype",
            ));
        };
        if subtype.len() > 1 {
            return Err(takes(
                "Domain",
                "a FeatureSet, a field name and an optional subtype",
            ));
        }
        return feature::domain(&empty, field, subtype.first());
    }
    let mut delegated = vec![Value::Feature(Arc::new(empty))];
    delegated.extend(rest.iter().cloned());
    feature::call(name, &delegated, context).unwrap_or_else(|| {
        Err(ArcadeError::new(format!(
            "'{name}' does not take a FeatureSet"
        )))
    })
}
