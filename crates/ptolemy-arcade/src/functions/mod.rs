// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

pub mod array;
pub mod date;
pub mod dictionary;
pub mod feature;
pub mod feature_set;
pub mod geometry;
pub mod logical;
pub mod math;
pub mod text;

use time::OffsetDateTime;

use crate::ArcadeError;
use crate::memory::Memory;
use crate::value::Value;

pub struct Context {
    pub now: OffsetDateTime,
    pub memory: Memory,
}

pub type Outcome = Option<Result<Value, ArcadeError>>;

pub const LOGICAL: &[&str] = &[
    "boolean", "decode", "equals", "iif", "isempty", "isnan", "typeof", "when",
];

pub const MATH: &[&str] = &[
    "abs",
    "acos",
    "asin",
    "atan",
    "atan2",
    "average",
    "ceil",
    "constrain",
    "cos",
    "exp",
    "floor",
    "log",
    "max",
    "mean",
    "min",
    "number",
    "pow",
    "product",
    "random",
    "round",
    "sign",
    "sin",
    "sqrt",
    "stdev",
    "sum",
    "tan",
    "variance",
];

pub const TEXT: &[&str] = &[
    "concatenate",
    "find",
    "fromcharcode",
    "fromcodepoint",
    "guid",
    "left",
    "lower",
    "mid",
    "proper",
    "replace",
    "right",
    "split",
    "standardizeguid",
    "text",
    "tocharcode",
    "tocodepoint",
    "tohex",
    "trim",
    "upper",
    "urlencode",
];

pub const DATE: &[&str] = &[
    "date",
    "dateadd",
    "datediff",
    "dateonly",
    "day",
    "hour",
    "isomonth",
    "isoweek",
    "isoweekday",
    "isoyear",
    "millisecond",
    "minute",
    "month",
    "now",
    "second",
    "time",
    "timestamp",
    "today",
    "toutc",
    "week",
    "weekday",
    "year",
];

pub const ARRAY: &[&str] = &[
    "all", "any", "array", "back", "count", "distinct", "erase", "filter", "first", "front",
    "includes", "indexof", "insert", "map", "none", "pop", "push", "reduce", "resize", "reverse",
    "slice", "sort", "splice", "top",
];

pub const DICTIONARY: &[&str] = &[
    "defaultvalue",
    "dictionary",
    "fromjson",
    "getkeys",
    "getvalues",
    "haskey",
    "hasvalue",
];

pub const FEATURE: &[&str] = &[
    "domain",
    "domaincode",
    "domainname",
    "expects",
    "feature",
    "schema",
    "subtypecode",
    "subtypename",
    "subtypes",
];

pub const GEOMETRY: &[&str] = &[
    "angle",
    "area",
    "areageodetic",
    "bearing",
    "buffer",
    "buffergeodetic",
    "centroid",
    "clip",
    "contains",
    "convexhull",
    "crosses",
    "cut",
    "densify",
    "densifygeodetic",
    "difference",
    "disjoint",
    "distance",
    "distancegeodetic",
    "envelopeintersects",
    "extent",
    "generalize",
    "geometry",
    "intersection",
    "intersects",
    "isselfintersecting",
    "issimple",
    "length",
    "lengthgeodetic",
    "multiparttosinglepart",
    "multipoint",
    "overlaps",
    "point",
    "polygon",
    "polyline",
    "relate",
    "simplify",
    "symmetricdifference",
    "touches",
    "union",
    "within",
];

pub fn is_supported(name: &str) -> bool {
    [
        LOGICAL,
        MATH,
        TEXT,
        DATE,
        ARRAY,
        DICTIONARY,
        FEATURE,
        GEOMETRY,
        feature_set::FEATURE_SET,
    ]
    .iter()
    .any(|family| family.contains(&name))
}

pub fn call(name: &str, arguments: &[Value], context: &mut Context) -> Outcome {
    let first = arguments.first();
    match (name, first) {
        ("count", Some(Value::Text(_))) => return text::call(name, arguments, context),
        ("count" | "erase" | "insert", Some(Value::Dictionary(_))) => {
            return dictionary::call(name, arguments, context);
        }
        _ => {}
    }
    if LOGICAL.contains(&name) {
        logical::call(name, arguments, context)
    } else if MATH.contains(&name) {
        math::call(name, arguments, context)
    } else if TEXT.contains(&name) {
        text::call(name, arguments, context)
    } else if DATE.contains(&name) {
        date::call(name, arguments, context)
    } else if ARRAY.contains(&name) {
        array::call(name, arguments, context)
    } else if DICTIONARY.contains(&name) {
        dictionary::call(name, arguments, context)
    } else if FEATURE.contains(&name) {
        feature::call(name, arguments, context)
    } else {
        None
    }
}

pub fn takes(name: &str, expected: &str) -> ArcadeError {
    ArcadeError::new(format!("{name} takes {expected}"))
}

pub fn wrong_arguments(name: &str, expected: &str) -> Outcome {
    Some(Err(takes(name, expected)))
}
