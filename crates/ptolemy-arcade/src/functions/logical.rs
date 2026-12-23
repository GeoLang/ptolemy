// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use super::{Context, Outcome, wrong_arguments};
use crate::ArcadeError;
use crate::value::{Value, lock, strictly_equal};

pub fn call(name: &str, arguments: &[Value], _context: &mut Context) -> Outcome {
    match name {
        "boolean" => {
            let [value] = arguments else {
                return wrong_arguments(name, "one value");
            };
            let converted = match value {
                Value::Boolean(boolean) => *boolean,
                Value::Text(text) => text.to_lowercase() == "true",
                Value::Number(number) => *number != 0.0 && !number.is_nan(),
                _ => false,
            };
            Some(Ok(Value::Boolean(converted)))
        }
        "equals" => {
            let [first, second] = arguments else {
                return wrong_arguments(name, "two values");
            };
            Some(Ok(Value::Boolean(strictly_equal(first, second))))
        }
        "isempty" => is_empty(arguments),
        "isnan" => {
            let [value] = arguments else {
                return wrong_arguments(name, "one value");
            };
            Some(Ok(Value::Boolean(
                matches!(value, Value::Number(number) if number.is_nan()),
            )))
        }
        "typeof" => {
            let [value] = arguments else {
                return wrong_arguments(name, "one value");
            };
            match value.type_name() {
                "Geometry" => Some(Err(ArcadeError::new(
                    "TypeOf does not recognise the geometry type",
                ))),
                _ if value.is_null() => Some(Ok(Value::text(""))),
                type_name => Some(Ok(Value::text(type_name))),
            }
        }
        _ => None,
    }
}

fn is_empty(arguments: &[Value]) -> Outcome {
    let (value, check_containers) = match arguments {
        [value] => (value, false),
        [value, Value::Boolean(check_containers)] => (value, *check_containers),
        _ => return wrong_arguments("isempty", "a value and an optional Boolean"),
    };
    let empty = match value {
        Value::Null => true,
        Value::Text(text) => text.is_empty(),
        Value::Array(items) => check_containers && lock(items).is_empty(),
        Value::Dictionary(dictionary) => check_containers && lock(dictionary).entries().is_empty(),
        Value::Feature(feature) => {
            check_containers
                && feature.attributes.is_empty()
                && feature
                    .class
                    .as_ref()
                    .is_none_or(|class| class.fields.is_empty())
                && feature.geometry.is_none()
        }
        _ => false,
    };
    Some(Ok(Value::Boolean(empty)))
}
