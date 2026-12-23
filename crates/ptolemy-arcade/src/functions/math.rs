// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::ops::Range;

use super::{Context, Outcome, wrong_arguments};
use crate::ArcadeError;
use crate::value::{Value, lock, to_number};

pub fn call(name: &str, arguments: &[Value], _context: &mut Context) -> Outcome {
    if let Some(operation) = unary_operation(name) {
        let [value] = arguments else {
            return wrong_arguments(name, "one number");
        };
        return number_result(operation(number_argument(value)));
    }
    match name {
        "atan2" => {
            let [y, x] = arguments else {
                return wrong_arguments(name, "two numbers");
            };
            number_result(number_argument(y).atan2(number_argument(x)))
        }
        "pow" => {
            let [base, exponent] = arguments else {
                return wrong_arguments(name, "two numbers");
            };
            number_result(power(number_argument(base), number_argument(exponent)))
        }
        "log" => match arguments {
            [value] => number_result(logarithm(number_argument(value), std::f64::consts::E)),
            [value, base] => {
                number_result(logarithm(number_argument(value), number_argument(base)))
            }
            _ => wrong_arguments(name, "a number and an optional base"),
        },
        "ceil" | "floor" | "round" => rounded(name, arguments),
        "constrain" => constrain(arguments),
        "number" => number(arguments),
        "random" => {
            if !arguments.is_empty() {
                return wrong_arguments(name, "no arguments");
            }
            let bits = match getrandom::u64() {
                Ok(bits) => bits,
                Err(error) => {
                    return Some(Err(ArcadeError::new(format!("Random failed: {error}"))));
                }
            };
            // f64 has 53 significant bits, so the top 53 random bits spread evenly over [0, 1)
            number_result((bits >> 11) as f64 / (1u64 << 53) as f64)
        }
        "average" | "mean" | "max" | "min" | "product" | "stdev" | "sum" | "variance" => {
            number_result(statistic(name, &statistic_numbers(arguments)))
        }
        _ => None,
    }
}

fn number_result(number: f64) -> Outcome {
    Some(Ok(Value::Number(number)))
}

fn unary_operation(name: &str) -> Option<fn(f64) -> f64> {
    Some(match name {
        "abs" => f64::abs,
        "acos" => f64::acos,
        "asin" => f64::asin,
        "atan" => f64::atan,
        "cos" => f64::cos,
        "exp" => f64::exp,
        "sign" => sign,
        "sin" => f64::sin,
        "sqrt" => f64::sqrt,
        "tan" => f64::tan,
        _ => return None,
    })
}

fn number_argument(value: &Value) -> f64 {
    match value {
        Value::Date(_) | Value::DateOnly(_) | Value::Time(_) => f64::NAN,
        other => to_number(other),
    }
}

fn sign(value: f64) -> f64 {
    // f64::signum gives 1 for 0, where Esri keeps 0 and -0
    if value == 0.0 || value.is_nan() {
        value
    } else {
        value.signum()
    }
}

fn power(base: f64, exponent: f64) -> f64 {
    // javascript gives NaN for 1 ** NaN and for 1 ** Infinity, where powf gives 1
    if exponent.is_nan() || (base.abs() == 1.0 && exponent.is_infinite()) {
        f64::NAN
    } else {
        base.powf(exponent)
    }
}

fn logarithm(value: f64, base: f64) -> f64 {
    if value <= 0.0 || base <= 0.0 || base == 1.0 {
        return f64::NAN;
    }
    value.ln() / base.ln()
}

fn rounded(name: &str, arguments: &[Value]) -> Outcome {
    let operation: fn(f64) -> f64 = match name {
        "ceil" => f64::ceil,
        "floor" => f64::floor,
        _ => round_half_up,
    };
    match arguments {
        [value] => number_result(operation(number_argument(value))),
        [value, places] => {
            let places = number_argument(places);
            let places = if places.is_nan() { 0.0 } else { places };
            number_result(decimal_adjust(operation, number_argument(value), places))
        }
        _ => wrong_arguments(name, "a number and an optional number of places"),
    }
}

fn round_half_up(value: f64) -> f64 {
    let floor = value.floor();
    let rounded = if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    };
    rounded.copysign(value)
}

fn decimal_adjust(operation: fn(f64) -> f64, value: f64, places: f64) -> f64 {
    if places == 0.0 {
        return operation(value);
    }
    if value.is_nan() || places.fract() != 0.0 {
        return f64::NAN;
    }
    shift_decimal_point(operation(shift_decimal_point(value, places)), -places)
}

