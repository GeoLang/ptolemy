// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_arcade::{Globals, Value};
use time::macros::datetime;

use crate::common::{evaluate_with, fails, gives, globals, shown};

async fn gives_with(source: &str, globals: &Globals) -> String {
    let value = evaluate_with(source, globals)
        .await
        .unwrap_or_else(|e| panic!("{source}: {e}"));
    shown(&value)
}

#[tokio::test]
async fn date_takes_epoch_milliseconds_iso_text_and_copies() {
    assert_eq!(
        gives("Date(1476987783555)").await,
        "2016-10-20T18:23:03.555Z"
    );
    assert_eq!(
        gives("Date('2016-10-20T17:41:37+00:00')").await,
        "2016-10-20T17:41:37Z"
    );
    assert_eq!(
        gives("Date('2016-10-20T19:41:37+02:00')").await,
        "2016-10-20T17:41:37Z"
    );
    assert_eq!(
        gives("Date('2016-10-20T17:41:37')").await,
        "2016-10-20T17:41:37Z"
    );
    assert_eq!(gives("Date('2016-10-20')").await, "2016-10-20T00:00:00Z");
    assert_eq!(gives("Date()").await, "2026-12-20T10:30:00Z");
    assert_eq!(gives("Date(null)").await, "1970-01-01T00:00:00Z");
    assert_eq!(
        gives("Date(Date(2020, 0, 1, 5))").await,
        "2020-01-01T05:00:00Z"
    );
    assert_eq!(gives("Date('not a date') == null").await, "true");
    assert_eq!(gives("Date(1000000000000000000) == null").await, "true");
}

#[tokio::test]
async fn date_from_parts_has_a_zero_based_month_and_rolls_over() {
    assert_eq!(gives("Date(1987, 05, 02)").await, "1987-06-02T00:00:00Z");
    assert_eq!(
        gives("Date(1990, 10, 2, 2, 23, 0, 0)").await,
        "1990-11-02T02:23:00Z"
    );
    assert_eq!(
        gives("Date(2023, 1, 1, 12, 59, 23, 999)").await,
        "2023-02-01T12:59:23.999Z"
    );
    assert_eq!(gives("Date(2020, 12, 1)").await, "2021-01-01T00:00:00Z");
    assert_eq!(gives("Date(2021, 1, 29)").await, "2021-03-01T00:00:00Z");
    assert_eq!(gives("Date(2020, 0, 1, 25)").await, "2020-01-02T01:00:00Z");
    assert_eq!(
        gives("Date(2020, 0, 1, 0, 0, 0, 0, 'UTC')").await,
        "2020-01-01T00:00:00Z"
    );
}

#[tokio::test]
async fn date_joins_a_date_only_and_a_time() {
    assert_eq!(
        gives("Date(DateOnly(2022, 10, 11), Time('11:20 am'))").await,
        "2022-11-11T11:20:00Z"
    );
    assert_eq!(
        gives("Date(DateOnly(2022, 10, 11))").await,
        "2022-11-11T00:00:00Z"
    );
    assert_eq!(
        gives("Date(DateOnly(2022, 10, 11), Time(1, 0), 'unknown')").await,
        "2022-11-11T01:00:00Z"
    );
}

#[tokio::test]
async fn date_refuses_other_arguments_and_time_zones() {
    assert!(
        fails("Date(2020, 0, 1, 0, 0, 0, 0, 'America/New_York')")
            .await
            .contains("America/New_York")
    );
    assert!(
        fails("Date(DateOnly(2020, 0, 1), Time(1, 0), 'Europe/Paris')")
            .await
            .contains("Europe/Paris")
    );
    assert!(fails("Date(true)").await.contains("Date"));
    assert!(fails("Date(2020, 0)").await.contains("Date"));
    assert!(fails("Date(1, 2, 3, 4, 5, 6, 7, 8)").await.contains("Date"));
    assert!(fails("Date(2020, '1', 1)").await.contains("Date"));
}

#[tokio::test]
async fn now_timestamp_and_today_read_the_evaluation_time() {
    assert_eq!(gives("Now()").await, "2026-12-20T10:30:00Z");
    assert_eq!(gives("Timestamp()").await, "2026-12-20T10:30:00Z");
    assert_eq!(gives("Today()").await, "2026-12-20T00:00:00Z");
    assert!(fails("Now(1)").await.contains("Now"));
    assert!(fails("Today(1)").await.contains("Today"));

    let precise = Globals::new(datetime!(2026-12-20 10:30:00.123456 UTC));
    assert_eq!(
        gives_with("Now()", &precise).await,
        "2026-12-20T10:30:00.123Z"
    );
    assert_eq!(gives_with("Millisecond(Time())", &precise).await, "123");
}

