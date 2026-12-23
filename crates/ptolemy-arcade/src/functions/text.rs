// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::ops::Range;

use time::{OffsetDateTime, UtcOffset};
use uuid::Builder;

use super::{Context, Outcome, wrong_arguments};
use crate::ArcadeError;
use crate::memory::{LimitedText, TEXT_BYTES};
use crate::value::{Value, lock, number_text, to_boolean, to_number, to_text};

pub fn call(name: &str, arguments: &[Value], context: &mut Context) -> Outcome {
    let result = match (name, arguments) {
        ("concatenate", [Value::Array(items), rest @ ..]) if rest.len() <= 2 => {
            let items = lock(items).clone();
            concatenate_array(&items, rest.first(), rest.get(1))
        }
        ("concatenate", [Value::Array(_), ..]) => {
            return wrong_arguments("Concatenate", "an array, a separator and a format");
        }
        ("concatenate", values) => concatenate_values(values),
        ("count", [Value::Text(text)]) => Ok(Value::Number(text.chars().count() as f64)),
        ("count", _) => return wrong_arguments("Count", "one text"),
        ("find", [search, target]) => find(search, target, None),
        ("find", [search, target, start]) => find(search, target, Some(start)),
        ("find", _) => return wrong_arguments("Find", "a search text, a text and a start"),
        ("fromcharcode", [_, ..]) => from_char_code(arguments),
        ("fromcharcode", _) => return wrong_arguments("FromCharCode", "at least one code"),
        ("fromcodepoint", [_, ..]) => from_code_point(arguments),
        ("fromcodepoint", _) => return wrong_arguments("FromCodePoint", "at least one code point"),
        ("guid", []) => guid(None),
        ("guid", [format]) => guid(Some(format)),
        ("guid", _) => return wrong_arguments("Guid", "at most a format"),
        ("left", [text, count]) => left(text, count),
        ("left", _) => return wrong_arguments("Left", "a text and a count"),
        ("lower", [text]) => to_text(text).map(|text| Value::text(text.to_lowercase())),
        ("lower", _) => return wrong_arguments("Lower", "one text"),
        ("mid", [text, start]) => mid(text, start, None),
        ("mid", [text, start, count]) => mid(text, start, Some(count)),
        ("mid", _) => return wrong_arguments("Mid", "a text, a start and a count"),
        ("proper", [text]) => proper(text, None),
        ("proper", [text, apply_to]) => proper(text, Some(apply_to)),
        ("proper", _) => return wrong_arguments("Proper", "a text and 'everyword' or 'firstword'"),
        ("replace", [text, search, replacement]) => replace(text, search, replacement, None),
        ("replace", [text, search, replacement, all]) => {
            replace(text, search, replacement, Some(all))
        }
        ("replace", _) => {
            return wrong_arguments(
                "Replace",
                "a text, a search text, a replacement and an all-occurrences flag",
            );
        }
        ("right", [text, count]) => right(text, count),
        ("right", _) => return wrong_arguments("Right", "a text and a count"),
        ("split", [text, separator, rest @ ..]) if rest.len() <= 2 => {
            split(text, separator, rest.first(), rest.get(1), context)
        }
        ("split", _) => {
            return wrong_arguments(
                "Split",
                "a text, a separator, a limit and a remove-empty flag",
            );
        }
        ("standardizeguid", [text, format]) => standardize_guid(text, format),
        ("standardizeguid", _) => return wrong_arguments("StandardizeGuid", "a GUID and a format"),
        ("text", [value]) => formatted_text(value, None).map(Value::text),
        ("text", [value, format]) => formatted_text(value, Some(format)).map(Value::text),
        ("text", _) => return wrong_arguments("Text", "a value and a format"),
        ("tocharcode", [text]) => to_char_code(text, None),
        ("tocharcode", [text, index]) => to_char_code(text, Some(index)),
        ("tocharcode", _) => return wrong_arguments("ToCharCode", "a text and an index"),
        ("tocodepoint", [text]) => to_code_point(text, None),
        ("tocodepoint", [text, position]) => to_code_point(text, Some(position)),
        ("tocodepoint", _) => return wrong_arguments("ToCodePoint", "a text and a position"),
        ("tohex", [value]) => to_hex(value),
        ("tohex", _) => return wrong_arguments("ToHex", "one number"),
        ("trim", [text]) => to_text(text).map(|text| Value::text(text.trim())),
        ("trim", _) => return wrong_arguments("Trim", "one text"),
        ("upper", [text]) => to_text(text).map(|text| Value::text(text.to_uppercase())),
        ("upper", _) => return wrong_arguments("Upper", "one text"),
        ("urlencode", [value]) => url_encode(value).map(Value::text),
        ("urlencode", _) => return wrong_arguments("UrlEncode", "one text or dictionary"),
        _ => return None,
    };
    Some(result)
}

