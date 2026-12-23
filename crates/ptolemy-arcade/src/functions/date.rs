// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use time::format_description::well_known::Iso8601;
use time::{Date, Duration, Month, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

use super::{Context, Outcome, takes};
use crate::ArcadeError;
use crate::value::Value;

fn within_supported_years(value: Value) -> Result<Value, ArcadeError> {
    let year = match &value {
        Value::Date(date) => date.year(),
        Value::DateOnly(date) => date.year(),
        _ => return Ok(value),
    };
    // bson turns on the time crate's large-dates feature, which accepts years past 9999
    if year.abs() > 9999 {
        return Err(out_of_range());
    }
    Ok(value)
}

pub fn call(name: &str, arguments: &[Value], context: &mut Context) -> Outcome {
    let result = match name {
        "date" => construct_date(arguments, context),
        "dateadd" => date_add(arguments),
        "datediff" => date_diff(arguments),
        "dateonly" => construct_date_only(arguments, context),
        "time" => construct_time(arguments, context),
        "now" => current_date("Now", arguments, now(context)),
        "timestamp" => current_date("Timestamp", arguments, now(context)),
        "today" => current_date("Today", arguments, now(context).truncate_to_day()),
        "toutc" => match arguments {
            [Value::Date(date)] => Ok(Value::Date(date.to_offset(UtcOffset::UTC))),
            [Value::Null] => Ok(Value::Null),
            _ => Err(takes("ToUTC", "a Date")),
        },
        "week" => week(arguments),
        "day" => calendar_part("Day", arguments, |date| i32::from(date.day())),
        "month" => calendar_part("Month", arguments, |date| {
            i32::from(u8::from(date.month())) - 1
        }),
        "isomonth" => calendar_part("ISOMonth", arguments, |date| {
            i32::from(u8::from(date.month()))
        }),
        "year" => calendar_part("Year", arguments, Date::year),
        "weekday" => calendar_part("Weekday", arguments, |date| {
            i32::from(date.weekday().number_days_from_sunday())
        }),
        "isoweekday" => calendar_part("ISOWeekday", arguments, |date| {
            i32::from(date.weekday().number_from_monday())
        }),
        "isoweek" => calendar_part("ISOWeek", arguments, |date| i32::from(date.iso_week())),
        "isoyear" => calendar_part("ISOYear", arguments, |date| date.to_iso_week_date().0),
        "hour" => clock_part("Hour", arguments, |time| i32::from(time.hour())),
        "minute" => clock_part("Minute", arguments, |time| i32::from(time.minute())),
        "second" => clock_part("Second", arguments, |time| i32::from(time.second())),
        "millisecond" => clock_part("Millisecond", arguments, |time| {
            i32::from(time.millisecond())
        }),
        _ => return None,
    };
    Some(result.and_then(within_supported_years))
}

fn out_of_range() -> ArcadeError {
    ArcadeError::new("the date is outside the years -9999 to 9999")
}

fn now(context: &Context) -> OffsetDateTime {
    context
        .now
        .to_offset(UtcOffset::UTC)
        .truncate_to_millisecond()
}

fn current_date(
    name: &str,
    arguments: &[Value],
    date: OffsetDateTime,
) -> Result<Value, ArcadeError> {
    if !arguments.is_empty() {
        return Err(takes(name, "no arguments"));
    }
    Ok(Value::Date(date))
}

fn numbers(name: &str, arguments: &[Value], expected: &str) -> Result<Vec<f64>, ArcadeError> {
    arguments
        .iter()
        .map(|argument| match argument {
            Value::Number(number) => Ok(*number),
            _ => Err(takes(name, expected)),
        })
        .collect()
}

fn exact_integer(number: f64) -> Option<i32> {
    (number.fract() == 0.0 && number.abs() <= f64::from(i32::MAX)).then_some(number as i32)
}

fn whole(number: f64) -> Option<i64> {
    (number.is_finite() && number.abs() <= 9.0e15).then_some(number as i64)
}

fn epoch_date(milliseconds: f64) -> Option<OffsetDateTime> {
    let milliseconds = whole(milliseconds.trunc())?;
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(milliseconds) * 1_000_000).ok()
}