#[tokio::test]
async fn dates_with_an_offset_are_read_in_utc() {
    let stored = globals().with("$stored", Value::Date(datetime!(2026-12-20 01:30 +03:00)));
    assert_eq!(
        gives_with("ToUTC($stored)", &stored).await,
        "2026-12-19T22:30:00Z"
    );
    assert_eq!(gives_with("Day($stored)", &stored).await, "19");
    assert_eq!(gives_with("Weekday($stored)", &stored).await, "6");
    assert_eq!(gives_with("Hour($stored)", &stored).await, "22");
    assert_eq!(gives_with("DateOnly($stored)", &stored).await, "2026-12-19");
    assert_eq!(gives_with("Time($stored)", &stored).await, "22:30:00");
    assert_eq!(
        gives_with("DateAdd($stored, 1, 'months')", &stored).await,
        "2027-01-19T22:30:00Z"
    );
}

#[tokio::test]
async fn to_utc_keeps_the_instant() {
    assert_eq!(
        gives("ToUTC(Date(1476987783555))").await,
        "2016-10-20T18:23:03.555Z"
    );
    assert_eq!(gives("ToUTC(null) == null").await, "true");
    assert!(fails("ToUTC(1)").await.contains("ToUTC"));
}

#[tokio::test]
async fn date_add_moves_a_date_by_each_unit() {
    assert_eq!(
        gives("DateAdd(Date(2023, 9, 1, 12, 00), 7, 'days')").await,
        "2023-10-08T12:00:00Z"
    );
    assert_eq!(
        gives("DateAdd(Date(0), 1555)").await,
        "1970-01-01T00:00:01.555Z"
    );
    assert_eq!(
        gives("DateAdd(Date(2020, 0, 1), 90, 'minute')").await,
        "2020-01-01T01:30:00Z"
    );
    assert_eq!(
        gives("DateAdd(Date(2020, 0, 1), 2, 'h')").await,
        "2020-01-01T02:00:00Z"
    );
    assert_eq!(
        gives("DateAdd(Date(2020, 0, 1), 30, 'Seconds')").await,
        "2020-01-01T00:00:30Z"
    );
    assert_eq!(
        gives("DateAdd(Date(2020, 0, 1), 2, 'weeks')").await,
        "2020-01-15T00:00:00Z"
    );
    assert_eq!(
        gives("DateAdd(Date(2020, 0, 1), 1.5, 'd')").await,
        "2020-01-02T12:00:00Z"
    );
    assert_eq!(gives("DateAdd(null, 1, 'days') == null").await, "true");
}

#[tokio::test]
async fn date_add_clamps_the_day_when_adding_months_and_years() {
    assert_eq!(
        gives("DateAdd(Date(2021, 0, 31), 1, 'months')").await,
        "2021-02-28T00:00:00Z"
    );
    assert_eq!(
        gives("DateAdd(Date(2020, 0, 31), 1, 'month')").await,
        "2020-02-29T00:00:00Z"
    );
    assert_eq!(
        gives("DateAdd(Date(2020, 1, 29), 1, 'years')").await,
        "2021-02-28T00:00:00Z"
    );
    assert_eq!(
        gives("DateAdd(Date(2021, 2, 31, 6), -1, 'Months')").await,
        "2021-02-28T06:00:00Z"
    );
    assert_eq!(
        gives("DateAdd(Date(2020, 0, 1), 1.5, 'months')").await,
        "2020-02-16T00:00:00Z"
    );
}

#[tokio::test]
async fn date_add_on_a_date_only_adds_whole_days() {
    assert_eq!(
        gives("DateAdd(DateOnly(2023, 5, 4), 7, 'days')").await,
        "2023-06-11"
    );
    assert_eq!(
        gives("DateAdd(DateOnly(2023, 5, 4), 12, 'hours')").await,
        "2023-06-04"
    );
    assert_eq!(
        gives("DateAdd(DateOnly(2023, 5, 4), 36, 'hours')").await,
        "2023-06-05"
    );
    assert_eq!(
        gives("DateAdd(DateOnly(2023, 5, 4), -36, 'hours')").await,
        "2023-06-02"
    );
    assert_eq!(
        gives("DateAdd(DateOnly(2023, 5, 4), -12, 'hours')").await,
        "2023-06-03"
    );
    assert_eq!(
        gives("DateAdd(DateOnly(2021, 0, 31), 1, 'months')").await,
        "2021-02-28"
    );
}