fn optional_text(value: Option<&Value>) -> Result<String, ArcadeError> {
    Ok(value.map(to_text).transpose()?.unwrap_or_default())
}

fn number_argument(function: &str, value: &Value) -> Result<f64, ArcadeError> {
    let number = to_number(value);
    if number.is_nan() {
        return Err(ArcadeError::new(format!(
            "{function} takes a number, not '{}'",
            to_text(value)?
        )));
    }
    Ok(number)
}

fn concatenate_array(
    items: &[Value],
    separator: Option<&Value>,
    format: Option<&Value>,
) -> Result<Value, ArcadeError> {
    let separator = optional_text(separator)?;
    let mut joined = LimitedText::default();
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            joined.push(&separator)?;
        }
        joined.push(&formatted_text(item, format)?)?;
    }
    Ok(Value::text(joined.into_text()))
}

fn concatenate_values(values: &[Value]) -> Result<Value, ArcadeError> {
    let mut joined = LimitedText::default();
    for value in values {
        joined.push(&to_text(value)?)?;
    }
    Ok(Value::text(joined.into_text()))
}

fn find(search: &Value, target: &Value, start: Option<&Value>) -> Result<Value, ArcadeError> {
    let search = to_text(search)?;
    let target = to_text(target)?;
    let start = match start {
        Some(start) => number_argument("Find", start)?.max(0.0) as usize,
        None => 0,
    };
    let offset = target
        .char_indices()
        .nth(start)
        .map_or(target.len(), |(offset, _)| offset);
    let position = match target[offset..].find(&search) {
        Some(found) => target[..offset + found].chars().count() as f64,
        None => -1.0,
    };
    Ok(Value::Number(position))
}

fn from_char_code(codes: &[Value]) -> Result<Value, ArcadeError> {
    let units = codes
        .iter()
        .map(|code| {
            let unit = to_number(code).trunc();
            if !(0.0..=65535.0).contains(&unit) {
                return Err(ArcadeError::new(format!(
                    "FromCharCode takes codes from 0 to 65535, not {}",
                    number_text(unit)
                )));
            }
            Ok(unit as u16)
        })
        .collect::<Result<Vec<_>, _>>()?;
    String::from_utf16(&units)
        .map(Value::text)
        .map_err(|_| ArcadeError::new("FromCharCode got half of a surrogate pair"))
}

fn from_code_point(codes: &[Value]) -> Result<Value, ArcadeError> {
    codes
        .iter()
        .map(|code| {
            let point = to_number(code).trunc();
            (0.0..=1_114_111.0)
                .contains(&point)
                .then(|| char::from_u32(point as u32))
                .flatten()
                .ok_or_else(|| {
                    ArcadeError::new(format!(
                        "FromCodePoint takes Unicode characters, not {}",
                        number_text(point)
                    ))
                })
        })
        .collect::<Result<String, _>>()
        .map(Value::text)
}

fn normalized_option(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect()
}

