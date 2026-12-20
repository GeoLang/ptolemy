// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_arcade::Value;
use ptolemy_arcade::value::lock;
use time::macros::{date, datetime, time};

use crate::common::{evaluate_with, fails, gives, globals, run, shown};

async fn with_global(source: &str, value: Value) -> String {
    let globals = globals().with("$value", value);
    shown(&evaluate_with(source, &globals).await.unwrap())
}

#[tokio::test]
async fn single_number_functions_convert_their_argument() {
    assert_eq!(gives("Abs(-3)").await, "3");
    assert_eq!(gives("Abs('-2.5')").await, "2.5");
    assert_eq!(gives("Abs(null)").await, "0");
    assert_eq!(gives("Abs('abc')").await, "NaN");
    assert_eq!(gives("Sqrt(16)").await, "4");
    assert_eq!(gives("Sqrt(-1)").await, "NaN");
    assert_eq!(gives("Cos(0) + Exp(0) + Sin(0) + Tan(0)").await, "2");
    assert_eq!(gives("Acos(1) + Asin(0) + Atan(0)").await, "0");
    assert_eq!(gives("Acos(2)").await, "NaN");
    assert_eq!(gives("Atan2(1, 1) == Atan(1)").await, "true");
    assert_eq!(
        with_global("Abs($value)", Value::Date(datetime!(2026-12-20 0:00 UTC))).await,
        "NaN"
    );
    assert!(fails("Abs()").await.contains("abs"));
    assert!(fails("Atan2(1)").await.contains("atan2"));
}

#[tokio::test]
async fn pow_and_log_follow_javascript() {
    assert_eq!(gives("Pow(2, 10)").await, "1024");
    assert_eq!(gives("Pow(1, 0 / 0)").await, "NaN");
    assert_eq!(gives("Pow(-1, 1 / 0)").await, "NaN");
    assert_eq!(gives("Pow(0 / 0, 0)").await, "1");
    assert_eq!(gives("Log(1)").await, "0");
    assert_eq!(gives("Log(0)").await, "NaN");
    assert_eq!(gives("Log(100, 10)").await, "2");
    assert_eq!(gives("Log(8, 2)").await, "3");
    assert_eq!(gives("Log(8, 1)").await, "NaN");
    assert!(fails("Pow(2)").await.contains("pow"));
    assert!(fails("Log(1, 2, 3)").await.contains("log"));
}

#[tokio::test]
async fn round_ceil_and_floor_take_decimal_places() {
    assert_eq!(gives("Round(2316.2562, 2)").await, "2316.26");
    assert_eq!(gives("Round(1.005, 2)").await, "1.01");
    assert_eq!(gives("Round(2.5)").await, "3");
    assert_eq!(gives("Round(-2.5)").await, "-2");
    assert_eq!(gives("Round(1234.5, -2)").await, "1200");
    assert_eq!(gives("Round(1.5, 0.5)").await, "NaN");
    assert_eq!(gives("Round(1.6, 'x')").await, "2");
    assert_eq!(gives("Round(1 / 0, 2)").await, "NaN");
    assert_eq!(gives("Ceil(1.21, 1)").await, "1.3");
    assert_eq!(gives("Ceil(1.2)").await, "2");
    assert_eq!(gives("Floor(-1.21, 1)").await, "-1.3");
    assert_eq!(gives("Floor(2.7)").await, "2");
    assert!(fails("Round()").await.contains("round"));
    assert!(fails("Floor(1, 2, 3)").await.contains("floor"));
}

#[tokio::test]
async fn constrain_limits_numbers_and_arrays() {
    assert_eq!(gives("Constrain(5, 0, 10)").await, "5");
    assert_eq!(gives("Constrain(-3, 0, 10)").await, "0");
    assert_eq!(gives("Constrain(553, 0, 10)").await, "10");
    assert_eq!(gives("Constrain([-1, 5, 11], 0, 10)").await, "[0,5,10]");
    assert_eq!(gives("Constrain(5, 10, 0)").await, "NaN");
    assert_eq!(gives("Constrain('abc', 0, 10)").await, "NaN");
    assert!(fails("Constrain(5, 0)").await.contains("constrain"));
}

#[tokio::test]
async fn number_converts_values() {
    assert_eq!(gives("Number('12.5')").await, "12.5");
    assert_eq!(gives("Number(' 7 ')").await, "7");
    assert_eq!(gives("Number('0x1A')").await, "26");
    assert_eq!(gives("Number('')").await, "0");
    assert_eq!(gives("Number('abc')").await, "NaN");
    assert_eq!(gives("Number(null)").await, "0");
    assert_eq!(gives("Number(true)").await, "1");
    assert_eq!(gives("Number([1])").await, "NaN");
    assert_eq!(gives("Number({})").await, "NaN");
    assert_eq!(
        with_global(
            "Number($value)",
            Value::Date(datetime!(1996-12-10 8:00 UTC))
        )
        .await,
        "850204800000"
    );
    assert_eq!(
        with_global("Number($value)", Value::DateOnly(date!(1970 - 01 - 02))).await,
        "86400000"
    );
    assert_eq!(
        with_global("Number($value)", Value::Time(time!(1:02:03.004))).await,
        "3723004"
    );
    assert!(fails("Number()").await.contains("number"));
}

