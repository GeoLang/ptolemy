// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::cmp::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

use ptolemy_core::GeometryType;
use ptolemy_core::schema::{Domain, FieldDef, FieldType, Subtypes};
use serde_json::Value as Json;
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime, Time};
use uuid::Uuid;

use crate::ArcadeError;
use crate::memory::{Allowance, Memory};
use crate::syntax::FunctionDeclaration;

#[derive(Debug, Clone, PartialEq)]
pub enum SpatialReference {
    Wkid(i32),
    Wkt(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Geometry {
    pub wkb: Vec<u8>,
    pub spatial_reference: Option<SpatialReference>,
    pub is_extent: bool,
}

#[derive(Debug, Clone)]
pub struct FeatureClass {
    pub dataset_id: Uuid,
    pub fields: Vec<FieldDef>,
    pub domains: Vec<Domain>,
    pub subtypes: Option<Subtypes>,
    pub geometry_type: GeometryType,
    pub spatial_reference: SpatialReference,
}

#[derive(Debug, Clone)]
pub struct Feature {
    pub id: Option<Uuid>,
    pub attributes: Vec<(String, Value)>,
    pub geometry: Option<Geometry>,
    pub class: Option<Arc<FeatureClass>>,
}

#[derive(Debug, Clone)]
pub struct FeatureSetSource {
    pub class: Arc<FeatureClass>,
    pub branch_id: Uuid,
    // a stored feature checked as an insert, which an insert does not see yet
    pub hidden_feature: Option<Uuid>,
    pub related_keys: Option<RelatedKeys>,
}

#[derive(Debug, Clone)]
pub enum RelatedKeys {
    FeatureIds(Vec<Uuid>),
    FieldValues {
        field: String,
        values: Vec<serde_json::Value>,
    },
}

#[derive(Debug, Clone)]
pub enum WhereTerm {
    Sql {
        clause: String,
        variables: Vec<(String, Value)>,
    },
    Equals {
        field: String,
        value: Value,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpatialRelation {
    Intersects,
    Contains,
    Within,
    Touches,
    Crosses,
    Overlaps,
    EnvelopeIntersects,
}

#[derive(Debug, Clone)]
pub struct SpatialFilter {
    pub relation: SpatialRelation,
    pub geometry: Arc<Geometry>,
}

#[derive(Debug, Clone)]
pub struct LimitedRows {
    pub filters: Vec<WhereTerm>,
    pub spatial_filters: Vec<SpatialFilter>,
    pub order: Option<String>,
    pub limit: u64,
}

#[derive(Debug, Clone)]
pub struct FeatureSetQuery {
    pub source: Arc<FeatureSetSource>,
    // each one selects from the rows of the one before, and `filters` from the last
    pub limited: Vec<LimitedRows>,
    pub filters: Vec<WhereTerm>,
    pub spatial_filters: Vec<SpatialFilter>,
    pub order: Option<String>,
    pub limit: Option<u64>,
    // None reads every field
    pub fields: Option<Vec<String>>,
    pub include_geometry: bool,
}

#[derive(Debug)]
pub enum FeatureSet {
    Query(FeatureSetQuery),
    DistinctRows(Vec<Arc<Feature>>),
}

#[derive(Debug, Default)]
pub struct Dictionary {
    entries: Vec<(String, Value)>,
}

pub type ArrayRef = Arc<Mutex<Vec<Value>>>;
pub type DictionaryRef = Arc<Mutex<Dictionary>>;

#[derive(Debug, Clone)]
pub enum Value {
    Null,
    Boolean(bool),
    Number(f64),
    Text(Arc<str>),
    Date(OffsetDateTime),
    DateOnly(Date),
    Time(Time),
    Array(ArrayRef),
    Dictionary(DictionaryRef),
    Feature(Arc<Feature>),
    Geometry(Arc<Geometry>),
    FeatureSet(Arc<FeatureSet>),
    Datastore,
    Function(Arc<FunctionDeclaration>),
    Builtin(String),
}

pub fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    // panics abort the whole evaluation, so data behind a poisoned lock is never used
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Dictionary {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(k, _)| keys_match(k, key))
            .map(|(_, v)| v)
    }

    pub fn set(&mut self, key: &str, value: Value) {
        match self.entries.iter_mut().find(|(k, _)| keys_match(k, key)) {
            Some(entry) => entry.1 = value,
            None => self.entries.push((key.to_string(), value)),
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let index = self.entries.iter().position(|(k, _)| keys_match(k, key))?;
        Some(self.entries.remove(index).1)
    }

    pub fn entries(&self) -> &[(String, Value)] {
        &self.entries
    }
}

pub fn keys_match(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl Feature {
    pub fn attribute(&self, name: &str) -> Result<Option<Value>, ArcadeError> {
        let mut matches = self.attributes.iter().filter(|(k, _)| keys_match(k, name));
        let found = matches.next();
        if let Some((other, _)) = matches.next() {
            return Err(ArcadeError::new(format!(
                "the feature has two attributes named '{}' and '{other}'",
                found.map(|(k, _)| k.as_str()).unwrap_or(name)
            )));
        }
        if let Some((_, value)) = found {
            return Ok(Some(value.clone()));
        }
        Ok(match self.id {
            Some(id) if keys_match(name, "globalid") => {
                Some(Value::text(ptolemy_core::feature::global_id(id)))
            }
            _ => None,
        })
    }

    pub fn field(&self, name: &str) -> Option<&FieldDef> {
        self.class
            .as_ref()?
            .fields
            .iter()
            .find(|field| keys_match(&field.name, name))
    }
}

impl Value {
    pub fn text(text: impl Into<Arc<str>>) -> Value {
        Value::Text(text.into())
    }

    pub fn array(items: Vec<Value>) -> Value {
        Value::Array(Arc::new(Mutex::new(items)))
    }

    pub fn dictionary(entries: Vec<(String, Value)>) -> Value {
        let mut dictionary = Dictionary::default();
        for (key, value) in entries {
            dictionary.set(&key, value);
        }
        Value::Dictionary(Arc::new(Mutex::new(dictionary)))
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "Null",
            Value::Boolean(_) => "Boolean",
            Value::Number(_) => "Number",
            Value::Text(_) => "String",
            Value::Date(_) => "Date",
            Value::DateOnly(_) => "DateOnly",
            Value::Time(_) => "Time",
            Value::Array(_) => "Array",
            Value::Dictionary(_) => "Dictionary",
            Value::Feature(_) => "Feature",
            Value::Geometry(geometry) => geometry_type_name(geometry),
            Value::FeatureSet(_) => "FeatureSet",
            Value::Datastore => "FeatureSetCollection",
            Value::Function(_) | Value::Builtin(_) => "Function",
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn from_json(json: &Json) -> Value {
        match json {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Boolean(*b),
            Json::Number(n) => Value::Number(n.as_f64().unwrap_or(f64::NAN)),
            Json::String(s) => Value::text(s.as_str()),
            Json::Array(items) => Value::array(items.iter().map(Value::from_json).collect()),
            Json::Object(map) => Value::dictionary(
                map.iter()
                    .map(|(k, v)| (k.clone(), Value::from_json(v)))
                    .collect(),
            ),
        }
    }

    pub fn to_json(&self) -> Result<Json, ArcadeError> {
        json_at(self, 0, &mut Allowance::default())
    }

    // a copy that shares no Array or Dictionary with this value
    pub fn detached(&self) -> Result<Value, ArcadeError> {
        detached_at(self, 0, &mut Allowance::default())
    }
}

pub const MAX_NESTING: usize = 100;

pub fn too_deep() -> ArcadeError {
    ArcadeError::new(format!(
        "the value nests deeper than {MAX_NESTING} levels or contains itself"
    ))
}

fn detached_entries(
    entries: Vec<(String, Value)>,
    depth: usize,
    allowance: &mut Allowance,
) -> Result<Vec<(String, Value)>, ArcadeError> {
    entries
        .into_iter()
        .map(|(key, item)| {
            allowance.spend(size_of::<(String, Value)>() + key.len())?;
            Ok((key, detached_at(&item, depth + 1, allowance)?))
        })
        .collect()
}

fn detached_feature(
    feature: &Arc<Feature>,
    depth: usize,
    allowance: &mut Allowance,
) -> Result<Arc<Feature>, ArcadeError> {
    let shares_nothing = feature.attributes.iter().all(|(_, item)| {
        !matches!(
            item,
            Value::Array(_) | Value::Dictionary(_) | Value::Feature(_)
        )
    });
    if shares_nothing {
        return Ok(feature.clone());
    }
    let attributes = detached_entries(feature.attributes.clone(), depth, allowance)?;
    Ok(Arc::new(Feature {
        attributes,
        ..Feature::clone(feature)
    }))
}

fn detached_at(
    value: &Value,
    depth: usize,
    allowance: &mut Allowance,
) -> Result<Value, ArcadeError> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    Ok(match value {
        Value::Array(items) => {
            let items = lock(items).clone();
            allowance.spend(size_of_val(items.as_slice()) + size_of::<Vec<Value>>())?;
            Value::array(
                items
                    .iter()
                    .map(|item| detached_at(item, depth + 1, allowance))
                    .collect::<Result<_, _>>()?,
            )
        }
        Value::Dictionary(dictionary) => {
            let entries = lock(dictionary).entries().to_vec();
            Value::Dictionary(Arc::new(Mutex::new(Dictionary {
                entries: detached_entries(entries, depth, allowance)?,
            })))
        }
        Value::Feature(feature) => Value::Feature(detached_feature(feature, depth, allowance)?),
        Value::FeatureSet(set) => match &**set {
            FeatureSet::Query(_) => value.clone(),
            FeatureSet::DistinctRows(rows) => {
                Value::FeatureSet(Arc::new(FeatureSet::DistinctRows(
                    rows.iter()
                        .map(|row| detached_feature(row, depth, allowance))
                        .collect::<Result<_, _>>()?,
                )))
            }
        },
        other => other.clone(),
    })
}

fn json_at(value: &Value, depth: usize, allowance: &mut Allowance) -> Result<Json, ArcadeError> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    allowance.spend(JSON_VALUE_BYTES)?;
    Ok(match value {
        Value::Null => Json::Null,
        Value::Boolean(b) => Json::Bool(*b),
        Value::Number(n) => serde_json::Number::from_f64(*n)
            .map(Json::Number)
            .ok_or_else(|| ArcadeError::new(format!("{n} cannot be stored")))?,
        Value::Text(s) => {
            allowance.spend(s.len())?;
            Json::String(s.to_string())
        }
        Value::Date(date) => Json::String(date_text(*date)),
        Value::DateOnly(date) => Json::String(date_only_text(*date)),
        Value::Time(time) => Json::String(time_text(*time)),
        Value::Array(items) => {
            let items = lock(items).clone();
            Json::Array(
                items
                    .iter()
                    .map(|item| json_at(item, depth + 1, allowance))
                    .collect::<Result<_, _>>()?,
            )
        }
        Value::Dictionary(dictionary) => {
            let entries = lock(dictionary).entries().to_vec();
            json_object(&entries, allowance, |item, allowance| {
                json_at(item, depth + 1, allowance)
            })?
        }
        Value::Feature(_)
        | Value::Geometry(_)
        | Value::FeatureSet(_)
        | Value::Datastore
        | Value::Function(_)
        | Value::Builtin(_) => {
            return Err(ArcadeError::new(format!(
                "a {} cannot be stored in a field",
                value.type_name()
            )));
        }
    })
}

pub fn json_object(
    entries: &[(String, Value)],
    allowance: &mut Allowance,
    json_of: impl Fn(&Value, &mut Allowance) -> Result<Json, ArcadeError>,
) -> Result<Json, ArcadeError> {
    let mut object = serde_json::Map::new();
    for (key, item) in entries {
        allowance.spend(key.len())?;
        object.insert(key.clone(), json_of(item, allowance)?);
    }
    Ok(Json::Object(object))
}

// a serde_json value with its key's String and its share of the map or array
pub const JSON_VALUE_BYTES: usize = 96;

pub fn parse_json(name: &str, text: &str, memory: &mut Memory) -> Result<Json, ArcadeError> {
    let values = text
        .bytes()
        .filter(|byte| matches!(byte, b',' | b'[' | b'{'))
        .count();
    memory.charge(text.len() + values.saturating_mul(JSON_VALUE_BYTES))?;
    serde_json::from_str(text)
        .map_err(|error| ArcadeError::new(format!("{name} takes JSON text: {error}")))
}

pub fn geometry_type_name(geometry: &Geometry) -> &'static str {
    if geometry.is_extent {
        return "Extent";
    }
    match wkb_type(&geometry.wkb) % 1000 {
        1 => "Point",
        4 => "Multipoint",
        2 | 5 => "Polyline",
        3 | 6 => "Polygon",
        _ => "Geometry",
    }
}

fn wkb_type(wkb: &[u8]) -> u32 {
    let Some(bytes) = wkb.get(1..5) else {
        return 0;
    };
    let bytes: [u8; 4] = [bytes[0], bytes[1], bytes[2], bytes[3]];
    let raw = if wkb[0] == 1 {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    };
    // ewkb flags sit in the high bits
    raw & 0x0fff_ffff
}

pub fn date_text(date: OffsetDateTime) -> String {
    date.to_offset(time::UtcOffset::UTC)
        .format(&Rfc3339)
        .unwrap_or_else(|_| date.unix_timestamp().to_string())
}

pub fn date_only_text(date: Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

pub fn time_text(time: Time) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        time.hour(),
        time.minute(),
        time.second()
    )
}

pub fn number_text(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if n == 0.0 {
        return "0".into();
    }
    format!("{n}")
}

pub fn to_text(value: &Value) -> Result<String, ArcadeError> {
    Ok(match value {
        Value::Null => String::new(),
        Value::Boolean(b) => b.to_string(),
        Value::Number(n) => number_text(*n),
        Value::Text(s) => s.to_string(),
        Value::Date(date) => date_text(*date),
        Value::DateOnly(date) => date_only_text(*date),
        Value::Time(time) => time_text(*time),
        Value::Array(_) | Value::Dictionary(_) | Value::Feature(_) | Value::Geometry(_) => {
            serde_json::to_string(&value_to_json_text(value, 0, &mut Allowance::default())?)
                .map_err(|e| ArcadeError::new(e.to_string()))?
        }
        Value::Function(declaration) => format!("function {}", declaration.name.written),
        Value::Builtin(name) => format!("function {name}"),
        Value::FeatureSet(_) | Value::Datastore => {
            return Err(ArcadeError::new(format!(
                "a {} has no text",
                value.type_name()
            )));
        }
    })
}

fn value_to_json_text(
    value: &Value,
    depth: usize,
    allowance: &mut Allowance,
) -> Result<Json, ArcadeError> {
    if depth > MAX_NESTING {
        return Err(too_deep());
    }
    allowance.spend(JSON_VALUE_BYTES)?;
    let item_json =
        |item: &Value, allowance: &mut Allowance| value_to_json_text(item, depth + 1, allowance);
    match value {
        // esri's executor writes whole numbers in JSON text without a fraction, as JavaScript does
        Value::Number(n) if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 => {
            Ok(Json::from(*n as i64))
        }
        Value::Array(items) => {
            let items = lock(items).clone();
            Ok(Json::Array(
                items
                    .iter()
                    .map(|item| item_json(item, allowance))
                    .collect::<Result<_, _>>()?,
            ))
        }
        Value::Dictionary(dictionary) => {
            let entries = lock(dictionary).entries().to_vec();
            json_object(&entries, allowance, item_json)
        }
        Value::Feature(feature) => Ok(serde_json::json!({
            "attributes": json_object(&feature.attributes, allowance, item_json)?,
        })),
        Value::Geometry(geometry) => {
            crate::functions::geometry::esri_json_within(geometry, allowance)
        }
        other => json_at(other, depth, allowance),
    }
}

pub fn to_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Boolean(b) => f64::from(u8::from(*b)),
        Value::Number(n) => *n,
        Value::Text(s) => text_to_number(s),
        Value::Date(date) => (date.unix_timestamp_nanos() / 1_000_000) as f64,
        _ => f64::NAN,
    }
}