fn guid_in_format(function: &str, hyphenated: &str, format: &Value) -> Result<String, ArcadeError> {
    let format = to_text(format)?;
    Ok(match normalized_option(&format).as_str() {
        "digits" => hyphenated.replace('-', ""),
        "digitshyphen" => hyphenated.to_string(),
        "digitshyphenbraces" => format!("{{{hyphenated}}}"),
        "digitshyphenparentheses" => format!("({hyphenated})"),
        _ => {
            return Err(ArcadeError::new(format!(
                "{function} takes digits, digits-hyphen, digits-hyphen-braces or \
                 digits-hyphen-parentheses, not '{format}'"
            )));
        }
    })
}

fn guid(format: Option<&Value>) -> Result<Value, ArcadeError> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| ArcadeError::new(format!("Guid: {e}")))?;
    let hyphenated = Builder::from_random_bytes(bytes)
        .into_uuid()
        .hyphenated()
        .to_string();
    let text = match format {
        Some(format) => guid_in_format("Guid", &hyphenated, format)?,
        None => format!("{{{hyphenated}}}"),
    };
    Ok(Value::text(text))
}

fn hyphenated_guid(text: &str) -> Option<String> {
    let text = text.strip_prefix(['{', '(']).unwrap_or(text);
    let mut rest = text.strip_suffix(['}', ')']).unwrap_or(text);
    let mut groups = Vec::new();
    for (index, length) in [8, 4, 4, 4, 12].into_iter().enumerate() {
        let group = rest.get(..length)?;
        if !group.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        groups.push(group);
        rest = &rest[length..];
        if index < 4 {
            rest = rest.strip_prefix('-').unwrap_or(rest);
        }
    }
    rest.is_empty().then(|| groups.join("-"))
}

fn standardize_guid(text: &Value, format: &Value) -> Result<Value, ArcadeError> {
    let Some(hyphenated) = hyphenated_guid(&to_text(text)?) else {
        return Ok(Value::text(""));
    };
    guid_in_format("StandardizeGuid", &hyphenated, format).map(Value::text)
}

fn left(text: &Value, count: &Value) -> Result<Value, ArcadeError> {
    let count = number_argument("Left", count)?.max(0.0) as usize;
    Ok(Value::text(
        to_text(text)?.chars().take(count).collect::<String>(),
    ))
}

fn right(text: &Value, count: &Value) -> Result<Value, ArcadeError> {
    let count = number_argument("Right", count)?.max(0.0) as usize;
    let text = to_text(text)?;
    let skipped = text.chars().count().saturating_sub(count);
    Ok(Value::text(text.chars().skip(skipped).collect::<String>()))
}

fn mid(text: &Value, start: &Value, count: Option<&Value>) -> Result<Value, ArcadeError> {
    let start = number_argument("Mid", start)?.max(0.0) as usize;
    let count = match count {
        Some(count) => number_argument("Mid", count)?.max(0.0) as usize,
        None => usize::MAX,
    };
    let characters = to_text(text)?;
    Ok(Value::text(
        characters
            .chars()
            .skip(start)
            .take(count)
            .collect::<String>(),
    ))
}

fn proper(text: &Value, apply_to: Option<&Value>) -> Result<Value, ArcadeError> {
    let every_word = match apply_to {
        None => true,
        Some(apply_to) => {
            let apply_to = to_text(apply_to)?;
            match normalized_option(&apply_to).as_str() {
                "everyword" => true,
                "firstword" => false,
                _ => {
                    return Err(ArcadeError::new(format!(
                        "Proper takes 'everyword' or 'firstword', not '{apply_to}'"
                    )));
                }
            }
        }
    };
    let mut capitalize_next = true;
    let mut output = String::new();
    for c in to_text(text)?.chars() {
        let has_case = !c.to_uppercase().eq(c.to_lowercase());
        if c.is_whitespace() {
            capitalize_next |= every_word;
            output.push(c);
        } else if !has_case {
            output.push(c);
        } else if capitalize_next {
            output.extend(c.to_uppercase());
            capitalize_next = false;
        } else {
            output.extend(c.to_lowercase());
        }
    }
    Ok(Value::text(output))
}

