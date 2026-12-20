// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_arcade::Value;
use ptolemy_arcade::value::to_text;
use time::macros::{date, datetime, time};
use uuid::{Uuid, Variant};

use crate::common::{evaluate_with, fails, gives, globals, run};

async fn formatted(value: Value, format: &str) -> String {
    let globals = globals().with("$value", value);
    let result = evaluate_with(&format!("Text($value, '{format}')"), &globals)
        .await
        .unwrap_or_else(|e| panic!("{format}: {e}"));
    to_text(&result).unwrap_or_else(|e| panic!("{format}: {e}"))
}

#[tokio::test]
async fn concatenate_joins_values_and_arrays() {
    assert_eq!(
        gives("Concatenate(['red', 'blue', 'green'], '/')").await,
        "\"red/blue/green\""
    );
    assert_eq!(gives("Concatenate(['a', 'b'])").await, "\"ab\"");
    assert_eq!(gives("Concatenate('#', 41, 69, 'E1')").await, "\"#4169E1\"");
    assert_eq!(gives("Concatenate('a', null, true)").await, "\"atrue\"");
    assert_eq!(gives("Concatenate()").await, "\"\"");
    assert_eq!(
        gives("Concatenate([1, 2.5], ', ', '0.00')").await,
        "\"1.00, 2.50\""
    );
    assert!(
        fails("Concatenate([1], ',', '0', 'x')")
            .await
            .contains("Concatenate")
    );
}

#[tokio::test]
async fn count_gives_the_number_of_characters() {
    assert_eq!(gives("Count('Graham County')").await, "13");
    assert_eq!(gives("Count('')").await, "0");
    assert_eq!(gives("Count('héllo')").await, "5");
    assert!(fails("Count('a', 'b')").await.contains("Count"));
}

#[tokio::test]
async fn find_gives_the_position_or_minus_one() {
    assert_eq!(
        gives("Find('380', 'Esri, 380 New York Street', 0)").await,
        "6"
    );
    assert_eq!(gives("Find('380', 'Esri, 380 New York Street')").await, "6");
    assert_eq!(gives("Find('s', 'sass', 1)").await, "2");
    assert_eq!(gives("Find('z', 'abc')").await, "-1");
    assert_eq!(gives("Find('a', 'abc', -4)").await, "0");
    assert_eq!(gives("Find('c', 'ébc')").await, "2");
    assert!(fails("Find('a', 'abc', 'x')").await.contains("Find"));
    assert!(fails("Find('a')").await.contains("Find"));
}

#[tokio::test]
async fn from_char_code_and_from_code_point_build_text() {
    assert_eq!(gives("FromCharCode(88, 89, 90)").await, "\"XYZ\"");
    assert_eq!(gives("FromCharCode(55356, 57097)").await, "\"🌉\"");
    assert_eq!(gives("FromCodePoint(88, 89, 90)").await, "\"XYZ\"");
    assert_eq!(gives("FromCodePoint(127753)").await, "\"🌉\"");
    assert!(fails("FromCharCode(70000)").await.contains("65535"));
    assert!(fails("FromCharCode(55356)").await.contains("surrogate"));
    assert!(
        fails("FromCodePoint(55356)")
            .await
            .contains("FromCodePoint")
    );
    assert!(fails("FromCodePoint(-1)").await.contains("FromCodePoint"));
    assert!(fails("FromCharCode()").await.contains("FromCharCode"));
}

async fn generated_uuid(source: &str, open: &str, close: &str, length: usize) -> Uuid {
    let Value::Text(text) = run(source).await else {
        panic!("{source} did not give text");
    };
    let inner = text
        .strip_prefix(open)
        .and_then(|rest| rest.strip_suffix(close))
        .unwrap_or_else(|| panic!("{source} gave {text}"));
    assert_eq!(inner.len(), length, "{source} gave {text}");
    Uuid::try_parse(inner).unwrap_or_else(|e| panic!("{source} gave {text}: {e}"))
}

#[tokio::test]
async fn guid_gives_a_random_version_4_uuid_in_each_format() {
    let uuids = [
        generated_uuid("Guid()", "{", "}", 36).await,
        generated_uuid("Guid('digits')", "", "", 32).await,
        generated_uuid("Guid('digits-hyphen')", "", "", 36).await,
        generated_uuid("Guid('Digits-Hyphen-Braces')", "{", "}", 36).await,
        generated_uuid("Guid('digits-hyphen-parentheses')", "(", ")", 36).await,
    ];
    for uuid in uuids {
        assert_eq!(uuid.get_version_num(), 4);
        assert_eq!(uuid.get_variant(), Variant::RFC4122);
    }
    assert_ne!(uuids[0], uuids[1]);
    assert!(fails("Guid('hex')").await.contains("digits-hyphen"));
}