fn add_months(date: Date, months: i64) -> Option<Date> {
    let month_index = i64::from(date.year()) * 12 + i64::from(u8::from(date.month())) - 1 + months;
    let year = i32::try_from(month_index.div_euclid(12)).ok()?;
    let month = Month::try_from(u8::try_from(month_index.rem_euclid(12) + 1).ok()?).ok()?;
    Date::from_calendar_date(year, month, date.day().min(month.length(year))).ok()
}

fn add_months_to(date: OffsetDateTime, months: i64) -> Result<OffsetDateTime, ArcadeError> {
    let shifted = add_months(date.date(), months).ok_or_else(out_of_range)?;
    Ok(date.replace_date(shifted))
}

fn utc_zone(name: &str, zone: &Value) -> Result<(), ArcadeError> {
    let Value::Text(text) = zone else {
        return Err(takes(name, "a time zone as text"));
    };
    // attribute rules run in UTC, so their default, unknown and system zones are UTC
    if ["utc", "default", "unknown", "system"]
        .iter()
        .any(|utc| text.eq_ignore_ascii_case(utc))
    {
        return Ok(());
    }
    Err(ArcadeError::new(format!(
        "{name} supports only the UTC time zone, not '{text}'"
    )))
}

const DATE_FORMS: &str = "no arguments, epoch milliseconds, ISO 8601 text, a year, month and day \
     with optional hour, minute, second, millisecond and time zone, a DateOnly with an optional \
     Time and time zone, or a Date";

fn construct_date(arguments: &[Value], context: &Context) -> Result<Value, ArcadeError> {
    match arguments {
        [] => Ok(Value::Date(now(context))),
        [Value::Null] => Ok(Value::Date(OffsetDateTime::UNIX_EPOCH)),
        [Value::Number(milliseconds)] => {
            Ok(epoch_date(*milliseconds).map_or(Value::Null, Value::Date))
        }
        [Value::Text(text)] => Ok(iso_date(text).map_or(Value::Null, Value::Date)),
        [Value::Date(date)] => Ok(Value::Date(date.to_offset(UtcOffset::UTC))),
        [Value::DateOnly(date)] => Ok(Value::Date(date.midnight().assume_utc())),
        [Value::DateOnly(date), Value::Time(time)] => {
            Ok(Value::Date(date.with_time(*time).assume_utc()))
        }
        [Value::DateOnly(date), Value::Time(time), zone] => {
            utc_zone("Date", zone)?;
            Ok(Value::Date(date.with_time(*time).assume_utc()))
        }
        [_, _, _, ..] => date_from_parts(arguments),
        _ => Err(takes("Date", DATE_FORMS)),
    }
}

fn iso_date(text: &str) -> Option<OffsetDateTime> {
    if let Ok(date) = OffsetDateTime::parse(text, &Iso8601::DEFAULT) {
        return Some(date.to_offset(UtcOffset::UTC));
    }
    if let Ok(date) = PrimitiveDateTime::parse(text, &Iso8601::DEFAULT) {
        return Some(date.assume_utc());
    }
    Date::parse(text, &Iso8601::DEFAULT)
        .ok()
        .map(|date| date.midnight().assume_utc())
}

fn date_from_parts(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let (parts, zone) = match arguments.split_last() {
        Some((zone @ Value::Text(_), parts)) => (parts, Some(zone)),
        _ => (arguments, None),
    };
    if !(3..=7).contains(&parts.len()) {
        return Err(takes("Date", DATE_FORMS));
    }
    let numbers = numbers("Date", parts, DATE_FORMS)?;
    if let Some(zone) = zone {
        utc_zone("Date", zone)?;
    }
    Ok(rolled_date(&numbers).map_or(Value::Null, Value::Date))
}

fn rolled_date(numbers: &[f64]) -> Option<OffsetDateTime> {
    let part = |index: usize| numbers.get(index).map_or(0.0, |number| number.trunc());
    // javascript's Date.UTC carries an overflowing month, day or hour into the next larger unit
    let month_index = whole(part(0))? * 12 + whole(part(1))?;
    let year_zero = Date::from_calendar_date(0, Month::January, 1).ok()?;
    let first_of_month = add_months(year_zero, month_index)?;
    let milliseconds = (part(2) - 1.0) * Unit::Days.milliseconds()
        + part(3) * Unit::Hours.milliseconds()
        + part(4) * Unit::Minutes.milliseconds()
        + part(5) * Unit::Seconds.milliseconds()
        + part(6);
    first_of_month
        .midnight()
        .assume_utc()
        .checked_add(Duration::milliseconds(whole(milliseconds)?))
}