fn replace(
    text: &Value,
    search: &Value,
    replacement: &Value,
    all: Option<&Value>,
) -> Result<Value, ArcadeError> {
    let text = to_text(text)?;
    let search = to_text(search)?;
    let replacement = to_text(replacement)?;
    let all = all.is_none_or(to_boolean);
    let replaced = if !all {
        text.replacen(&search, &replacement, 1)
    } else if search.is_empty() {
        text
    } else {
        let mut replaced = LimitedText::default();
        for (index, piece) in text.split(&search).enumerate() {
            if index > 0 {
                replaced.push(&replacement)?;
            }
            replaced.push(piece)?;
        }
        replaced.into_text()
    };
    Ok(Value::text(replaced))
}

fn split(
    text: &Value,
    separator: &Value,
    limit: Option<&Value>,
    remove_empty: Option<&Value>,
    context: &mut Context,
) -> Result<Value, ArcadeError> {
    let text = to_text(text)?;
    let separator = to_text(separator)?;
    let limit = match limit {
        Some(limit) => number_argument("Split", limit)?,
        None => -1.0,
    };
    let limit = if limit < 0.0 {
        usize::MAX
    } else {
        limit as usize
    };
    let remove_empty = remove_empty.is_some_and(to_boolean);
    let pieces = if separator.is_empty() {
        text.chars().count()
    } else {
        text.matches(&separator).count() + 1
    };
    context
        .memory
        .charge(pieces.min(limit).saturating_mul(TEXT_BYTES))?;
    if separator.is_empty() {
        return Ok(Value::array(
            text.chars()
                .take(limit)
                .map(|character| Value::text(character.to_string()))
                .collect(),
        ));
    }
    Ok(Value::array(
        text.split(&separator)
            .filter(|piece| !(remove_empty && piece.is_empty()))
            .take(limit)
            .map(Value::text)
            .collect(),
    ))
}

fn utf16_position(
    function: &str,
    text: &Value,
    index: Option<&Value>,
) -> Result<Option<(Vec<u16>, usize)>, ArcadeError> {
    let units: Vec<u16> = to_text(text)?.encode_utf16().collect();
    if units.is_empty() && index.is_none() {
        return Ok(None);
    }
    let position = match index {
        Some(index) => to_number(index).trunc(),
        None => 0.0,
    };
    if !(0.0..units.len() as f64).contains(&position) {
        return Err(ArcadeError::new(format!(
            "{function}: index {} is outside the text",
            number_text(position)
        )));
    }
    Ok(Some((units, position as usize)))
}

fn to_char_code(text: &Value, index: Option<&Value>) -> Result<Value, ArcadeError> {
    Ok(match utf16_position("ToCharCode", text, index)? {
        Some((units, position)) => Value::Number(f64::from(units[position])),
        None => Value::Null,
    })
}

fn to_code_point(text: &Value, position: Option<&Value>) -> Result<Value, ArcadeError> {
    let Some((units, position)) = utf16_position("ToCodePoint", text, position)? else {
        return Ok(Value::Null);
    };
    let point = match char::decode_utf16(units[position..].iter().copied()).next() {
        Some(Ok(c)) => u32::from(c),
        _ => u32::from(units[position]),
    };
    Ok(Value::Number(f64::from(point)))
}

fn to_hex(value: &Value) -> Result<Value, ArcadeError> {
    let number = to_number(value);
    if number.fract() != 0.0 || number.abs() >= u64::MAX as f64 {
        return Err(ArcadeError::new(format!(
            "ToHex takes an integer, not {}",
            number_text(number)
        )));
    }
    let sign = if number < 0.0 { "-" } else { "" };
    Ok(Value::text(format!("{sign}{:x}", number.abs() as u64)))
}