#[tokio::test]
async fn left_right_and_mid_take_characters() {
    assert_eq!(gives("Left('the quick brown fox', 3)").await, "\"the\"");
    assert_eq!(gives("Right('the quick brown fox', 3)").await, "\"fox\"");
    assert_eq!(gives("Mid('the quick brown fox', 4, 5)").await, "\"quick\"");
    assert_eq!(gives("Mid('the quick brown fox', 16)").await, "\"fox\"");
    assert_eq!(gives("Left('abc', 10)").await, "\"abc\"");
    assert_eq!(gives("Left('abc', -1)").await, "\"\"");
    assert_eq!(gives("Right('abc', 0)").await, "\"\"");
    assert_eq!(gives("Right('abc', 10)").await, "\"abc\"");
    assert_eq!(gives("Mid(12345, 1, 2)").await, "\"23\"");
    assert_eq!(gives("Left(null, 2)").await, "\"\"");
    assert!(fails("Left('abc', 'two')").await.contains("Left"));
    assert!(fails("Mid('abc')").await.contains("Mid"));
}

#[tokio::test]
async fn lower_upper_and_trim() {
    assert_eq!(gives("Lower('HELLO')").await, "\"hello\"");
    assert_eq!(gives("Upper('Hello')").await, "\"HELLO\"");
    assert_eq!(gives("Trim('   hello world')").await, "\"hello world\"");
    assert_eq!(gives("Trim(' both ')").await, "\"both\"");
    assert_eq!(gives("Upper(null)").await, "\"\"");
    assert!(fails("Lower('a', 'b')").await.contains("Lower"));
}

#[tokio::test]
async fn proper_capitalizes_every_word_or_the_first() {
    assert_eq!(
        gives("Proper('the quick brown fox', 'everyword')").await,
        "\"The Quick Brown Fox\""
    );
    assert_eq!(gives("Proper('the QUICK fox')").await, "\"The Quick Fox\"");
    assert_eq!(
        gives("Proper('the QUICK fox', 'firstword')").await,
        "\"The quick fox\""
    );
    assert_eq!(gives("Proper('1st o\\'neil')").await, "\"1St O'neil\"");
    assert!(fails("Proper('a', 'lastword')").await.contains("firstword"));
}

#[tokio::test]
async fn replace_changes_all_or_the_first_occurrence() {
    assert_eq!(
        gives("Replace('the quick brown fox', 'brown', 'red')").await,
        "\"the quick red fox\""
    );
    assert_eq!(gives("Replace('aaa', 'a', 'b')").await, "\"bbb\"");
    assert_eq!(gives("Replace('aaa', 'a', 'b', false)").await, "\"baa\"");
    assert_eq!(gives("Replace('aaa', '', 'b')").await, "\"aaa\"");
    assert!(fails("Replace('aaa', 'a')").await.contains("Replace"));
}

#[tokio::test]
async fn split_honours_the_limit_and_the_remove_empty_flag() {
    assert_eq!(
        gives("Split('red,green,blue,orange', ',', 2)").await,
        "[\"red\",\"green\"]"
    );
    assert_eq!(
        gives("Split('a  b c', ' ', -1, true)").await,
        "[\"a\",\"b\",\"c\"]"
    );
    assert_eq!(
        gives("Split('a  b c', ' ')").await,
        "[\"a\",\"\",\"b\",\"c\"]"
    );
    assert_eq!(gives("Split(',a,,b', ',', 1, true)").await, "[\"a\"]");
    assert_eq!(gives("Split('abc', '')").await, "[\"a\",\"b\",\"c\"]");
    assert_eq!(gives("Split('', ',')").await, "[\"\"]");
    assert_eq!(gives("Split('a,b', ',', 0)").await, "[]");
    assert!(fails("Split('a,b', ',', 'x')").await.contains("Split"));
    assert!(fails("Split('a,b')").await.contains("Split"));
}

