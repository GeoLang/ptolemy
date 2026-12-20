// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

use serde_json::Value as Json;

use super::array::{deep_copy, element_index};
use super::{Context, Outcome, wrong_arguments};
use crate::ArcadeError;
use crate::value::{DictionaryRef, Feature, Value, lock};

pub fn call(name: &str, arguments: &[Value], _context: &Context) -> Outcome {
    Some(match (name, arguments) {
        ("count", [Value::Dictionary(dictionary)]) => {
            Ok(Value::Number(lock(dictionary).entries().len() as f64))
        }
        ("count", _) => return wrong_arguments("Count", "one Dictionary"),
        ("defaultvalue", [value, default]) => Ok(if is_empty(value) {
            default.clone()
        } else {
            value.clone()
        }),
        ("defaultvalue", [container, path, default]) => {
            value_at_path("DefaultValue", container, path).map(|found| {
                if is_empty(&found) {
                    default.clone()
                } else {
                    found
                }
            })
        }
        ("defaultvalue", _) => {
            return wrong_arguments(
                "DefaultValue",
                "a value and a default, or a container, a key or path, and a default",
            );
        }
        ("dictionary", arguments) => dictionary(arguments),
        ("erase", [Value::Dictionary(dictionary), Value::Text(key)]) => {
            lock(dictionary).remove(key);
            Ok(Value::Null)
        }
        ("erase", _) => return wrong_arguments("Erase", "a Dictionary and a Text key"),
        ("fromjson", [Value::Text(text)]) => {
            parse_json("FromJSON", text).map(|json| Value::from_json(&json))
        }
        ("fromjson", _) => return wrong_arguments("FromJSON", "one Text"),
        ("getkeys", [Value::Dictionary(dictionary)]) => Ok(Value::array(
            sorted_entries(dictionary)
                .into_iter()
                .map(|(key, _)| Value::Text(key))
                .collect(),
        )),
        ("getvalues", [Value::Dictionary(dictionary)]) => Ok(Value::array(
            sorted_entries(dictionary)
                .into_iter()
                .map(|(_, value)| value)
                .collect(),
        )),
        ("getkeys" | "getvalues", [Value::Null]) => Ok(Value::array(Vec::new())),
        ("getkeys", _) => return wrong_arguments("GetKeys", "one Dictionary"),
        ("getvalues", _) => return wrong_arguments("GetValues", "one Dictionary"),
        ("haskey", [Value::Dictionary(dictionary), Value::Text(key)]) => {
            Ok(Value::Boolean(lock(dictionary).get(key).is_some()))
        }
        ("haskey", [Value::Feature(feature), Value::Text(key)]) => feature
            .attribute(key)
            .map(|found| Value::Boolean(found.is_some())),
        ("haskey", _) => {
            return wrong_arguments("HasKey", "a Dictionary or a Feature, and a Text key");
        }
        ("hasvalue", [container, path]) => {
            value_at_path("HasValue", container, path).map(|found| Value::Boolean(!found.is_null()))
        }
        ("hasvalue", _) => return wrong_arguments("HasValue", "a container and a key or path"),
        ("insert", [Value::Dictionary(dictionary), Value::Text(key), value]) => {
            lock(dictionary).set(key, value.clone());
            Ok(Value::Null)
        }
        ("insert", _) => {
            return wrong_arguments("Insert", "a Dictionary, a Text key and a value");
        }
        _ => return None,
    })
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Text(text) => text.is_empty(),
        _ => false,
    }
}

fn value_at_path(name: &str, container: &Value, path: &Value) -> Result<Value, ArcadeError> {
    let is_container = matches!(
        container,
        Value::Null | Value::Array(_) | Value::Dictionary(_) | Value::Feature(_)
    );
    if !is_container {
        return Err(ArcadeError::new(format!(
            "{name} takes an Array, a Dictionary or a Feature, not a {}",
            container.type_name()
        )));
    }
    let keys = match path {
        Value::Array(keys) => lock(keys).clone(),
        key => vec![key.clone()],
    };
    let mut current = container.clone();
    for key in &keys {
        current = member(&current, key)?;
    }
    Ok(current)
}

fn member(container: &Value, key: &Value) -> Result<Value, ArcadeError> {
    let found = match (container, key) {
        (Value::Dictionary(dictionary), Value::Text(key)) => lock(dictionary).get(key).cloned(),
        (Value::Feature(feature), Value::Text(key)) => feature.attribute(key)?,
        (Value::Array(items), Value::Number(index)) if index.fract() == 0.0 => {
            let items = lock(items);
            element_index(*index as i64, items.len()).map(|position| items[position].clone())
        }
        (Value::Text(text), Value::Number(index)) if index.fract() == 0.0 => {
            let characters: Vec<char> = text.chars().collect();
            element_index(*index as i64, characters.len())
                .map(|position| Value::Text(characters[position].to_string()))
        }
        _ => None,
    };
    Ok(found.unwrap_or(Value::Null))
}

fn dictionary(arguments: &[Value]) -> Result<Value, ArcadeError> {
    match arguments {
        [] | [Value::Null] => Ok(Value::dictionary(Vec::new())),
        [Value::Text(text)] => match parse_json("Dictionary", text)? {
            object @ Json::Object(_) => Ok(Value::from_json(&object)),
            _ => Err(ArcadeError::new("Dictionary takes JSON text of an object")),
        },
        [Value::Dictionary(dictionary)]
        | [Value::Dictionary(dictionary), Value::Boolean(false)] => {
            Ok(Value::dictionary(lock(dictionary).entries().to_vec()))
        }
        [dictionary @ Value::Dictionary(_), Value::Boolean(true)] => {
            deep_copy(dictionary, &mut Vec::new())
        }
        [Value::Feature(feature)] => feature_dictionary(feature),
        pairs => key_value_pairs(pairs),
    }
}

fn feature_dictionary(feature: &Feature) -> Result<Value, ArcadeError> {
    let mut attributes = Vec::with_capacity(feature.attributes.len());
    for (key, value) in &feature.attributes {
        // Feature::attribute raises when another attribute name differs from this one only in case
        feature.attribute(key)?;
        attributes.push((key.clone(), value.clone()));
    }
    let geometry = match &feature.geometry {
        Some(geometry) => Value::Geometry(Arc::new(geometry.clone())),
        None => Value::Null,
    };
    Ok(Value::dictionary(vec![
        ("geometry".to_string(), geometry),
        ("attributes".to_string(), Value::dictionary(attributes)),
    ]))
}

fn key_value_pairs(pairs: &[Value]) -> Result<Value, ArcadeError> {
    let wrong = || {
        ArcadeError::new(
            "Dictionary takes no arguments, JSON text, a Dictionary to copy, a Feature, \
             or pairs of a Text key and a value",
        )
    };
    let (pairs, unpaired) = pairs.as_chunks::<2>();
    if !unpaired.is_empty() {
        return Err(wrong());
    }
    let mut entries = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let [Value::Text(key), value] = pair else {
            return Err(wrong());
        };
        entries.push((key.clone(), value.clone()));
    }
    Ok(Value::dictionary(entries))
}

fn parse_json(name: &str, text: &str) -> Result<Json, ArcadeError> {
    serde_json::from_str(text)
        .map_err(|error| ArcadeError::new(format!("{name} takes JSON text: {error}")))
}

fn sorted_entries(dictionary: &DictionaryRef) -> Vec<(String, Value)> {
    let mut entries = lock(dictionary).entries().to_vec();
    entries.sort_by_key(|(key, _)| key.to_lowercase());
    entries
}