fn encode_uri_component(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn url_encode(value: &Value) -> Result<String, ArcadeError> {
    let Value::Dictionary(dictionary) = value else {
        return Ok(encode_uri_component(&to_text(value)?));
    };
    let mut entries = lock(dictionary).entries().to_vec();
    entries.sort_by(|(a, _), (b, _)| a.cmp(b));
    let mut encoded = LimitedText::default();
    for (index, (key, value)) in entries.iter().enumerate() {
        if index > 0 {
            encoded.push("&")?;
        }
        encoded.push(&encode_uri_component(key))?;
        encoded.push("=")?;
        encoded.push(&encode_uri_component(&to_text(value)?))?;
    }
    Ok(encoded.into_text())
}

fn formatted_text(value: &Value, format: Option<&Value>) -> Result<String, ArcadeError> {
    let pattern = optional_text(format)?;
    if pattern.is_empty() {
        return to_text(value);
    }
    match value {
        Value::Number(number) => format_number(*number, &pattern),
        Value::Date(date) => format_date(date.to_offset(UtcOffset::UTC), &pattern),
        Value::DateOnly(date) => format_date(date.midnight().assume_utc(), &pattern),
        Value::Time(time) => format_date(OffsetDateTime::UNIX_EPOCH.replace_time(*time), &pattern),
        other => to_text(other),
    }
}

fn format_number(number: f64, pattern: &str) -> Result<String, ArcadeError> {
    if !number.is_finite() {
        return Ok(number_text(number));
    }
    let pattern = pattern.replace(['‰', '¤'], "");
    let (positive, negative) = match pattern.split_once(';') {
        Some((positive, rest)) => (
            positive,
            rest.split_once(';').map_or(rest, |(first, _)| first),
        ),
        None => (pattern.as_str(), ""),
    };
    let section = match (number < 0.0, negative) {
        (false, _) => positive.to_string(),
        (true, "") => format!("-{positive}"),
        (true, negative) => negative.to_string(),
    };
    if section.contains('E') {
        return Err(ArcadeError::new(format!(
            "Text does not support exponents, in '{pattern}'"
        )));
    }
    let Some(expression) = number_expression(positive) else {
        return Err(ArcadeError::new(format!(
            "Text found no # or 0 digits in '{pattern}'"
        )));
    };
    let scaled = if section.contains('%') {
        number * 100.0
    } else {
        number
    };
    let digits = format_digits(scaled.abs(), &positive[expression]);
    Ok(match number_expression(&section) {
        Some(place) => format!(
            "{}{digits}{}",
            &section[..place.start],
            &section[place.end..]
        ),
        None => section,
    })
}

fn number_expression(text: &str) -> Option<Range<usize>> {
    // esri's digit pattern is the regular expression [#0,]*[#0](?:\.0*#*)?
    let bytes = text.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        let run = bytes[start..]
            .iter()
            .take_while(|b| matches!(b, b'#' | b'0' | b','))
            .count();
        if let Some(last_digit) = bytes[start..start + run]
            .iter()
            .rposition(|b| matches!(b, b'#' | b'0'))
        {
            let mut end = start + last_digit + 1;
            if bytes.get(end) == Some(&b'.') {
                end += 1;
                end += bytes[end..].iter().take_while(|b| **b == b'0').count();
                end += bytes[end..].iter().take_while(|b| **b == b'#').count();
            }
            return Some(start..end);
        }
        start += run.max(1);
    }
    None
}