#[tokio::test]
async fn standardize_guid_rewrites_any_guid_form() {
    assert_eq!(
        gives("StandardizeGuid('{4e6f776d-c298-4b4b-86a4-57103b4d0f4a}', 'digits')").await,
        "\"4e6f776dc2984b4b86a457103b4d0f4a\""
    );
    assert_eq!(
        gives("StandardizeGuid('{4e6f776d-c298-4b4b-86a4-57103b4d0f4a}', 'digits-hyphen')").await,
        "\"4e6f776d-c298-4b4b-86a4-57103b4d0f4a\""
    );
    assert_eq!(
        gives("StandardizeGuid('4E6F776DC2984B4B86A457103B4D0F4A', 'digits-hyphen-braces')").await,
        "\"{4E6F776D-C298-4B4B-86A4-57103B4D0F4A}\""
    );
    assert_eq!(
        gives(
            "StandardizeGuid('4e6f776d-c298-4b4b-86a4-57103b4d0f4a', 'digits-hyphen-parentheses')"
        )
        .await,
        "\"(4e6f776d-c298-4b4b-86a4-57103b4d0f4a)\""
    );
    assert_eq!(
        gives("StandardizeGuid('not a guid', 'digits')").await,
        "\"\""
    );
    assert_eq!(gives("StandardizeGuid(null, 'digits')").await, "\"\"");
    assert!(
        fails("StandardizeGuid('4e6f776dc2984b4b86a457103b4d0f4a', 'hex')")
            .await
            .contains("StandardizeGuid")
    );
    assert!(
        fails("StandardizeGuid('x')")
            .await
            .contains("StandardizeGuid")
    );
}