#[derive(Clone, Copy)]
enum Unit {
    Milliseconds,
    Seconds,
    Minutes,
    Hours,
    Days,
    Weeks,
    Months,
    Years,
}

impl Unit {
    fn parse(name: &str, argument: Option<&Value>) -> Result<Unit, ArcadeError> {
        let Some(argument) = argument else {
            return Ok(Unit::Milliseconds);
        };
        let Value::Text(text) = argument else {
            return Err(takes(name, "units as text"));
        };
        Ok(match text.to_lowercase().as_str() {
            "milliseconds" | "millisecond" | "ms" => Unit::Milliseconds,
            "seconds" | "second" | "s" => Unit::Seconds,
            "minutes" | "minute" | "m" => Unit::Minutes,
            "hours" | "hour" | "h" => Unit::Hours,
            "days" | "day" | "d" => Unit::Days,
            "weeks" | "week" | "w" => Unit::Weeks,
            "months" | "month" => Unit::Months,
            "years" | "year" | "y" => Unit::Years,
            _ => return Err(ArcadeError::new(format!("{name} has no unit '{text}'"))),
        })
    }

    fn milliseconds(self) -> f64 {
        let day = 86_400_000.0;
        // luxon turns a fraction of a month into 30 days and of a year into 365 days
        match self {
            Unit::Milliseconds => 1.0,
            Unit::Seconds => 1_000.0,
            Unit::Minutes => 60_000.0,
            Unit::Hours => 3_600_000.0,
            Unit::Days => day,
            Unit::Weeks => 7.0 * day,
            Unit::Months => 30.0 * day,
            Unit::Years => 365.0 * day,
        }
    }

    fn calendar_months(self) -> Option<i64> {
        match self {
            Unit::Months => Some(1),
            Unit::Years => Some(12),
            _ => None,
        }
    }

    fn is_clock_unit(self) -> bool {
        matches!(
            self,
            Unit::Milliseconds | Unit::Seconds | Unit::Minutes | Unit::Hours
        )
    }
}

struct Amount {
    months: i64,
    milliseconds: f64,
}

fn split_amount(amount: f64, unit: Unit) -> Result<Amount, ArcadeError> {
    let (months, milliseconds) = match unit.calendar_months() {
        Some(months_per_unit) => (
            amount.trunc() * months_per_unit as f64,
            amount.fract() * unit.milliseconds(),
        ),
        None => (0.0, amount * unit.milliseconds()),
    };
    Ok(Amount {
        months: whole(months).ok_or_else(out_of_range)?,
        milliseconds,
    })
}

const DATE_ADD_FORMS: &str = "a Date, DateOnly or Time, a number and optional units";

fn date_add(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let (value, amount, units) = match arguments {
        [value, Value::Number(amount)] => (value, *amount, None),
        [value, Value::Number(amount), units] => (value, *amount, Some(units)),
        _ => return Err(takes("DateAdd", DATE_ADD_FORMS)),
    };
    let unit = Unit::parse("DateAdd", units)?;
    match value {
        Value::Null => Ok(Value::Null),
        Value::Date(date) => {
            let split = split_amount(amount, unit)?;
            let milliseconds = whole(split.milliseconds.round()).ok_or_else(out_of_range)?;
            add_months_to(date.to_offset(UtcOffset::UTC), split.months)?
                .checked_add(Duration::milliseconds(milliseconds))
                .map(Value::Date)
                .ok_or_else(out_of_range)
        }
        Value::DateOnly(date) => {
            let split = split_amount(amount, unit)?;
            let days = whole((split.milliseconds / Unit::Days.milliseconds()).floor())
                .ok_or_else(out_of_range)?;
            add_months(*date, split.months)
                .and_then(|shifted| shifted.checked_add(Duration::days(days)))
                .map(Value::DateOnly)
                .ok_or_else(out_of_range)
        }
        Value::Time(time) if unit.is_clock_unit() => {
            let milliseconds =
                whole((amount * unit.milliseconds()).round()).ok_or_else(out_of_range)?;
            Ok(Value::Time(*time + Duration::milliseconds(milliseconds)))
        }
        Value::Time(_) => Err(takes(
            "DateAdd",
            "milliseconds, seconds, minutes or hours for a Time",
        )),
        _ => Err(takes("DateAdd", DATE_ADD_FORMS)),
    }
}