fn format_digits(magnitude: f64, expression: &str) -> String {
    let (integer_pattern, fraction_pattern) =
        expression.split_once('.').unwrap_or((expression, ""));
    let minimum_fraction = fraction_pattern.rfind('0').map_or(0, |zero| zero + 1);
    let (mut integer, mut fraction) = rounded_digits(magnitude, fraction_pattern.len());
    while fraction.len() < minimum_fraction {
        fraction.push('0');
    }
    let integer_digits = integer_pattern.replace(',', "");
    if let Some(first_zero) = integer_digits.find('0') {
        let minimum_integer = integer_digits.len() - first_zero;
        integer = format!("{integer:0>minimum_integer$}");
        if !integer_digits.contains('#') {
            integer = integer.split_off(integer.len() - minimum_integer);
        }
    }
    let grouped = grouped_digits(&integer, integer_pattern);
    if fraction.is_empty() {
        grouped
    } else {
        format!("{grouped}.{fraction}")
    }
}

fn rounded_digits(magnitude: f64, places: usize) -> (String, String) {
    let text = magnitude.to_string();
    let (integer, fraction) = text.split_once('.').unwrap_or((&text, ""));
    if fraction.len() <= places {
        return (integer.to_string(), fraction.to_string());
    }
    let mut digits: Vec<u8> = integer
        .bytes()
        .chain(fraction.bytes().take(places))
        .collect();
    if fraction.as_bytes()[places] >= b'5' {
        let carried = digits.iter().rev().take_while(|d| **d == b'9').count();
        let length = digits.len();
        digits[length - carried..].fill(b'0');
        match length.checked_sub(carried + 1) {
            Some(position) => digits[position] += 1,
            None => digits.insert(0, b'1'),
        }
    }
    let mut fraction = digits.split_off(digits.len() - places);
    while fraction.last() == Some(&b'0') {
        fraction.pop();
    }
    let text = |digits: Vec<u8>| digits.into_iter().map(char::from).collect();
    (text(digits), text(fraction))
}

fn grouped_digits(integer: &str, integer_pattern: &str) -> String {
    let Some(last_comma) = integer_pattern.rfind(',') else {
        return integer.to_string();
    };
    let primary = integer_pattern.len() - last_comma - 1;
    let secondary = integer_pattern[..last_comma]
        .rfind(',')
        .map(|comma| last_comma - comma - 1)
        .filter(|size| *size > 0)
        .unwrap_or(primary);
    let mut groups = Vec::new();
    let mut end = integer.len();
    let mut size = primary;
    while end > 0 {
        let start = end.saturating_sub(size);
        groups.push(&integer[start..end]);
        end = start;
        size = secondary;
    }
    groups.reverse();
    groups.join(",")
}

#[derive(Clone, Copy)]
enum DateField {
    Year,
    TwoDigitYear,
    Quarter,
    MonthName,
    MonthAbbreviation,
    MonthPadded,
    Month,
    DayOfYear,
    DayPadded,
    Day,
    WeekdayName,
    WeekdayAbbreviation,
    Weekday,
    HourPadded,
    Hour,
    CivilianHourPadded,
    CivilianHour,
    MinutePadded,
    Minute,
    SecondPadded,
    Second,
    Millisecond,
    Meridiem,
    UnixSeconds,
    UnixMilliseconds,
    OffsetNarrow,
    Offset,
    OffsetCompact,
    ZoneAbbreviation,
    ZoneName,
}

const DATE_TOKENS: &[(&str, DateField)] = &[
    ("YYYY", DateField::Year),
    ("YY", DateField::TwoDigitYear),
    ("Y", DateField::Year),
    ("Q", DateField::Quarter),
    ("MMMM", DateField::MonthName),
    ("MMM", DateField::MonthAbbreviation),
    ("MM", DateField::MonthPadded),
    ("M", DateField::Month),
    ("DDD", DateField::DayOfYear),
    ("DD", DateField::DayPadded),
    ("D", DateField::Day),
    ("dddd", DateField::WeekdayName),
    ("ddd", DateField::WeekdayAbbreviation),
    ("d", DateField::Weekday),
    ("HH", DateField::HourPadded),
    ("H", DateField::Hour),
    ("hh", DateField::CivilianHourPadded),
    ("h", DateField::CivilianHour),
    ("mm", DateField::MinutePadded),
    ("m", DateField::Minute),
    ("ss", DateField::SecondPadded),
    ("s", DateField::Second),
    ("SSS", DateField::Millisecond),
    ("A", DateField::Meridiem),
    ("a", DateField::Meridiem),
    ("X", DateField::UnixSeconds),
    ("x", DateField::UnixMilliseconds),
    ("ZZZZZ", DateField::ZoneName),
    ("ZZZZ", DateField::ZoneAbbreviation),
    ("ZZZ", DateField::OffsetCompact),
    ("ZZ", DateField::Offset),
    ("Z", DateField::OffsetNarrow),
];

