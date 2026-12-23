// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

pub mod column;
pub mod order_by;
pub mod where_clause;

use ptolemy_core::schema::{FieldType, parse_date, text_of};
use serde_json::{Value, json};
use uuid::Uuid;

/// Text as a refusal quotes it, cut short: a parameter may carry kilobytes, and a
/// refusal that repeats all of it is a refusal nobody can read.
pub fn shown(text: &str) -> String {
    const LIMIT: usize = 40;
    if text.chars().count() <= LIMIT {
        return text.to_string();
    }
    let head: String = text.chars().take(LIMIT).collect();
    format!("{head}...")
}

/// How a declared field's value is read out of a feature's properties.
///
/// The mapping loses information in three places, and each loss is what the
/// declared Esri type forces:
///   - a boolean becomes the string `"true"` or `"false"`; Esri has no boolean
///     field type, and an integer 0/1 would read as a number to a client
///   - an array or an object becomes its JSON text; Esri has no nested value
///   - a float is a double, so an integer-valued float comes back as a double
///
/// A field with no ptolemy schema behind it is a string, whatever its values look
/// like: nothing declared a type, and guessing one from a sample would make the
/// layer's schema depend on which rows exist.
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Oid,
    /// The feature's own uuid, served as a guid in braces and upper case, which
    /// is the shape Esri writes a global id in. Backed by the `id` column of the
    /// read rather than by a property, so a comparison against it runs on that
    /// column and a literal is normalised to the uuid's canonical text first:
    /// see `column::Column`.
    GlobalId,
    Text,
    Integer,
    Double,
    BooleanText,
    JsonText,
    Date,
}

impl Kind {
    pub fn esri(self) -> &'static str {
        match self {
            Kind::Oid => "esriFieldTypeOID",
            Kind::GlobalId => "esriFieldTypeGlobalID",
            Kind::Integer => "esriFieldTypeInteger",
            Kind::Double => "esriFieldTypeDouble",
            Kind::Date => "esriFieldTypeDate",
            Kind::Text | Kind::BooleanText | Kind::JsonText => "esriFieldTypeString",
        }
    }

    pub fn of(field_type: &FieldType) -> Kind {
        match field_type {
            FieldType::String => Kind::Text,
            FieldType::Integer => Kind::Integer,
            FieldType::Float => Kind::Double,
            FieldType::Boolean => Kind::BooleanText,
            FieldType::Array | FieldType::Object => Kind::JsonText,
            FieldType::Date => Kind::Date,
        }
    }
}

pub struct Field {
    pub name: String,
    pub alias: String,
    pub kind: Kind,
}

impl Field {
    /// `editable` is the layer's answer, not the field's: an editable layer
    /// declares every field but the two ids editable, and neither id ever is,
    /// because they are the keys a client holds the feature by.
    pub fn declaration(&self, editable: bool) -> Value {
        let identity = matches!(self.kind, Kind::Oid | Kind::GlobalId);
        let mut out = json!({
            "name": self.name,
            "type": self.kind.esri(),
            "alias": self.alias,
            "nullable": !identity,
            "editable": editable && !identity,
            "domain": Value::Null,
            "defaultValue": Value::Null,
        });
        if self.kind.esri() == "esriFieldTypeString" {
            out["length"] = json!(2048);
        }
        out
    }

    /// The field's value for one feature, as the declared type.
    pub fn value(&self, properties: &Value) -> Value {
        let held = properties.get(&self.name);
        match (self.kind, held) {
            (_, None) | (_, Some(Value::Null)) => Value::Null,
            (Kind::Oid, Some(v)) => v.clone(),
            (Kind::Integer, Some(v)) => match v {
                Value::Number(_) => v.clone(),
                Value::String(s) => s.parse::<i64>().map(Value::from).unwrap_or(Value::Null),
                _ => Value::Null,
            },
            (Kind::Double, Some(v)) => match v {
                Value::Number(_) => v.clone(),
                Value::String(s) => s.parse::<f64>().map(Value::from).unwrap_or(Value::Null),
                _ => Value::Null,
            },
            (Kind::BooleanText, Some(Value::Bool(b))) => Value::from(b.to_string()),
            (Kind::Text, Some(Value::String(s))) => Value::from(s.clone()),
            (Kind::Date, Some(Value::String(s))) => match parse_date(s) {
                Some(date) => Value::from((date.unix_timestamp_nanos() / 1_000_000) as i64),
                None => Value::from(s.clone()),
            },
            // a value that is not what the declared type expects still has to
            // come out as that type, so it comes out as its JSON text
            (_, Some(v)) => Value::from(text_of(v)),
        }
    }
}

/// A filter's bind value, so a filter is SQL plus a bind rather than
/// interpolated request data. Every value a `where` clause compares against is
/// one of these: see `where_clause`.
#[derive(Debug, PartialEq)]
pub enum Bind {
    Ids(Vec<i64>),
    Number(f64),
    /// `None` is a `NULL` a client wrote, which every comparison answers unknown.
    Text(Option<String>),
    Numbers(Vec<f64>),
    Texts(Vec<Option<String>>),
    /// Feature ids, which no client sends: see `oids_by_feature` in the ArcGIS facade.
    Uuids(Vec<Uuid>),
    Wkb(Vec<u8>),
    JsonValues(Vec<Value>),
}

/// The branch as `$1` and then each filter's value in the order the filters were
/// built, which is the order they numbered their placeholders in.
pub fn bound<'q>(
    sql: &'q str,
    branch_id: Uuid,
    binds: &[Bind],
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(branch_id);
    for bind in binds {
        query = match bind {
            Bind::Ids(ids) => query.bind(ids.clone()),
            Bind::Number(v) => query.bind(*v),
            Bind::Text(v) => query.bind(v.clone()),
            Bind::Numbers(v) => query.bind(v.clone()),
            Bind::Texts(v) => query.bind(v.clone()),
            Bind::Uuids(v) => query.bind(v.clone()),
            Bind::Wkb(v) => query.bind(v.clone()),
            Bind::JsonValues(v) => query.bind(v.clone()),
        };
    }
    query
}
