// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use super::{Context, Outcome, wrong_arguments};
use crate::ArcadeError;
use crate::value::{ArrayRef, Value, lock, number_text, strictly_equal, to_number};

pub fn call(name: &str, arguments: &[Value], _context: &Context) -> Outcome {
    Some(match (name, arguments) {
        ("array", [] | [Value::Null]) => Ok(Value::array(Vec::new())),
        ("array", [Value::Array(items)] | [Value::Array(items), Value::Boolean(false)]) => {
            Ok(Value::array(lock(items).clone()))
        }
        ("array", [items @ Value::Array(_), Value::Boolean(true)]) => {
            deep_copy(items, &mut Vec::new())
        }
        ("array", [Value::Array(_), _]) => {
            return wrong_arguments("Array", "an Array and an optional Boolean");
        }
        ("array", [length, fill @ ..]) if fill.len() <= 1 => {
            let fill = fill.first().unwrap_or(&Value::Null);
            count_argument("Array", length).map(|length| Value::array(vec![fill.clone(); length]))
        }
        ("array", _) => {
            return wrong_arguments(
                "Array",
                "a length and an optional value, or an Array and an optional Boolean",
            );
        }
        ("back", [Value::Array(items)]) => lock(items)
            .last()
            .cloned()
            .ok_or_else(|| ArcadeError::new("Back of an empty Array")),
        ("back", _) => return wrong_arguments("Back", "one Array"),
        ("count", [Value::Array(items)]) => Ok(Value::Number(lock(items).len() as f64)),
        ("count", [Value::Null]) => Ok(Value::Number(0.0)),
        ("count", _) => return wrong_arguments("Count", "one Array, Dictionary or Text"),
        ("distinct", [Value::Array(items)]) => Ok(distinct(&lock(items))),
        ("distinct", values) => Ok(distinct(values)),
        ("erase", [Value::Array(items), index]) => erase(items, index),
        ("erase", _) => return wrong_arguments("Erase", "an Array and an index"),
        ("first", [Value::Array(items)]) => Ok(lock(items).first().cloned().unwrap_or(Value::Null)),
        ("first", [Value::Null]) => Ok(Value::Null),
        ("first", _) => return wrong_arguments("First", "one Array"),
        ("front", [Value::Array(items)]) => lock(items)
            .first()
            .cloned()
            .ok_or_else(|| ArcadeError::new("Front of an empty Array")),
        ("front", _) => return wrong_arguments("Front", "one Array"),
        ("includes", [Value::Array(items), wanted]) => Ok(Value::Boolean(
            lock(items).iter().any(|item| strictly_equal(item, wanted)),
        )),
        ("includes", _) => return wrong_arguments("Includes", "an Array and a value"),
        ("indexof", [Value::Array(items), wanted]) => Ok(Value::Number(
            lock(items)
                .iter()
                .position(|item| strictly_equal(item, wanted))
                .map_or(-1.0, |position| position as f64),
        )),
        ("indexof", _) => return wrong_arguments("IndexOf", "an Array and a value"),
        ("insert", [Value::Array(items), index, value]) => insert(items, index, value),
        ("insert", _) => return wrong_arguments("Insert", "an Array, an index and a value"),
        ("pop", [Value::Array(items)]) => lock(items)
            .pop()
            .ok_or_else(|| ArcadeError::new("Pop of an empty Array")),
        ("pop", _) => return wrong_arguments("Pop", "one Array"),
        ("push", [Value::Array(items), value]) => {
            let mut items = lock(items);
            items.push(value.clone());
            Ok(Value::Number(items.len() as f64))
        }
        ("push", _) => return wrong_arguments("Push", "an Array and a value"),
        ("resize", [Value::Array(items), size, fill @ ..]) if fill.len() <= 1 => {
            let fill = fill.first().unwrap_or(&Value::Null);
            count_argument("Resize", size).map(|size| {
                lock(items).resize(size, fill.clone());
                Value::Null
            })
        }
        ("resize", _) => {
            return wrong_arguments("Resize", "an Array, a size and an optional value");
        }
        ("reverse", [Value::Array(items)]) => {
            Ok(Value::array(lock(items).iter().rev().cloned().collect()))
        }
        ("reverse", _) => return wrong_arguments("Reverse", "one Array"),
        ("slice", [Value::Array(items), bounds @ ..]) if bounds.len() <= 2 => slice(items, bounds),
        ("slice", _) => {
            return wrong_arguments("Slice", "an Array and optional start and end indices");
        }
        ("splice", values) => Ok(splice(values)),
        ("top", [Value::Array(items), count]) => count_argument("Top", count)
            .map(|count| Value::array(lock(items).iter().take(count).cloned().collect())),
        ("top", _) => return wrong_arguments("Top", "an Array and a number of items"),
        _ => return None,
    })
}