fn date_field(moment: OffsetDateTime, field: DateField) -> String {
    let civilian_hour = match moment.hour() % 12 {
        0 => 12,
        hour => hour,
    };
    match field {
        DateField::Year => format!("{:04}", moment.year()),
        DateField::TwoDigitYear => format!("{:02}", moment.year().rem_euclid(100)),
        DateField::Quarter => ((u8::from(moment.month()) - 1) / 3 + 1).to_string(),
        DateField::MonthName => moment.month().to_string(),
        DateField::MonthAbbreviation => moment.month().to_string()[..3].to_string(),
        DateField::MonthPadded => format!("{:02}", u8::from(moment.month())),
        DateField::Month => u8::from(moment.month()).to_string(),
        DateField::DayOfYear => moment.ordinal().to_string(),
        DateField::DayPadded => format!("{:02}", moment.day()),
        DateField::Day => moment.day().to_string(),
        DateField::WeekdayName => moment.weekday().to_string(),
        DateField::WeekdayAbbreviation => moment.weekday().to_string()[..3].to_string(),
        DateField::Weekday => moment.weekday().number_from_monday().to_string(),
        DateField::HourPadded => format!("{:02}", moment.hour()),
        DateField::Hour => moment.hour().to_string(),
        DateField::CivilianHourPadded => format!("{civilian_hour:02}"),
        DateField::CivilianHour => civilian_hour.to_string(),
        DateField::MinutePadded => format!("{:02}", moment.minute()),
        DateField::Minute => moment.minute().to_string(),
        DateField::SecondPadded => format!("{:02}", moment.second()),
        DateField::Second => moment.second().to_string(),
        DateField::Millisecond => format!("{:03}", moment.millisecond()),
        DateField::Meridiem => if moment.hour() < 12 { "AM" } else { "PM" }.to_string(),
        DateField::UnixSeconds => moment.unix_timestamp().to_string(),
        DateField::UnixMilliseconds => moment
            .unix_timestamp_nanos()
            .div_euclid(1_000_000)
            .to_string(),
        DateField::OffsetNarrow => "+0".to_string(),
        DateField::Offset => "+00:00".to_string(),
        DateField::OffsetCompact => "+0000".to_string(),
        DateField::ZoneAbbreviation => "UTC".to_string(),
        DateField::ZoneName => "Coordinated Universal Time".to_string(),
    }
}

fn format_date(moment: OffsetDateTime, pattern: &str) -> Result<String, ArcadeError> {
    let mut output = LimitedText::default();
    let mut rest = pattern;
    while let Some(first) = rest.chars().next() {
        let after_first = &rest[first.len_utf8()..];
        let bracketed_end = match first {
            '[' => after_first
                .find(['[', ']'])
                .filter(|end| after_first.as_bytes()[*end] == b']'),
            _ => None,
        };
        if let Some(end) = bracketed_end {
            output.push(&after_first[..end])?;
            rest = &after_first[end + 1..];
            continue;
        }
        match DATE_TOKENS
            .iter()
            .find(|(token, _)| rest.starts_with(token))
        {
            Some((token, field)) => {
                output.push(&date_field(moment, *field))?;
                rest = &rest[token.len()..];
            }
            None => {
                output.push(&rest[..first.len_utf8()])?;
                rest = after_first;
            }
        }
    }
    Ok(output.into_text())
}