const DATE_DIFF_FORMS: &str =
    "two Dates, two DateOnlys or two Times, optional units, and a time zone for two Dates";

fn date_diff(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let (first, second, units, zone) = match arguments {
        [first, second] => (first, second, None, None),
        [first, second, units] => (first, second, Some(units), None),
        [first, second, units, zone] => (first, second, Some(units), Some(zone)),
        _ => return Err(takes("DateDiff", DATE_DIFF_FORMS)),
    };
    let unit = Unit::parse("DateDiff", units)?;
    if let Some(zone) = zone {
        utc_zone("DateDiff", zone)?;
    }
    match (first, second) {
        (Value::Null, _) | (_, Value::Null) => Ok(Value::Number(f64::NAN)),
        (Value::Date(first), Value::Date(second)) => date_difference(
            first.to_offset(UtcOffset::UTC),
            second.to_offset(UtcOffset::UTC),
            unit,
        )
        .map(Value::Number),
        (Value::DateOnly(first), Value::DateOnly(second)) if zone.is_none() => date_difference(
            first.midnight().assume_utc(),
            second.midnight().assume_utc(),
            unit,
        )
        .map(Value::Number),
        (Value::Time(first), Value::Time(second)) if zone.is_none() && unit.is_clock_unit() => Ok(
            Value::Number((*first - *second).whole_milliseconds() as f64 / unit.milliseconds()),
        ),
        (Value::Time(_), Value::Time(_)) if zone.is_none() => Err(takes(
            "DateDiff",
            "milliseconds, seconds, minutes or hours for two Times",
        )),
        _ => Err(takes("DateDiff", DATE_DIFF_FORMS)),
    }
}

fn date_difference(
    first: OffsetDateTime,
    second: OffsetDateTime,
    unit: Unit,
) -> Result<f64, ArcadeError> {
    match unit.calendar_months() {
        Some(months_per_unit) => calendar_difference(first, second, months_per_unit),
        None => Ok((first - second).whole_milliseconds() as f64 / unit.milliseconds()),
    }
}

fn calendar_difference(
    first: OffsetDateTime,
    second: OffsetDateTime,
    months_per_unit: i64,
) -> Result<f64, ArcadeError> {
    if first < second {
        return Ok(-calendar_difference(second, first, months_per_unit)?);
    }
    // luxon counts whole calendar months or years, then adds the elapsed fraction of the next one
    let months = i64::from(first.year() - second.year()) * 12 + i64::from(u8::from(first.month()))
        - i64::from(u8::from(second.month()));
    let mut units = months / months_per_unit;
    let mut start = add_months_to(second, units * months_per_unit)?;
    if start > first {
        units -= 1;
        start = add_months_to(second, units * months_per_unit)?;
    }
    let end = add_months_to(second, (units + 1) * months_per_unit)?;
    Ok(units as f64 + (first - start).as_seconds_f64() / (end - start).as_seconds_f64())
}

fn construct_date_only(arguments: &[Value], context: &Context) -> Result<Value, ArcadeError> {
    let date = match arguments {
        [] => Some(now(context).date()),
        [Value::Null] => None,
        [Value::Number(milliseconds)] => epoch_date(*milliseconds).map(|date| date.date()),
        [Value::Text(text)] => Date::parse(text, &Iso8601::DEFAULT).ok(),
        [Value::Text(text), Value::Text(format)] => {
            read_formatted("DateOnly", text, format, DATE_FORMAT_TOKENS)?
                .and_then(|fields| formatted_date(&fields, context))
        }
        [Value::Date(date)] => Some(date.to_offset(UtcOffset::UTC).date()),
        [Value::DateOnly(date)] => Some(*date),
        [
            Value::Number(year),
            Value::Number(month),
            Value::Number(day),
        ] => date_from_calendar_parts(*year, *month, *day),
        _ => {
            return Err(takes(
                "DateOnly",
                "no arguments, epoch milliseconds, text with an optional format, a year, month \
                 and day, a Date or a DateOnly",
            ));
        }
    };
    Ok(date.map_or(Value::Null, Value::DateOnly))
}