pub fn text_to_number(text: &str) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u64::from_str_radix(hex, 16)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    match trimmed {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if trimmed
            .chars()
            .any(|c| c.is_alphabetic() && c != 'e' && c != 'E') =>
        {
            f64::NAN
        }
        _ => trimmed.parse().unwrap_or(f64::NAN),
    }
}

pub fn to_boolean(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Boolean(b) => *b,
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::Text(s) => s.eq_ignore_ascii_case("true"),
        _ => true,
    }
}

pub fn strictly_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Boolean(x), Value::Boolean(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::Text(x), Value::Text(y)) => x == y,
        (Value::Date(x), Value::Date(y)) => x == y,
        (Value::DateOnly(x), Value::DateOnly(y)) => x == y,
        (Value::Time(x), Value::Time(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => Arc::ptr_eq(x, y),
        (Value::Dictionary(x), Value::Dictionary(y)) => Arc::ptr_eq(x, y),
        (Value::Feature(x), Value::Feature(y)) => Arc::ptr_eq(x, y),
        (Value::Geometry(x), Value::Geometry(y)) => Arc::ptr_eq(x, y),
        (Value::FeatureSet(x), Value::FeatureSet(y)) => Arc::ptr_eq(x, y),
        (Value::Datastore, Value::Datastore) => true,
        (Value::Function(x), Value::Function(y)) => Arc::ptr_eq(x, y),
        (Value::Builtin(x), Value::Builtin(y)) => x.eq_ignore_ascii_case(y),
        _ => false,
    }
}

pub fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Text(x), Value::Text(y)) => Some(x.cmp(y)),
        (Value::Date(x), Value::Date(y)) => Some(x.cmp(y)),
        (Value::DateOnly(x), Value::DateOnly(y)) => Some(x.cmp(y)),
        (Value::Time(x), Value::Time(y)) => Some(x.cmp(y)),
        _ => to_number(a).partial_cmp(&to_number(b)),
    }
}

pub fn field_value(field: Option<&FieldDef>, json: &Json) -> Value {
    match (field.map(|f| &f.field_type), json) {
        (Some(FieldType::Date), Json::String(text)) => ptolemy_core::schema::parse_date(text)
            .map(Value::Date)
            .unwrap_or_else(|| Value::text(text.as_str())),
        _ => Value::from_json(json),
    }
}
