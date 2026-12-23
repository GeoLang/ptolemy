// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

use ptolemy_core::GeometryType;
use ptolemy_core::schema::{Domain, DomainConstraint, DomainFieldType, FieldType, Subtype};

use super::{Context, Outcome, wrong_arguments};
use crate::ArcadeError;
use crate::value::{Feature, FeatureClass, Geometry, Value, keys_match, lock, parse_json, to_text};

pub fn call(name: &str, arguments: &[Value], context: &mut Context) -> Outcome {
    Some(match name {
        "expects" => match arguments.first() {
            Some(_) => Ok(Value::Null),
            None => return wrong_arguments("Expects", "a Feature and field names"),
        },
        "feature" => construct(arguments, context),
        "domain" => match arguments {
            [Value::Feature(feature), Value::Text(field)] => domain(feature, field, None),
            _ => return wrong_arguments("Domain", "a Feature and a field name"),
        },
        "domainname" => domain_name(arguments),
        "domaincode" => domain_code(arguments),
        "schema" => match arguments {
            [Value::Feature(feature)] => schema(feature),
            _ => return wrong_arguments("Schema", "a Feature"),
        },
        "subtypecode" => match arguments {
            [Value::Feature(feature)] => subtype_code(feature).map(|code| match code {
                Some(code) => Value::Number(f64::from(code)),
                None => Value::Null,
            }),
            _ => return wrong_arguments("SubtypeCode", "a Feature"),
        },
        "subtypename" => match arguments {
            [Value::Feature(feature)] => {
                feature_subtype(feature, None).map(|subtype| match subtype {
                    Some(subtype) => Value::text(subtype.name.as_str()),
                    None => Value::Null,
                })
            }
            _ => return wrong_arguments("SubtypeName", "a Feature"),
        },
        "subtypes" => match arguments {
            [Value::Feature(feature)] => Ok(subtypes(feature)),
            _ => return wrong_arguments("Subtypes", "a Feature"),
        },
        _ => return None,
    })
}

fn class(feature: &Feature) -> Result<&FeatureClass, ArcadeError> {
    feature
        .class
        .as_deref()
        .ok_or_else(|| ArcadeError::new("the feature belongs to no dataset"))
}

fn subtype_code(feature: &Feature) -> Result<Option<i32>, ArcadeError> {
    let Some(subtypes) = &class(feature)?.subtypes else {
        return Ok(None);
    };
    Ok(match feature.attribute(&subtypes.field)? {
        Some(Value::Number(code)) if code.fract() == 0.0 => Some(code as i32),
        Some(Value::Text(text)) => text.trim().parse().ok(),
        _ => None,
    })
}

fn feature_subtype<'a>(
    feature: &'a Feature,
    requested: Option<&Value>,
) -> Result<Option<&'a Subtype>, ArcadeError> {
    let Some(subtypes) = &class(feature)?.subtypes else {
        return Ok(None);
    };
    let code = match requested {
        Some(Value::Number(code)) => Some(*code),
        Some(Value::Text(name)) => {
            return Ok(subtypes
                .subtypes
                .iter()
                .find(|subtype| keys_match(&subtype.name, name)));
        }
        Some(other) => {
            return Err(ArcadeError::new(format!(
                "a subtype is a code or a name, not a {}",
                other.type_name()
            )));
        }
        None => subtype_code(feature)?.map(f64::from),
    };
    Ok(code.and_then(|code| {
        subtypes
            .subtypes
            .iter()
            .find(|subtype| f64::from(subtype.code) == code)
    }))
}

fn field_domain<'a>(
    feature: &'a Feature,
    field_name: &str,
    subtype: Option<&Value>,
) -> Result<Option<&'a Domain>, ArcadeError> {
    let class = class(feature)?;
    let assigned = feature_subtype(feature, subtype)?.and_then(|subtype| {
        subtype
            .domain_assignments
            .iter()
            .find(|(field, _)| keys_match(field, field_name))
            .map(|(_, id)| *id)
    });
    if let Some(id) = assigned {
        return Ok(class.domains.iter().find(|domain| domain.id == id));
    }
    let named = feature
        .field(field_name)
        .and_then(|field| field.domain.as_deref());
    Ok(named.and_then(|name| class.domains.iter().find(|domain| domain.name == name)))
}

pub(super) fn domain(
    feature: &Feature,
    field: &str,
    subtype: Option<&Value>,
) -> Result<Value, ArcadeError> {
    Ok(match field_domain(feature, field, subtype)? {
        Some(domain) => domain_dictionary(domain),
        None => Value::Null,
    })
}

fn esri_domain_type(field_type: DomainFieldType) -> &'static str {
    match field_type {
        DomainFieldType::String => "esriFieldTypeString",
        DomainFieldType::Integer => "esriFieldTypeInteger",
        DomainFieldType::Float => "esriFieldTypeDouble",
        DomainFieldType::Date => "esriFieldTypeDate",
    }
}