#[tokio::test]
async fn date_add_on_a_time_wraps_around_midnight() {
    assert_eq!(gives("DateAdd(Time(11, 30), 7, 'hours')").await, "18:30:00");
    assert_eq!(
        gives("DateAdd(Time(11, 30), 90, 'seconds')").await,
        "11:31:30"
    );
    assert_eq!(
        gives("DateAdd(Time(11, 30), 25, 'hours')").await,
        "12:30:00"
    );
    assert_eq!(
        gives("DateAdd(Time(0, 0), -1, 'minutes')").await,
        "23:59:00"
    );
}

#[tokio::test]
async fn date_add_refuses_bad_arguments() {
    assert!(
        fails("DateAdd(Time(1, 0), 1, 'days')")
            .await
            .contains("Time")
    );
    assert!(
        fails("DateAdd(Date(0), 1, 'fortnights')")
            .await
            .contains("fortnights")
    );
    assert!(fails("DateAdd(Date(0), '1')").await.contains("DateAdd"));
    assert!(fails("DateAdd(Date(0))").await.contains("DateAdd"));
    assert!(fails("DateAdd(1, 1)").await.contains("DateAdd"));
    assert!(
        fails("DateAdd(Date(9999, 11, 31), 1, 'days')")
            .await
            .contains("9999")
    );
}

#[tokio::test]
async fn date_diff_returns_fractional_fixed_units() {
    assert_eq!(
        gives("DateDiff(Time(23, 0), Time(9, 0), 'hours')").await,
        "14"
    );
    assert_eq!(
        gives("DateDiff(Date(2020, 0, 2), Date(2020, 0, 1))").await,
        "86400000"
    );
    assert_eq!(
        gives("DateDiff(Date(2020, 0, 2), Date(2020, 0, 1), 'seconds')").await,
        "86400"
    );
    assert_eq!(
        gives("DateDiff(Date(2020, 0, 1, 1, 30), Date(2020, 0, 1), 'hours')").await,
        "1.5"
    );
    assert_eq!(
        gives("DateDiff(Date(2020, 0, 1), Date(2020, 0, 1, 1, 30), 'minutes')").await,
        "-90"
    );
    assert_eq!(
        gives("DateDiff(Date(2020, 0, 15), Date(2020, 0, 1), 'weeks')").await,
        "2"
    );
    assert_eq!(
        gives("DateDiff(Date(2020, 0, 2), Date(2020, 0, 1), 'days', 'UTC')").await,
        "1"
    );
    assert_eq!(
        gives("DateDiff(DateOnly(2020, 0, 2), DateOnly(2020, 0, 1), 'days')").await,
        "1"
    );
    assert_eq!(gives("DateDiff(null, Date(0))").await, "NaN");
}

#[tokio::test]
async fn date_diff_counts_calendar_months_and_years() {
    assert_eq!(
        gives("DateDiff(Date(2020, 2, 1), Date(2020, 0, 1), 'months')").await,
        "2"
    );
    assert_eq!(
        gives("DateDiff(Date(2020, 1, 16), Date(2020, 1, 1), 'months') == 15 / 29").await,
        "true"
    );
    assert_eq!(
        gives("DateDiff(Date(2021, 1, 28), Date(2021, 0, 31), 'months')").await,
        "1"
    );
    assert_eq!(
        gives("DateDiff(Date(2021, 6, 1), Date(2020, 0, 1), 'years') == 1 + 181 / 365").await,
        "true"
    );
    assert_eq!(
        gives("DateDiff(Date(2020, 0, 1), Date(2021, 6, 1), 'years') == -(1 + 181 / 365)").await,
        "true"
    );
    assert_eq!(
        gives("DateDiff(DateOnly(2022, 11, 10), DateOnly(1996, 11, 10), 'years')").await,
        "26"
    );
}