fn date_from_calendar_parts(year: f64, month: f64, day: f64) -> Option<Date> {
    let month = Month::try_from(u8::try_from(exact_integer(month)? + 1).ok()?).ok()?;
    let day = u8::try_from(exact_integer(day)?).ok()?;
    Date::from_calendar_date(exact_integer(year)?, month, day).ok()
}

const TIME_FORMS: &str = "no arguments, milliseconds since midnight, text with an optional \
     format, hours and minutes with optional seconds and milliseconds, a Date or a Time";

fn construct_time(arguments: &[Value], context: &Context) -> Result<Value, ArcadeError> {
    let time = match arguments {
        [] => Some(now(context).time()),
        [Value::Null] => None,
        [Value::Number(milliseconds)] => time_of_day(*milliseconds),
        [Value::Text(text)] => time_from_text(text)?,
        [Value::Text(text), Value::Text(format)] => {
            read_formatted("Time", text, format, TIME_FORMAT_TOKENS)?
                .and_then(|fields| formatted_time(&fields))
        }
        [Value::Date(date)] => Some(date.to_offset(UtcOffset::UTC).time()),
        [Value::Time(time)] => Some(*time),
        [_, _] | [_, _, _] | [_, _, _, _] => {
            time_from_parts(&numbers("Time", arguments, TIME_FORMS)?)
        }
        _ => return Err(takes("Time", TIME_FORMS)),
    };
    Ok(time.map_or(Value::Null, Value::Time))
}

fn time_of_day(milliseconds: f64) -> Option<Time> {
    if !(0.0..=86_400_000.0).contains(&milliseconds) {
        return None;
    }
    Some(Time::MIDNIGHT + Duration::milliseconds(milliseconds.trunc() as i64))
}

fn time_from_parts(numbers: &[f64]) -> Option<Time> {
    let integers = numbers
        .iter()
        .map(|number| exact_integer(*number))
        .collect::<Option<Vec<i32>>>()?;
    let part = |index: usize| integers.get(index).copied().unwrap_or(0);
    Time::from_hms_milli(
        u8::try_from(part(0)).ok()?,
        u8::try_from(part(1)).ok()?,
        u8::try_from(part(2)).ok()?,
        u16::try_from(part(3)).ok()?,
    )
    .ok()
}

const TIME_TEXT_FORMATS: &[&str] = &["h:mm A", "h:mm:ss A", "H:mm", "H:mm:ss"];

fn time_from_text(text: &str) -> Result<Option<Time>, ArcadeError> {
    if let Ok(time) = Time::parse(text, &Iso8601::DEFAULT) {
        return Ok(Some(time));
    }
    for format in TIME_TEXT_FORMATS {
        if let Some(fields) = read_formatted("Time", text, format, TIME_FORMAT_TOKENS)? {
            return Ok(formatted_time(&fields));
        }
    }
    Ok(None)
}

#[derive(Clone, Copy)]
enum NumberField {
    Day,
    DayOfYear,
    Weekday,
    Month,
    Year,
    TwoDigitYear,
    Hour,
    Minute,
    Second,
}

#[derive(Clone, Copy)]
enum FormatPiece {
    Number {
        field: NumberField,
        fewest_digits: usize,
        most_digits: usize,
    },
    MonthName,
    WeekdayName,
    Meridiem,
}

const fn number_piece(field: NumberField, fewest_digits: usize, most_digits: usize) -> FormatPiece {
    FormatPiece::Number {
        field,
        fewest_digits,
        most_digits,
    }
}

const DATE_FORMAT_TOKENS: &[(&str, FormatPiece)] = &[
    ("D", number_piece(NumberField::Day, 1, 2)),
    ("DD", number_piece(NumberField::Day, 2, 2)),
    ("DDD", number_piece(NumberField::DayOfYear, 1, 3)),
    ("d", number_piece(NumberField::Weekday, 1, 1)),
    ("ddd", FormatPiece::WeekdayName),
    ("dddd", FormatPiece::WeekdayName),
    ("M", number_piece(NumberField::Month, 1, 2)),
    ("MM", number_piece(NumberField::Month, 2, 2)),
    ("MMM", FormatPiece::MonthName),
    ("MMMM", FormatPiece::MonthName),
    ("Y", number_piece(NumberField::Year, 1, 4)),
    ("YY", number_piece(NumberField::TwoDigitYear, 2, 2)),
    ("YYYY", number_piece(NumberField::Year, 4, 4)),
];