fn shift_decimal_point(value: f64, places: f64) -> f64 {
    // Esri shifts the shortest decimal text of the number, so Round(1.005, 2) gives 1.01
    let text = format!("{value:e}");
    let Some((digits, exponent)) = text.split_once('e') else {
        return f64::NAN;
    };
    let Ok(exponent) = exponent.parse::<f64>() else {
        return f64::NAN;
    };
    format!("{digits}e{}", exponent + places)
        .parse()
        .unwrap_or(f64::NAN)
}

fn constrain(arguments: &[Value]) -> Outcome {
    let [value, lower, upper] = arguments else {
        return wrong_arguments(
            "constrain",
            "a number or an array, a lower bound and an upper bound",
        );
    };
    let lower = number_argument(lower);
    let upper = number_argument(upper);
    let constrained = |value: &Value| {
        let number = number_argument(value);
        if number.is_nan() || lower.is_nan() || upper.is_nan() || lower > upper {
            return f64::NAN;
        }
        number.clamp(lower, upper)
    };
    match value {
        Value::Array(items) => {
            let numbers = lock(items)
                .iter()
                .map(|item| Value::Number(constrained(item)))
                .collect();
            Some(Ok(Value::array(numbers)))
        }
        other => number_result(constrained(other)),
    }
}

fn statistic_numbers(arguments: &[Value]) -> Vec<f64> {
    if let [Value::Array(items)] = arguments {
        return lock(items).iter().map(number_argument).collect();
    }
    arguments.iter().map(number_argument).collect()
}

fn statistic(name: &str, numbers: &[f64]) -> f64 {
    let sum = numbers.iter().fold(0.0, |total, number| total + number);
    let mean = sum / numbers.len() as f64;
    let variance = numbers
        .iter()
        .fold(0.0, |total, number| total + (mean - number).powi(2))
        / numbers.len() as f64;
    match name {
        "average" | "mean" => mean,
        "max" => numbers.iter().fold(f64::NEG_INFINITY, |largest, &number| {
            if largest.is_nan() || number.is_nan() {
                f64::NAN
            } else {
                largest.max(number)
            }
        }),
        "min" => numbers.iter().fold(f64::INFINITY, |smallest, &number| {
            if smallest.is_nan() || number.is_nan() {
                f64::NAN
            } else {
                smallest.min(number)
            }
        }),
        "product" => numbers.iter().product(),
        "stdev" => variance.sqrt(),
        "variance" => variance,
        _ => sum,
    }
}

fn number(arguments: &[Value]) -> Outcome {
    let expected = "a value and an optional Text pattern";
    let number = match arguments {
        [Value::Text(text), Value::Text(pattern)] if !text.is_empty() => {
            match parse_with_pattern(text, pattern) {
                Ok(number) => number,
                Err(error) => return Some(Err(error)),
            }
        }
        [Value::Text(text), _] if !text.is_empty() => return wrong_arguments("number", expected),
        [value] | [value, _] => match value {
            Value::DateOnly(date) => date.midnight().assume_utc().unix_timestamp() as f64 * 1000.0,
            Value::Time(time) => {
                f64::from(time.hour()) * 3_600_000.0
                    + f64::from(time.minute()) * 60_000.0
                    + f64::from(time.second()) * 1000.0
                    + f64::from(time.millisecond())
            }
            other => to_number(other),
        },
        _ => return wrong_arguments("number", expected),
    };
    number_result(number)
}

fn parse_with_pattern(text: &str, pattern: &str) -> Result<f64, ArcadeError> {
    let pattern = pattern.replace(['‰', '¤'], "");
    let percent = pattern.contains('%');
    let mut subpatterns = pattern.split(';');
    let positive = subpatterns.next().unwrap_or_default();
    let negative = match subpatterns.next() {
        Some(negative) => negative.to_string(),
        None => format!("-{positive}"),
    };
    let text: Vec<char> = text.chars().collect();
    if let Some(number) = match_subpattern(&text, positive, percent)? {
        return Ok(number);
    }
    if let Some(number) = match_subpattern(&text, &negative, percent)? {
        return Ok(-number);
    }
    Ok(f64::NAN)
}

fn match_subpattern(
    text: &[char],
    subpattern: &str,
    percent: bool,
) -> Result<Option<f64>, ArcadeError> {
    let pattern: Vec<char> = subpattern.chars().collect();
    let Some(expression) = find_number_expression(&pattern) else {
        return Ok(None);
    };
    let shape = NumberShape::new(&pattern[expression.clone()], percent)?;
    let prefix = &pattern[..expression.start];
    let suffix = &pattern[expression.end..];
    let Some(number_end) = text.len().checked_sub(prefix.len() + suffix.len()) else {
        return Ok(None);
    };
    let number_end = number_end + prefix.len();
    if !literal_matches(prefix, &text[..prefix.len()])
        || !literal_matches(suffix, &text[number_end..])
    {
        return Ok(None);
    }
    let number_text: String = text[prefix.len()..number_end].iter().collect();
    if !shape.matches(&number_text) {
        return Ok(None);
    }
    let number = if number_text.is_empty() {
        0.0
    } else {
        number_text.replace(',', "").parse().unwrap_or(f64::NAN)
    };
    Ok(Some(if percent { number * 0.01 } else { number }))
}