#[tokio::test]
async fn date_diff_refuses_bad_arguments() {
    assert!(
        fails("DateDiff(Date(0), DateOnly(2020, 0, 1))")
            .await
            .contains("DateDiff")
    );
    assert!(
        fails("DateDiff(Time(1, 0), Time(0, 0), 'days')")
            .await
            .contains("Time")
    );
    assert!(
        fails("DateDiff(Date(0), Date(0), 'hours', 'America/Los_Angeles')")
            .await
            .contains("America/Los_Angeles")
    );
    assert!(fails("DateDiff(Date(0))").await.contains("DateDiff"));
}

#[tokio::test]
async fn date_only_takes_esri_forms() {
    assert_eq!(gives("DateOnly(1996, 11, 10)").await, "1996-12-10");
    assert_eq!(gives("DateOnly(1476987783555)").await, "2016-10-20");
    assert_eq!(
        gives("DateOnly('2023-05-11T13:43:18.990+01:00')").await,
        "2023-05-11"
    );
    assert_eq!(
        gives("DateOnly(Date(2008, 10, 11, 10, 30))").await,
        "2008-11-11"
    );
    assert_eq!(gives("DateOnly()").await, "2026-12-20");
    assert_eq!(
        gives("DateOnly(DateOnly(1996, 11, 10))").await,
        "1996-12-10"
    );
    assert_eq!(gives("DateOnly(1996, 12, 10) == null").await, "true");
    assert_eq!(gives("DateOnly(2021, 1, 30) == null").await, "true");
    assert_eq!(gives("DateOnly(2021, 0, 1.5) == null").await, "true");
    assert_eq!(gives("DateOnly('2021-13-01') == null").await, "true");
    assert_eq!(gives("DateOnly(null) == null").await, "true");
    assert!(fails("DateOnly(true)").await.contains("DateOnly"));
    assert!(fails("DateOnly(1, 2)").await.contains("DateOnly"));
}

#[tokio::test]
async fn date_only_reads_text_in_a_format() {
    assert_eq!(
        gives("DateOnly('10 Jan 2022', 'D MMM Y')").await,
        "2022-01-10"
    );
    assert_eq!(
        gives("DateOnly('Monday, January 10, 22', 'dddd, MMMM D, YY')").await,
        "2022-01-10"
    );
    assert_eq!(gives("DateOnly('032 2024', 'DDD Y')").await, "2024-02-01");
    assert_eq!(
        gives("DateOnly('07/04/1999', 'MM/DD/Y')").await,
        "1999-07-04"
    );
    assert_eq!(gives("DateOnly('4/7/99', 'M/D/YY')").await, "1999-04-07");
    assert_eq!(
        gives("DateOnly('March 2024', 'MMMM Y')").await,
        "2024-03-01"
    );
    assert_eq!(gives("DateOnly('12 Mar', 'D MMM')").await, "2026-03-12");
    assert_eq!(
        gives("DateOnly('10 Jan 2022', 'D MM Y') == null").await,
        "true"
    );
    assert_eq!(
        gives("DateOnly('10 Jan 2022 extra', 'D MMM Y') == null").await,
        "true"
    );
    assert!(fails("DateOnly('x', 'Q')").await.contains("Q"));
}

#[tokio::test]
async fn time_takes_esri_forms() {
    assert_eq!(gives("Time(13, 20)").await, "13:20:00");
    assert_eq!(gives("Time(2, 59, 23)").await, "02:59:23");
    assert_eq!(gives("Millisecond(Time(15, 47, 0, 474))").await, "474");
    assert_eq!(gives("Time(8119800)").await, "02:15:19");
    assert_eq!(gives("Millisecond(Time(8119800))").await, "800");
    assert_eq!(gives("Time(Date(2008, 10, 11, 10, 30))").await, "10:30:00");
    assert_eq!(gives("Time()").await, "10:30:00");
    assert_eq!(gives("Time(Time(23, 32, 00))").await, "23:32:00");
    assert_eq!(gives("Time(86400001) == null").await, "true");
    assert_eq!(gives("Time(-1) == null").await, "true");
    assert_eq!(gives("Time(24, 0) == null").await, "true");
    assert_eq!(gives("Time(1, 60) == null").await, "true");
    assert_eq!(gives("Time(1, 0.5) == null").await, "true");
    assert_eq!(gives("Time(null) == null").await, "true");
    assert!(fails("Time(true)").await.contains("Time"));
    assert!(fails("Time(1, 2, 3, 4, 5)").await.contains("Time"));
    assert!(fails("Time(DateOnly(2020, 0, 1))").await.contains("Time"));
}