// Esri's Time example writes minutes as MM
const TIME_FORMAT_TOKENS: &[(&str, FormatPiece)] = &[
    ("h", number_piece(NumberField::Hour, 1, 2)),
    ("hh", number_piece(NumberField::Hour, 2, 2)),
    ("H", number_piece(NumberField::Hour, 1, 2)),
    ("HH", number_piece(NumberField::Hour, 2, 2)),
    ("m", number_piece(NumberField::Minute, 1, 2)),
    ("mm", number_piece(NumberField::Minute, 2, 2)),
    ("M", number_piece(NumberField::Minute, 1, 2)),
    ("MM", number_piece(NumberField::Minute, 2, 2)),
    ("s", number_piece(NumberField::Second, 1, 2)),
    ("ss", number_piece(NumberField::Second, 2, 2)),
    ("A", FormatPiece::Meridiem),
];

const MONTH_NAMES: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

const WEEKDAY_NAMES: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

#[derive(Default)]
struct FormattedFields {
    year: Option<u32>,
    two_digit_year: Option<u32>,
    month: Option<u32>,
    day: Option<u32>,
    day_of_year: Option<u32>,
    hour: Option<u32>,
    minute: Option<u32>,
    second: Option<u32>,
    afternoon: Option<bool>,
}

fn starts_with_ignoring_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

struct NameMatch {
    index: usize,
    length: usize,
}

fn leading_name(text: &str, names: &[&str]) -> Option<NameMatch> {
    let full = names
        .iter()
        .position(|name| starts_with_ignoring_case(text, name));
    if let Some(index) = full {
        return Some(NameMatch {
            index,
            length: names[index].len(),
        });
    }
    names
        .iter()
        .position(|name| starts_with_ignoring_case(text, &name[..3]))
        .map(|index| NameMatch { index, length: 3 })
}

fn read_formatted(
    name: &str,
    text: &str,
    format: &str,
    tokens: &[(&str, FormatPiece)],
) -> Result<Option<FormattedFields>, ArcadeError> {
    let mut fields = FormattedFields::default();
    let mut rest = text;
    let mut format_rest = format;
    while let Some(first) = format_rest.chars().next() {
        if !first.is_ascii_alphabetic() {
            let Some(after) = rest.strip_prefix(first) else {
                return Ok(None);
            };
            rest = after;
            format_rest = &format_rest[first.len_utf8()..];
            continue;
        }
        let token_length = format_rest
            .find(|character| character != first)
            .unwrap_or(format_rest.len());
        let token = &format_rest[..token_length];
        format_rest = &format_rest[token_length..];
        let Some((_, piece)) = tokens.iter().find(|(written, _)| *written == token) else {
            return Err(ArcadeError::new(format!(
                "{name} has no format token '{token}'"
            )));
        };
        let Some(consumed) = read_piece(rest, *piece, &mut fields) else {
            return Ok(None);
        };
        rest = &rest[consumed..];
    }
    Ok(rest.is_empty().then_some(fields))
}

fn read_piece(text: &str, piece: FormatPiece, fields: &mut FormattedFields) -> Option<usize> {
    match piece {
        FormatPiece::Number {
            field,
            fewest_digits,
            most_digits,
        } => {
            let digits = text
                .bytes()
                .take(most_digits)
                .take_while(u8::is_ascii_digit)
                .count();
            if digits < fewest_digits {
                return None;
            }
            let value = text[..digits].parse::<u32>().ok()?;
            let slot = match field {
                NumberField::Day => &mut fields.day,
                NumberField::DayOfYear => &mut fields.day_of_year,
                NumberField::Month => &mut fields.month,
                NumberField::Year => &mut fields.year,
                NumberField::TwoDigitYear => &mut fields.two_digit_year,
                NumberField::Hour => &mut fields.hour,
                NumberField::Minute => &mut fields.minute,
                NumberField::Second => &mut fields.second,
                NumberField::Weekday => return Some(digits),
            };
            *slot = Some(value);
            Some(digits)
        }
        FormatPiece::MonthName => {
            let month = leading_name(text, &MONTH_NAMES)?;
            fields.month = u32::try_from(month.index + 1).ok();
            Some(month.length)
        }
        FormatPiece::WeekdayName => {
            leading_name(text, &WEEKDAY_NAMES).map(|weekday| weekday.length)
        }
        FormatPiece::Meridiem => {
            let afternoon = if starts_with_ignoring_case(text, "am") {
                false
            } else if starts_with_ignoring_case(text, "pm") {
                true
            } else {
                return None;
            };
            fields.afternoon = Some(afternoon);
            Some(2)
        }
    }
}