fn esri_field_type(field_type: &FieldType) -> &'static str {
    match field_type {
        FieldType::Integer => "esriFieldTypeInteger",
        FieldType::Float => "esriFieldTypeDouble",
        FieldType::Date => "esriFieldTypeDate",
        FieldType::String | FieldType::Boolean | FieldType::Array | FieldType::Object => {
            "esriFieldTypeString"
        }
    }
}

fn domain_dictionary(domain: &Domain) -> Value {
    let (kind, bounds) = match &domain.constraint {
        DomainConstraint::Coded(values) => {
            let coded = values
                .iter()
                .map(|coded| {
                    Value::dictionary(vec![
                        ("name".to_string(), Value::text(coded.name.as_str())),
                        ("code".to_string(), Value::from_json(&coded.code)),
                    ])
                })
                .collect();
            (
                "codedValue",
                vec![("codedValues".to_string(), Value::array(coded))],
            )
        }
        DomainConstraint::Range { min, max } => (
            "range",
            vec![
                ("min".to_string(), Value::Number(*min)),
                ("max".to_string(), Value::Number(*max)),
            ],
        ),
        DomainConstraint::DateRange { min, max } => (
            "range",
            vec![
                ("min".to_string(), Value::Date(*min)),
                ("max".to_string(), Value::Date(*max)),
            ],
        ),
    };
    let mut entries = vec![
        ("type".to_string(), Value::text(kind)),
        ("name".to_string(), Value::text(domain.name.as_str())),
        (
            "dataType".to_string(),
            Value::text(esri_domain_type(domain.field_type)),
        ),
    ];
    entries.extend(bounds);
    Value::dictionary(entries)
}

fn code_matches(code: &serde_json::Value, value: &Value) -> bool {
    match (code, value) {
        (serde_json::Value::Number(code), Value::Number(n)) => code.as_f64() == Some(*n),
        (serde_json::Value::Number(code), Value::Text(text)) => {
            text.trim().parse::<f64>().ok() == code.as_f64()
        }
        (serde_json::Value::String(code), value) => to_text(value).is_ok_and(|text| text == *code),
        _ => false,
    }
}

struct DomainLookup<'a> {
    feature: &'a Feature,
    field: &'a str,
    given: Option<&'a Value>,
    subtype: Option<&'a Value>,
}

fn domain_lookup<'a>(
    function: &str,
    arguments: &'a [Value],
) -> Result<DomainLookup<'a>, ArcadeError> {
    match arguments {
        [Value::Feature(feature), Value::Text(field), rest @ ..] if rest.len() <= 2 => {
            Ok(DomainLookup {
                feature,
                field,
                given: rest.first(),
                subtype: rest.get(1),
            })
        }
        _ => Err(ArcadeError::new(format!(
            "{function} takes a Feature, a field name, and an optional value and subtype"
        ))),
    }
}

fn coded_values<'a>(
    lookup: &DomainLookup<'a>,
) -> Result<&'a [ptolemy_core::schema::CodedValue], ArcadeError> {
    Ok(
        match field_domain(lookup.feature, lookup.field, lookup.subtype)? {
            Some(Domain {
                constraint: DomainConstraint::Coded(values),
                ..
            }) => values,
            _ => &[],
        },
    )
}

fn domain_name(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let lookup = domain_lookup("DomainName", arguments)?;
    let code = match lookup.given {
        Some(code) => code.clone(),
        None => lookup
            .feature
            .attribute(lookup.field)?
            .unwrap_or(Value::Null),
    };
    Ok(coded_values(&lookup)?
        .iter()
        .find(|coded| code_matches(&coded.code, &code))
        .map(|coded| Value::text(coded.name.as_str()))
        .unwrap_or(Value::Null))
}

fn domain_code(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let lookup = domain_lookup("DomainCode", arguments)?;
    let name = match lookup.given {
        Some(name) => to_text(name)?,
        None => to_text(
            &lookup
                .feature
                .attribute(lookup.field)?
                .unwrap_or(Value::Null),
        )?,
    };
    Ok(coded_values(&lookup)?
        .iter()
        .find(|coded| coded.name == name)
        .map(|coded| Value::from_json(&coded.code))
        .unwrap_or(Value::Null))
}

fn esri_geometry_type(geometry_type: GeometryType) -> &'static str {
    match geometry_type {
        GeometryType::Point => "esriGeometryPoint",
        GeometryType::MultiPoint => "esriGeometryMultipoint",
        GeometryType::LineString | GeometryType::MultiLineString => "esriGeometryPolyline",
        GeometryType::Polygon | GeometryType::MultiPolygon => "esriGeometryPolygon",
        GeometryType::GeometryCollection | GeometryType::Geometry => "esriGeometryNull",
    }
}