#[tokio::test]
async fn text_without_a_format_converts_any_value() {
    assert_eq!(gives("Text(1.5)").await, "\"1.5\"");
    assert_eq!(gives("Text(true)").await, "\"true\"");
    assert_eq!(gives("Text(null)").await, "\"\"");
    assert_eq!(gives("Text([1, 'a'])").await, r#""[1,\"a\"]""#);
    assert_eq!(gives("Text('kept', '0.00')").await, "\"kept\"");
    assert!(fails("Text()").await.contains("Text"));
}

#[tokio::test]
async fn text_formats_numbers_with_esri_patterns() {
    assert_eq!(gives("Text(123, '0000')").await, "\"0123\"");
    assert_eq!(gives("Text(123, '00')").await, "\"23\"");
    assert_eq!(gives("Text(1234, '#,###')").await, "\"1,234\"");
    assert_eq!(
        gives("Text(12345678.123, '#,###.00')").await,
        "\"12,345,678.12\""
    );
    assert_eq!(gives("Text(1234.55, '$#,###.00')").await, "\"$1,234.55\"");
    assert_eq!(gives("Text(1.236, '#.00')").await, "\"1.24\"");
    assert_eq!(gives("Text(1234.5678, '#,##0.00#')").await, "\"1,234.568\"");
    assert_eq!(
        gives("Text(-2, 'Floor #;Basement #')").await,
        "\"Basement 2\""
    );
    assert_eq!(gives("Text(2, 'Floor #;Basement #')").await, "\"Floor 2\"");
    assert_eq!(gives("Text(0.3, '#%')").await, "\"30%\"");
}

#[tokio::test]
async fn text_number_patterns_round_pad_and_sign() {
    assert_eq!(gives("Text(2.5, '#')").await, "\"3\"");
    assert_eq!(gives("Text(1.005, '0.00')").await, "\"1.01\"");
    assert_eq!(gives("Text(9.996, '#.00')").await, "\"10.00\"");
    assert_eq!(gives("Text(9.996, '0.00')").await, "\"0.00\"");
    assert_eq!(gives("Text(0.5, '#.##')").await, "\"0.5\"");
    assert_eq!(gives("Text(3, '0.0#')").await, "\"3.0\"");
    assert_eq!(gives("Text(-1234.5, '#,##0.0')").await, "\"-1,234.5\"");
    assert_eq!(gives("Text(-5, '0;(0)')").await, "\"(5)\"");
    assert_eq!(gives("Text(1234567, '#,##,##0')").await, "\"12,34,567\"");
    assert_eq!(
        gives("Text(1e21, '#,###')").await,
        "\"1,000,000,000,000,000,000,000\""
    );
    assert!(fails("Text(5, 'none')").await.contains("none"));
    assert!(fails("Text(5, '0.0E0')").await.contains("exponent"));
}

#[tokio::test]
async fn text_formats_dates_with_esri_patterns() {
    let moment = Value::Date(datetime!(2023-09-14 10:04:49.123 UTC));
    assert_eq!(
        formatted(moment.clone(), "ddd, MMM D, Y h:mm:ss A ZZZZ").await,
        "Thu, Sep 14, 2023 10:04:49 AM UTC"
    );
    let cases = [
        ("D DD DDD", "14 14 257"),
        ("d ddd dddd", "4 Thu Thursday"),
        ("M MM MMM MMMM", "9 09 Sep September"),
        ("Y YY YYYY", "2023 23 2023"),
        ("Q", "3"),
        ("H HH h hh", "10 10 10 10"),
        ("m mm s ss SSS", "4 04 49 49 123"),
        ("A a", "AM AM"),
        (
            "Z|ZZ|ZZZ|ZZZZ|ZZZZZ",
            "+0|+00:00|+0000|UTC|Coordinated Universal Time",
        ),
        ("X x", "1694685889 1694685889123"),
        ("[Day] D [of] MMMM", "Day 14 of September"),
        ("YYYY-MM-DD[T]HH:mm", "2023-09-14T10:04"),
        ("[open D", "[open 14"),
    ];
    for (format, expected) in cases {
        assert_eq!(
            formatted(moment.clone(), format).await,
            expected,
            "{format}"
        );
    }
    let evening = Value::Date(datetime!(2016-10-25 20:43:07 UTC));
    assert_eq!(
        formatted(evening.clone(), "dddd, MMMM D, Y @ h:m:s").await,
        "Tuesday, October 25, 2016 @ 8:43:7"
    );
    assert_eq!(formatted(evening, "hh A").await, "08 PM");
    let midnight = Value::Date(datetime!(2026-01-04 00:00:00 UTC));
    assert_eq!(formatted(midnight, "h A d").await, "12 AM 7");
}

#[tokio::test]
async fn text_formats_date_only_and_time() {
    assert_eq!(
        formatted(Value::DateOnly(date!(2024 - 02 - 29)), "MMMM D, Y").await,
        "February 29, 2024"
    );
    assert_eq!(
        formatted(Value::Time(time!(13:05:09)), "h:mm:ss A").await,
        "1:05:09 PM"
    );
}

#[tokio::test]
async fn to_char_code_and_to_code_point_read_utf16() {
    assert_eq!(gives("ToCharCode('XYZ')").await, "88");
    assert_eq!(gives("ToCharCode('XYZ', 1)").await, "89");
    assert_eq!(gives("ToCharCode('\\uFFFF\\uFFFE')").await, "65535");
    assert_eq!(gives("ToCharCode('🌉')").await, "55356");
    assert_eq!(gives("ToCharCode('🌉', 1)").await, "57097");
    assert_eq!(gives("ToCodePoint('XYZ')").await, "88");
    assert_eq!(gives("ToCodePoint('XYZ', 1)").await, "89");
    assert_eq!(gives("ToCodePoint('🌉')").await, "127753");
    assert_eq!(gives("ToCodePoint('🌉', 1)").await, "57097");
    assert!(run("ToCharCode('')").await.is_null());
    assert!(run("ToCodePoint('')").await.is_null());
    assert!(fails("ToCharCode('abc', 3)").await.contains("outside"));
    assert!(fails("ToCodePoint('abc', -1)").await.contains("outside"));
}

#[tokio::test]
async fn to_hex_gives_lower_case_hexadecimal() {
    assert_eq!(gives("ToHex(100)").await, "\"64\"");
    assert_eq!(
        gives(
            "var r = ToHex(65); var g = ToHex(105); var b = ToHex(225); Concatenate('#', r, g, b)"
        )
        .await,
        "\"#4169e1\""
    );
    assert_eq!(gives("ToHex(-255)").await, "\"-ff\"");
    assert_eq!(gives("ToHex(0)").await, "\"0\"");
    assert!(fails("ToHex(1.5)").await.contains("integer"));
    assert!(fails("ToHex('x')").await.contains("integer"));
}

#[tokio::test]
async fn url_encode_escapes_text_and_dictionaries() {
    assert_eq!(
        gives(
            "var urlsource = 'arcgis-survey123://?';
             var params = { itemID: '36ff9e8c13e042a58cfce4ad87f55d19', center: '43.567,-117.380' };
             return urlsource + UrlEncode(params);"
        )
        .await,
        "\"arcgis-survey123://?center=43.567%2C-117.380&itemID=36ff9e8c13e042a58cfce4ad87f55d19\""
    );
    assert_eq!(
        gives("UrlEncode('a b&c/é~')").await,
        "\"a%20b%26c%2F%C3%A9~\""
    );
    assert_eq!(gives("UrlEncode({'k': null})").await, "\"k=\"");
    assert_eq!(gives("UrlEncode(null)").await, "\"\"");
}