fn formatted_date(fields: &FormattedFields, context: &Context) -> Option<Date> {
    // luxon defaults a missing year to now, a missing month or day to 1, and YY above 60 to 19YY
    let year = match (fields.year, fields.two_digit_year) {
        (Some(year), _) => i32::try_from(year).ok()?,
        (None, Some(year)) if year > 60 => 1900 + i32::try_from(year).ok()?,
        (None, Some(year)) => 2000 + i32::try_from(year).ok()?,
        (None, None) => now(context).year(),
    };
    if let Some(day_of_year) = fields.day_of_year {
        return Date::from_ordinal_date(year, u16::try_from(day_of_year).ok()?).ok();
    }
    let month = Month::try_from(u8::try_from(fields.month.unwrap_or(1)).ok()?).ok()?;
    let day = u8::try_from(fields.day.unwrap_or(1)).ok()?;
    Date::from_calendar_date(year, month, day).ok()
}

fn formatted_time(fields: &FormattedFields) -> Option<Time> {
    let hour = u8::try_from(fields.hour.unwrap_or(0)).ok()?;
    let hour = match fields.afternoon {
        None => hour,
        Some(_) if !(1..=12).contains(&hour) => return None,
        Some(true) => hour % 12 + 12,
        Some(false) => hour % 12,
    };
    Time::from_hms(
        hour,
        u8::try_from(fields.minute.unwrap_or(0)).ok()?,
        u8::try_from(fields.second.unwrap_or(0)).ok()?,
    )
    .ok()
}

fn calendar_date(name: &str, value: &Value) -> Result<Option<Date>, ArcadeError> {
    match value {
        Value::Date(date) => Ok(Some(date.to_offset(UtcOffset::UTC).date())),
        Value::DateOnly(date) => Ok(Some(*date)),
        Value::Null => Ok(None),
        _ => Err(takes(name, "a Date or a DateOnly")),
    }
}

fn calendar_part(
    name: &str,
    arguments: &[Value],
    part: fn(Date) -> i32,
) -> Result<Value, ArcadeError> {
    let [value] = arguments else {
        return Err(takes(name, "a Date or a DateOnly"));
    };
    let date = calendar_date(name, value)?;
    Ok(Value::Number(
        date.map_or(f64::NAN, |date| f64::from(part(date))),
    ))
}

fn clock_part(
    name: &str,
    arguments: &[Value],
    part: fn(Time) -> i32,
) -> Result<Value, ArcadeError> {
    let time = match arguments {
        [Value::Date(date)] => date.to_offset(UtcOffset::UTC).time(),
        [Value::Time(time)] => *time,
        [Value::Null] => return Ok(Value::Number(f64::NAN)),
        _ => return Err(takes(name, "a Date or a Time")),
    };
    Ok(Value::Number(f64::from(part(time))))
}

fn week(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let (value, start_day) = match arguments {
        [value] => (value, 0),
        [value, Value::Number(start_day)] => {
            let start_day = exact_integer(*start_day)
                .filter(|day| (0..=6).contains(day))
                .ok_or_else(|| takes("Week", "a start day from 0 to 6"))?;
            (value, start_day)
        }
        _ => {
            return Err(takes(
                "Week",
                "a Date or a DateOnly and an optional start day",
            ));
        }
    };
    let Some(date) = calendar_date("Week", value)? else {
        return Ok(Value::Number(f64::NAN));
    };
    let ordinal = i32::from(date.ordinal());
    let first_weekday =
        (i32::from(date.weekday().number_days_from_sunday()) - (ordinal - 1)).rem_euclid(7);
    let days_before_first = (first_weekday - start_day).rem_euclid(7);
    Ok(Value::Number(f64::from(
        (ordinal - 1 + days_before_first) / 7,
    )))
}