fn find_number_expression(pattern: &[char]) -> Option<Range<usize>> {
    let mut start = 0;
    while start < pattern.len() {
        let run = pattern[start..]
            .iter()
            .take_while(|character| matches!(character, '#' | '0' | ','))
            .count();
        let Some(last_digit) = pattern[start..start + run]
            .iter()
            .rposition(|character| matches!(character, '#' | '0'))
        else {
            start += run.max(1);
            continue;
        };
        let mut end = start + last_digit + 1;
        if last_digit + 1 == run && pattern.get(end) == Some(&'.') {
            end += 1;
            end += pattern[end..]
                .iter()
                .take_while(|character| **character == '0')
                .count();
            end += pattern[end..]
                .iter()
                .take_while(|character| **character == '#')
                .count();
        }
        return Some(start..end);
    }
    None
}

fn literal_matches(pattern: &[char], text: &[char]) -> bool {
    // Esri builds a javascript regex from the pattern, where '.' matches any character
    pattern
        .iter()
        .zip(text)
        .all(|(expected, found)| match expected {
            '.' => !matches!(found, '\n' | '\r' | '\u{2028}' | '\u{2029}'),
            ' ' | '\u{a0}' => found.is_whitespace() || *found == '\u{feff}',
            other => other == found,
        })
}

struct FractionDigits {
    fewest: usize,
    most: usize,
    required: bool,
}

struct NumberShape {
    integer_required: bool,
    fraction: Option<FractionDigits>,
    group_size: usize,
    leading_group_size: Option<usize>,
}

impl NumberShape {
    fn new(expression: &[char], percent: bool) -> Result<NumberShape, ArcadeError> {
        let expression: String = expression.iter().collect();
        let (integer, fraction) = match expression.split_once('.') {
            Some((integer, fraction)) => (integer, Some(fraction)),
            None if percent => (expression.as_str(), Some("###")),
            None => (expression.as_str(), None),
        };
        let groups: Vec<&str> = integer.split(',').collect();
        let (group_size, leading_group_size) = match groups.as_slice() {
            [_, .., leading, last] => (last.len(), Some(leading.len())),
            [_, last] => (last.len(), None),
            _ => (3, None),
        };
        if leading_group_size == Some(0) {
            return Err(ArcadeError::new(format!(
                "the Number pattern '{expression}' has an empty digit group"
            )));
        }
        let (integer_required, fraction) = match fraction {
            None => (true, None),
            Some("") => (false, None),
            Some(fraction) => {
                let mandatory = fraction.rfind('0').map_or(0, |index| index + 1);
                let digits = FractionDigits {
                    fewest: mandatory,
                    most: fraction.len(),
                    required: mandatory > 0,
                };
                (false, Some(digits))
            }
        };
        Ok(NumberShape {
            integer_required,
            fraction,
            group_size,
            leading_group_size,
        })
    }

    fn matches(&self, number_text: &str) -> bool {
        let (integer, fraction) = match number_text.split_once('.') {
            Some((integer, fraction)) => (integer, Some(fraction)),
            None => (number_text, None),
        };
        let fraction_fits = match (fraction, &self.fraction) {
            (None, None) => true,
            (None, Some(digits)) => !digits.required,
            (Some(_), None) => false,
            (Some(fraction), Some(digits)) => {
                is_digits(fraction) && (digits.fewest..=digits.most).contains(&fraction.len())
            }
        };
        let integer_fits = if integer.is_empty() {
            !self.integer_required
        } else {
            is_digits(integer) || self.is_grouped(integer)
        };
        fraction_fits && integer_fits
    }

    fn is_grouped(&self, integer: &str) -> bool {
        let groups: Vec<&str> = integer.split(',').collect();
        let leading_fits = |group: &str, longest: usize| {
            (1..=longest).contains(&group.len()) && !group.starts_with('0') && is_digits(group)
        };
        let group_fits = |group: &&str, size: usize| group.len() == size && is_digits(group);
        match (groups.as_slice(), self.leading_group_size) {
            ([first, rest @ ..], None) => {
                leading_fits(first, self.group_size)
                    && rest.iter().all(|group| group_fits(group, self.group_size))
            }
            ([first, middle @ .., last], Some(leading_group_size)) => {
                leading_fits(first, leading_group_size)
                    && middle
                        .iter()
                        .all(|group| group_fits(group, leading_group_size))
                    && group_fits(last, self.group_size)
            }
            _ => false,
        }
    }
}

fn is_digits(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit())
}