#[tokio::test]
async fn time_reads_text_with_and_without_a_format() {
    assert_eq!(gives("Time('1:20 PM')").await, "13:20:00");
    assert_eq!(gives("Time('11:20 am')").await, "11:20:00");
    assert_eq!(gives("Time('12:15 AM')").await, "00:15:00");
    assert_eq!(gives("Time('9:05:30')").await, "09:05:30");
    assert_eq!(gives("Millisecond(Time('15:47:00.474'))").await, "474");
    assert_eq!(gives("Time('12 05 04', 'HH MM ss')").await, "12:05:04");
    assert_eq!(gives("Time('0930 pm', 'hhmm A')").await, "21:30:00");
    assert_eq!(gives("Time('13:20 PM') == null").await, "true");
    assert_eq!(gives("Time('nonsense') == null").await, "true");
    assert!(fails("Time('1', 'Q')").await.contains("Q"));
}

#[tokio::test]
async fn calendar_parts_of_a_date_and_a_date_only() {
    assert_eq!(gives("Day(DateOnly(1996, 11, 10))").await, "10");
    assert_eq!(gives("Month(Date(1980, 11, 31))").await, "11");
    assert_eq!(gives("Month(DateOnly(1996, 0, 31))").await, "0");
    assert_eq!(gives("ISOMonth(Date(1980, 11, 31))").await, "12");
    assert_eq!(gives("ISOMonth(DateOnly(1996, 0, 10))").await, "1");
    assert_eq!(gives("ISOWeek(Date(1980, 11, 31))").await, "1");
    assert_eq!(gives("ISOWeek(DateOnly(1996, 11, 10))").await, "50");
    assert_eq!(gives("ISOWeekday(Date(1980, 11, 31))").await, "3");
    assert_eq!(gives("ISOWeekday(DateOnly(1996, 11, 10))").await, "2");
    assert_eq!(gives("ISOYear(Date(1980, 11, 31))").await, "1981");
    assert_eq!(gives("ISOYear(DateOnly(1996, 11, 10))").await, "1996");
    assert_eq!(gives("Weekday(Date(1980, 11, 31))").await, "3");
    assert_eq!(gives("Weekday(DateOnly(1996, 11, 10))").await, "2");
    assert_eq!(gives("Year(DateOnly(1996, 11, 10))").await, "1996");
    assert_eq!(gives("Year(Now())").await, "2026");
    assert_eq!(gives("Day(null)").await, "NaN");
    assert!(fails("Day(Time(1, 0))").await.contains("Day"));
    assert!(fails("Month(1)").await.contains("Month"));
    assert!(fails("Year()").await.contains("Year"));
}

#[tokio::test]
async fn clock_parts_of_a_date_and_a_time() {
    assert_eq!(gives("Hour(Date(2023, 1, 1, 12, 59, 23))").await, "12");
    assert_eq!(gives("Hour(Time(2, 59, 23))").await, "2");
    assert_eq!(
        gives("Millisecond(Date(2023, 1, 1, 12, 59, 23, 999))").await,
        "999"
    );
    assert_eq!(gives("Minute(Date(2013, 1, 1, 2, 15, 23))").await, "15");
    assert_eq!(gives("Minute(Time(2, 59, 23))").await, "59");
    assert_eq!(gives("Second(Date(2023, 1, 1, 2, 59, 01))").await, "1");
    assert_eq!(gives("Second(Time(2, 59, 23))").await, "23");
    assert_eq!(gives("Hour(null)").await, "NaN");
    assert!(fails("Hour(DateOnly(2020, 0, 1))").await.contains("Hour"));
}

#[tokio::test]
async fn week_counts_from_a_partial_week_zero() {
    assert_eq!(gives("Week(Date(1974, 0, 3))").await, "0");
    assert_eq!(gives("Week(Date(1974, 0, 3), 4)").await, "1");
    assert_eq!(gives("Week(Date(1974, 0, 3), 5)").await, "0");
    assert_eq!(gives("Week(Date(1945, 8, 23))").await, "38");
    assert_eq!(gives("Week(Date(2022, 7, 20))").await, "33");
    assert_eq!(gives("Week(DateOnly(1996, 11, 10))").await, "49");
    assert_eq!(gives("Week(null)").await, "NaN");
    assert!(fails("Week(Date(0), 7)").await.contains("Week"));
    assert!(fails("Week(Date(0), 1.5)").await.contains("Week"));
    assert!(fails("Week('x')").await.contains("Week"));
}