fn schema(feature: &Feature) -> Result<Value, ArcadeError> {
    let class = class(feature)?;
    let fields = class
        .fields
        .iter()
        .map(|field| {
            let domain = field
                .domain
                .as_deref()
                .and_then(|name| class.domains.iter().find(|domain| domain.name == name));
            Value::dictionary(vec![
                ("name".to_string(), Value::text(field.name.as_str())),
                (
                    "alias".to_string(),
                    Value::text(field.alias.as_deref().unwrap_or(&field.name)),
                ),
                (
                    "type".to_string(),
                    Value::text(esri_field_type(&field.field_type)),
                ),
                (
                    "domain".to_string(),
                    domain.map(domain_dictionary).unwrap_or(Value::Null),
                ),
                ("editable".to_string(), Value::Boolean(true)),
                ("nullable".to_string(), Value::Boolean(!field.required)),
            ])
        })
        .collect();
    Ok(Value::dictionary(vec![
        ("fields".to_string(), Value::array(fields)),
        (
            "geometryType".to_string(),
            Value::text(esri_geometry_type(class.geometry_type)),
        ),
        ("globalIdField".to_string(), Value::text("GlobalID")),
        ("objectIdField".to_string(), Value::text("")),
    ]))
}

fn subtypes(feature: &Feature) -> Value {
    let Some(subtypes) = feature
        .class
        .as_ref()
        .and_then(|class| class.subtypes.as_ref())
    else {
        return Value::Null;
    };
    let items = subtypes
        .subtypes
        .iter()
        .map(|subtype| {
            Value::dictionary(vec![
                ("name".to_string(), Value::text(subtype.name.as_str())),
                ("code".to_string(), Value::Number(f64::from(subtype.code))),
            ])
        })
        .collect();
    Value::dictionary(vec![
        (
            "subtypeField".to_string(),
            Value::text(subtypes.field.as_str()),
        ),
        ("subtypes".to_string(), Value::array(items)),
    ])
}

fn geometry_of(value: &Value) -> Result<Option<Geometry>, ArcadeError> {
    match value {
        Value::Null => Ok(None),
        Value::Geometry(geometry) => Ok(Some((**geometry).clone())),
        Value::Dictionary(_) => Ok(Some((*super::geometry::from_esri_value(value)?).clone())),
        other => Err(ArcadeError::new(format!(
            "a feature's geometry cannot be a {}",
            other.type_name()
        ))),
    }
}

fn attributes_of(value: &Value) -> Result<Vec<(String, Value)>, ArcadeError> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Dictionary(dictionary) => Ok(lock(dictionary).entries().to_vec()),
        other => Err(ArcadeError::new(format!(
            "a feature's attributes are a Dictionary, not a {}",
            other.type_name()
        ))),
    }
}

fn new_feature(geometry: &Value, attributes: Vec<(String, Value)>) -> Result<Value, ArcadeError> {
    Ok(Value::Feature(Arc::new(Feature {
        id: None,
        attributes,
        geometry: geometry_of(geometry)?,
        class: None,
    })))
}

fn from_dictionary(value: &Value) -> Result<Value, ArcadeError> {
    let Value::Dictionary(dictionary) = value else {
        return Err(ArcadeError::new("Feature takes a Dictionary"));
    };
    let (geometry, attributes) = {
        let dictionary = lock(dictionary);
        (
            dictionary.get("geometry").cloned().unwrap_or(Value::Null),
            dictionary.get("attributes").cloned().unwrap_or(Value::Null),
        )
    };
    new_feature(&geometry, attributes_of(&attributes)?)
}

fn construct(arguments: &[Value], context: &mut Context) -> Result<Value, ArcadeError> {
    match arguments {
        [Value::Feature(feature)] => Ok(Value::Feature(Arc::new(Feature::clone(feature)))),
        [Value::Text(json)] => {
            let parsed = parse_json("Feature", json, &mut context.memory)?;
            from_dictionary(&Value::from_json(&parsed))
        }
        [dictionary @ Value::Dictionary(_)] => from_dictionary(dictionary),
        [geometry] => new_feature(geometry, Vec::new()),
        [geometry, attributes @ (Value::Dictionary(_) | Value::Null)] => {
            new_feature(geometry, attributes_of(attributes)?)
        }
        [geometry, pairs @ ..] if pairs.len() % 2 == 0 => {
            let mut attributes = Vec::new();
            for pair in pairs.chunks(2) {
                let Value::Text(key) = &pair[0] else {
                    return Err(ArcadeError::new("Feature attribute names are text"));
                };
                attributes.push((key.to_string(), pair[1].clone()));
            }
            new_feature(geometry, attributes)
        }
        _ => Err(ArcadeError::new(
            "Feature takes a Feature, JSON text, a Dictionary, or a geometry with attributes",
        )),
    }
}