pub(super) fn deep_copy(value: &Value, enclosing: &mut Vec<Value>) -> Result<Value, ArcadeError> {
    if !matches!(value, Value::Array(_) | Value::Dictionary(_)) {
        return Ok(value.clone());
    }
    if enclosing.iter().any(|open| strictly_equal(open, value)) {
        return Err(ArcadeError::new(format!(
            "a deep copy cannot include an {} that contains itself",
            value.type_name()
        )));
    }
    enclosing.push(value.clone());
    let copy = match value {
        Value::Array(items) => {
            let items = lock(items).clone();
            let copied = items
                .iter()
                .map(|item| deep_copy(item, enclosing))
                .collect::<Result<_, _>>()?;
            Value::array(copied)
        }
        Value::Dictionary(dictionary) => {
            let entries = lock(dictionary).entries().to_vec();
            let copied = entries
                .into_iter()
                .map(|(key, item)| Ok((key, deep_copy(&item, enclosing)?)))
                .collect::<Result<_, ArcadeError>>()?;
            Value::dictionary(copied)
        }
        other => other.clone(),
    };
    enclosing.pop();
    Ok(copy)
}

pub(super) fn element_index(index: i64, length: usize) -> Option<usize> {
    let length = length as i64;
    let resolved = if index < 0 { length + index } else { index };
    (0..length).contains(&resolved).then_some(resolved as usize)
}

fn whole_number(name: &str, value: &Value) -> Result<i64, ArcadeError> {
    let number = to_number(value);
    // NaN and infinity have a NaN fractional part, so they fail this check too
    if number.fract() != 0.0 {
        return Err(ArcadeError::new(format!(
            "{name} takes a whole number, not {}",
            number_text(number)
        )));
    }
    Ok(number as i64)
}

fn count_argument(name: &str, value: &Value) -> Result<usize, ArcadeError> {
    let count = whole_number(name, value)?;
    usize::try_from(count)
        .map_err(|_| ArcadeError::new(format!("{name} takes a count of 0 or more, not {count}")))
}

fn distinct(values: &[Value]) -> Value {
    let mut unique: Vec<Value> = Vec::new();
    for value in values {
        let seen = unique.iter().any(|kept| strictly_equal(kept, value));
        if !value.is_null() && !seen {
            unique.push(value.clone());
        }
    }
    Value::array(unique)
}

fn erase(items: &ArrayRef, index: &Value) -> Result<Value, ArcadeError> {
    let index = whole_number("Erase", index)?;
    let mut items = lock(items);
    let position = element_index(index, items.len())
        .ok_or_else(|| ArcadeError::new(format!("Erase index {index} is outside the Array")))?;
    items.remove(position);
    Ok(Value::Null)
}

fn insert(items: &ArrayRef, index: &Value, value: &Value) -> Result<Value, ArcadeError> {
    let index = whole_number("Insert", index)?;
    let mut items = lock(items);
    let length = items.len() as i64;
    let position = if index < 0 { length + index } else { index };
    if !(0..=length).contains(&position) {
        return Err(ArcadeError::new(format!(
            "Insert index {index} is outside the Array"
        )));
    }
    items.insert(position as usize, value.clone());
    Ok(Value::Null)
}

fn slice_bound(bound: i64, length: usize) -> usize {
    let length = length as i64;
    let resolved = if bound < 0 { length + bound } else { bound };
    resolved.clamp(0, length) as usize
}

fn slice(items: &ArrayRef, bounds: &[Value]) -> Result<Value, ArcadeError> {
    let items = lock(items).clone();
    let start = match bounds.first() {
        Some(start) => slice_bound(whole_number("Slice", start)?, items.len()),
        None => 0,
    };
    let end = match bounds.get(1) {
        Some(end) => slice_bound(whole_number("Slice", end)?, items.len()),
        None => items.len(),
    };
    Ok(Value::array(items[start..end.max(start)].to_vec()))
}

fn splice(values: &[Value]) -> Value {
    let mut joined = Vec::new();
    for value in values {
        match value {
            Value::Array(items) => joined.extend(lock(items).iter().cloned()),
            other => joined.push(other.clone()),
        }
    }
    Value::array(joined)
}
