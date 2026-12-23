// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

use crate::ArcadeError;
use crate::value::{Geometry, Value, keys_match, lock};

#[derive(Debug, Clone)]
pub enum Calculation {
    Field(Value),
    Attributes {
        attributes: Vec<(String, Value)>,
        geometry: Option<Arc<Geometry>>,
    },
    Refused(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Constraint {
    Passed,
    Refused(Option<String>),
}

// ArcGIS allows these keys only on rules excluded from application evaluation
const EXCLUDED_KEYS: &[&str] = &["edit", "calculationRequired", "validationRequired"];

fn scalar(value: &Value) -> bool {
    matches!(
        value,
        Value::Null
            | Value::Number(_)
            | Value::Text(_)
            | Value::Date(_)
            | Value::DateOnly(_)
            | Value::Time(_)
    )
}

fn dictionary_entries(value: &Value) -> Option<Vec<(String, Value)>> {
    match value {
        Value::Dictionary(dictionary) => Some(lock(dictionary).entries().to_vec()),
        _ => None,
    }
}

fn error_message(entries: &[(String, Value)]) -> Result<Option<String>, ArcadeError> {
    match entries.iter().find(|(k, _)| keys_match(k, "errorMessage")) {
        Some((_, Value::Text(message))) => Ok(Some(message.to_string())),
        Some((_, other)) => Err(ArcadeError::new(format!(
            "errorMessage must be text, not a {}",
            other.type_name()
        ))),
        None => Ok(None),
    }
}

fn refuse_excluded_keys(entries: &[(String, Value)]) -> Result<(), ArcadeError> {
    match entries
        .iter()
        .find(|(k, _)| EXCLUDED_KEYS.iter().any(|excluded| keys_match(k, excluded)))
    {
        Some((key, _)) => Err(ArcadeError::new(format!(
            "the rule returns '{key}', which Ptolemy does not apply"
        ))),
        None => Ok(()),
    }
}

pub fn calculation(value: Value) -> Result<Calculation, ArcadeError> {
    if scalar(&value) {
        return Ok(Calculation::Field(value));
    }
    let Some(entries) = dictionary_entries(&value) else {
        return Err(ArcadeError::new(format!(
            "a calculation rule cannot return a {}",
            value.type_name()
        )));
    };
    refuse_excluded_keys(&entries)?;
    if let Some(message) = error_message(&entries)? {
        return Ok(Calculation::Refused(message));
    }
    let result = match entries.as_slice() {
        [(key, result)] if keys_match(key, "result") => result,
        _ => {
            let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
            return Err(ArcadeError::new(format!(
                "a calculation rule's dictionary needs only 'result', not {keys:?}"
            )));
        }
    };
    if scalar(result) {
        return Ok(Calculation::Field(result.clone()));
    }
    let Some(parts) = dictionary_entries(result) else {
        return Err(ArcadeError::new(format!(
            "'result' cannot be a {}",
            result.type_name()
        )));
    };
    let mut attributes = Vec::new();
    let mut geometry = None;
    for (key, part) in parts {
        if keys_match(&key, "attributes") {
            attributes = dictionary_entries(&part).ok_or_else(|| {
                ArcadeError::new(format!(
                    "'attributes' must be a dictionary, not a {}",
                    part.type_name()
                ))
            })?;
        } else if keys_match(&key, "geometry") {
            geometry = match part {
                Value::Geometry(shape) => Some(shape),
                Value::Null => None,
                other => {
                    return Err(ArcadeError::new(format!(
                        "'geometry' must be a geometry, not a {}",
                        other.type_name()
                    )));
                }
            };
        } else {
            return Err(ArcadeError::new(format!(
                "'result' takes 'attributes' and 'geometry', not '{key}'"
            )));
        }
    }
    Ok(Calculation::Attributes {
        attributes,
        geometry,
    })
}

pub fn constraint(value: Value) -> Result<Constraint, ArcadeError> {
    match value {
        Value::Boolean(true) => Ok(Constraint::Passed),
        Value::Boolean(false) => Ok(Constraint::Refused(None)),
        other => {
            let Some(entries) = dictionary_entries(&other) else {
                return Err(ArcadeError::new(format!(
                    "a constraint rule returns a Boolean, not a {}",
                    other.type_name()
                )));
            };
            refuse_excluded_keys(&entries)?;
            match error_message(&entries)? {
                Some(message) => Ok(Constraint::Refused(Some(message))),
                None => Err(ArcadeError::new(
                    "a constraint rule's dictionary needs 'errorMessage'",
                )),
            }
        }
    }
}
