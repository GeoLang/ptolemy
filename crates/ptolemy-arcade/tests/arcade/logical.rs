// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

use ptolemy_arcade::Value;
use ptolemy_arcade::value::Feature;
use time::macros::datetime;

use crate::common::{evaluate_with, fails, gives, globals, shown};

#[tokio::test]
async fn boolean_converts_text_and_numbers() {
    assert_eq!(gives("Boolean('true')").await, "true");
    assert_eq!(gives("Boolean('TRUE')").await, "true");
    assert_eq!(gives("Boolean('hello')").await, "false");
    assert_eq!(gives("Boolean(0)").await, "false");
    assert_eq!(gives("Boolean(1)").await, "true");
    assert_eq!(gives("Boolean(0 / 0)").await, "false");
    assert_eq!(gives("Boolean(null)").await, "false");
    assert_eq!(gives("Boolean([1])").await, "false");
    assert!(fails("Boolean()").await.contains("boolean"));
    assert!(fails("Boolean(1, 2)").await.contains("boolean"));
}

#[tokio::test]
async fn decode_matches_strictly_and_falls_back_to_the_default() {
    let land_use = "Decode(code, 1, 'Residential', 2, 'Commercial', 3, 'Mixed', 'Other')";
    assert_eq!(
        gives(&format!("var code = 2; {land_use}")).await,
        "\"Commercial\""
    );
    assert_eq!(
        gives(&format!("var code = 9; {land_use}")).await,
        "\"Other\""
    );
    assert_eq!(
        gives(&format!("var code = '1'; {land_use}")).await,
        "\"Other\""
    );
    assert_eq!(gives("Decode(1, 'only default')").await, "\"only default\"");
    assert_eq!(
        gives("Decode(null, null, 'empty', 'full')").await,
        "\"empty\""
    );
    assert!(fails("Decode(1)").await.to_lowercase().contains("decode"));
    assert!(
        fails("Decode(1, 1, 'a')")
            .await
            .to_lowercase()
            .contains("decode")
    );
}

#[tokio::test]
async fn equals_compares_without_coercion() {
    assert_eq!(gives("Equals(1, '1')").await, "false");
    assert_eq!(
        gives("var testVal = 'test'; Equals(testVal, 'test')").await,
        "true"
    );
    assert_eq!(
        gives("var a = [5]; var b = [5]; Equals(a, b)").await,
        "false"
    );
    assert_eq!(gives("var a = [5]; Equals(a, a)").await, "true");
    assert_eq!(gives("Equals(null, null)").await, "true");
    assert_eq!(gives("Equals(0 / 0, 0 / 0)").await, "false");
    assert!(fails("Equals(1)").await.contains("equals"));
}

#[tokio::test]
async fn iif_needs_a_boolean_condition() {
    let example = "IIf(population < 1000000, 'below', 'above')";
    assert_eq!(
        gives(&format!("var population = 5000; {example}")).await,
        "\"below\""
    );
    assert_eq!(
        gives(&format!("var population = 2000000; {example}")).await,
        "\"above\""
    );
    assert!(fails("IIf(1, 'a', 'b')").await.contains("Boolean"));
    assert!(fails("IIf('true', 'a', 'b')").await.contains("Boolean"));
    assert!(fails("IIf(true, 'a')").await.to_lowercase().contains("iif"));
}

#[tokio::test]
async fn is_empty_counts_null_and_empty_text() {
    assert_eq!(gives("IsEmpty(null)").await, "true");
    assert_eq!(gives("IsEmpty('')").await, "true");
    assert_eq!(gives("IsEmpty(' ')").await, "false");
    assert_eq!(gives("IsEmpty('hello world')").await, "false");
    assert_eq!(gives("IsEmpty(0)").await, "false");
    assert_eq!(gives("IsEmpty([])").await, "false");
    assert_eq!(gives("IsEmpty({})").await, "false");
    assert!(fails("IsEmpty()").await.contains("isempty"));
    assert!(fails("IsEmpty(1, 'yes')").await.contains("isempty"));
}