#[tokio::test]
async fn number_parses_esri_patterns() {
    assert_eq!(gives("Number('1,365', ',###')").await, "1365");
    assert_eq!(gives("Number('abc10def', 'abc##def')").await, "10");
    assert_eq!(gives("Number('10.456', '00.00##')").await, "10.456");
    assert_eq!(gives("Number('10.4', '00.00##')").await, "NaN");
    assert_eq!(gives("Number('12,12,456', ',##,###')").await, "1212456");
    assert_eq!(
        gives("Number('-12,23,345', ',##,###;-,##,###')").await,
        "-1223345"
    );
    assert_eq!(gives("Number('99.99%', '#.##%')").await, "0.9999");
    assert_eq!(gives("Number('-5', '#')").await, "-5");
    assert_eq!(gives("Number('(5)', '#;(#)')").await, "-5");
    assert_eq!(gives("Number('1,234', '#')").await, "1234");
    assert_eq!(gives("Number('12,34', '#')").await, "NaN");
    assert_eq!(gives("Number('1,365.5', ',###')").await, "NaN");
    assert_eq!(gives("Number('5', 'x#')").await, "NaN");
    assert_eq!(gives("Number(5, 'x#')").await, "5");
    assert!(fails("Number('7', 1)").await.contains("pattern"));
    assert!(
        fails("Number('1', ',,###')")
            .await
            .contains("empty digit group")
    );
}

#[tokio::test]
async fn product_multiplies_numbers_or_an_array() {
    assert_eq!(gives("Product([1, 2, 3])").await, "6");
    assert_eq!(gives("Product([])").await, "1");
    assert_eq!(gives("Product([[1, 2], [3, 1]])").await, "NaN");
    assert_eq!(gives("Product(1, 1, 1, 1, 1)").await, "1");
    assert_eq!(gives("Product([{'a': 10}])").await, "NaN");
    assert_eq!(gives("Product()").await, "1");
}

#[tokio::test]
async fn random_stays_in_the_unit_interval() {
    let draws = run("var r = []; for (var i = 0; i < 200; i++) { r[i] = Random() } r").await;
    let Value::Array(draws) = draws else {
        panic!("Random draws are not an array");
    };
    let draws: Vec<f64> = lock(&draws)
        .iter()
        .map(|draw| match draw {
            Value::Number(number) => *number,
            other => panic!("Random gave {other:?}"),
        })
        .collect();
    assert!(draws.iter().all(|draw| (0.0..1.0).contains(draw)));
    assert!(draws.iter().any(|draw| *draw != draws[0]));
    assert!(fails("Random(1)").await.contains("random"));
}

#[tokio::test]
async fn sign_keeps_negative_zero() {
    assert_eq!(gives("Sign(1)").await, "1");
    assert_eq!(gives("Sign(-3.2)").await, "-1");
    assert_eq!(gives("Sign(-1 / 0)").await, "-1");
    assert_eq!(gives("Sign('hello')").await, "NaN");
    assert_eq!(gives("Sign(0)").await, "0");
    assert_eq!(gives("1 / Sign(0)").await, "Infinity");
    assert_eq!(gives("1 / Sign(-0)").await, "-Infinity");
}

#[tokio::test]
async fn statistics_take_numbers_or_one_array() {
    assert_eq!(gives("Average([0, 5, 10])").await, "5");
    assert_eq!(gives("Average(0, 5, 10)").await, "5");
    assert_eq!(gives("Mean([1, 2, 3, 4, 5, 6, 7, 8, 9])").await, "5");
    assert_eq!(gives("Mean(1, 2, 3, 4, 5, 6, 7, 8, 9)").await, "5");
    assert_eq!(gives("Max([23, 56, 89])").await, "89");
    assert_eq!(gives("Max(23, 5, 120, 43, 9)").await, "120");
    assert_eq!(gives("Min([23, 56, 89])").await, "23");
    assert_eq!(gives("Min(23, 5, 120, 43, 9)").await, "5");
    assert_eq!(gives("Sum([23, 56, 89, 12, 45, 78])").await, "303");
    assert_eq!(gives("Sum(23, 56, 89, 12, 45, 78)").await, "303");
    assert_eq!(gives("Stdev([23, 56, 89, 12, 45, 78])").await, "27.5");
    assert_eq!(gives("Stdev(23, 56, 89, 12, 45, 78)").await, "27.5");
    assert_eq!(gives("Variance([12, 23, 45, 56, 78, 89])").await, "756.25");
    assert_eq!(gives("Variance(12, 23, 45, 56, 78, 89)").await, "756.25");
}

#[tokio::test]
async fn statistics_of_empty_and_odd_input() {
    assert_eq!(gives("Sum()").await, "0");
    assert_eq!(gives("Sum([])").await, "0");
    assert_eq!(gives("Max()").await, "-Infinity");
    assert_eq!(gives("Min([])").await, "Infinity");
    assert_eq!(gives("Average([])").await, "NaN");
    assert_eq!(gives("Max(1, 0 / 0, 3)").await, "NaN");
    assert_eq!(gives("Min(0 / 0, 1)").await, "NaN");
    assert_eq!(gives("Sum('1', 2, null)").await, "3");
    assert_eq!(gives("Sum([[1, 2]])").await, "NaN");
    assert_eq!(gives("Sum(5)").await, "5");
}