#[tokio::test]
async fn is_empty_checks_containers_when_asked() {
    assert_eq!(gives("IsEmpty([], true)").await, "true");
    assert_eq!(gives("IsEmpty([1, null, 3], true)").await, "false");
    assert_eq!(gives("IsEmpty({}, true)").await, "true");
    assert_eq!(gives("IsEmpty({'a': ''}, true)").await, "false");
    assert_eq!(gives("IsEmpty([], false)").await, "false");
    assert_eq!(gives("IsEmpty('', true)").await, "true");

    let feature = |attributes: Vec<(String, Value)>| {
        let feature = Value::Feature(Arc::new(Feature {
            id: None,
            attributes,
            geometry: None,
            class: None,
        }));
        globals().with("$feature", feature)
    };
    let empty = evaluate_with("IsEmpty($feature, true)", &feature(vec![]))
        .await
        .unwrap();
    assert_eq!(shown(&empty), "true");
    let named = feature(vec![("name".into(), Value::Null)]);
    let full = evaluate_with("IsEmpty($feature, true)", &named)
        .await
        .unwrap();
    assert_eq!(shown(&full), "false");
}

#[tokio::test]
async fn is_nan_is_true_only_for_the_number_nan() {
    assert_eq!(gives("IsNan(0 / 0)").await, "true");
    assert_eq!(gives("IsNan((1 / 0) / (1 / 0))").await, "true");
    assert_eq!(gives("IsNan(1 / 0)").await, "false");
    assert_eq!(gives("IsNan('4')").await, "false");
    assert_eq!(gives("IsNan('abc')").await, "false");
    assert_eq!(gives("IsNan(null)").await, "false");
    assert!(fails("IsNan()").await.contains("isnan"));
}

#[tokio::test]
async fn type_of_gives_esri_type_names() {
    assert_eq!(gives("TypeOf(true)").await, "\"Boolean\"");
    assert_eq!(gives("TypeOf(1)").await, "\"Number\"");
    assert_eq!(gives("TypeOf('a')").await, "\"String\"");
    assert_eq!(gives("TypeOf([])").await, "\"Array\"");
    assert_eq!(gives("TypeOf({})").await, "\"Dictionary\"");
    assert_eq!(
        gives("function f() { return 1 } TypeOf(f)").await,
        "\"Function\""
    );
    assert_eq!(gives("TypeOf(null)").await, "\"\"");
    let dated = globals().with("$date", Value::Date(datetime!(2026-12-20 10:30 UTC)));
    let date_type = evaluate_with("TypeOf($date)", &dated).await.unwrap();
    assert_eq!(shown(&date_type), "\"Date\"");
    assert!(fails("TypeOf()").await.contains("typeof"));
}

#[tokio::test]
async fn when_returns_the_result_of_the_first_true_condition() {
    let example = "When(density < 50, 'low', density >= 50 && density < 100, 'medium', density >= 100, 'high', 'n/a')";
    assert_eq!(
        gives(&format!("var density = 10; {example}")).await,
        "\"low\""
    );
    assert_eq!(
        gives(&format!("var density = 70; {example}")).await,
        "\"medium\""
    );
    assert_eq!(
        gives(&format!("var density = 0 / 0; {example}")).await,
        "\"n/a\""
    );
    assert_eq!(gives("When(true, 'a', 1, 'b', 'c')").await, "\"a\"");
    assert!(fails("When(1, 'a', 'b')").await.contains("Boolean"));
    assert!(
        fails("When(false, 'a', 2, 'b', 'c')")
            .await
            .contains("Boolean")
    );
    assert!(
        fails("When(true, 'a')")
            .await
            .to_lowercase()
            .contains("when")
    );
    assert!(
        fails("When(false, 'a', true, 'b')")
            .await
            .to_lowercase()
            .contains("when")
    );
}
