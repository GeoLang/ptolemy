// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

use ptolemy_arcade::Value;
use ptolemy_arcade::value::Feature;

use crate::common::{evaluate_with, fails, gives, globals, shown};

const TOWNS: &str = "var d = Dictionary('Port Hope', 16214, 'Grafton', '<1000', 'Cobourg', 18519);";

const WEATHER: &str = "var data = {
    'interval': 1,
    'weather': {
        'precipitation': {'type': 'rain', 'value': null, 'values': [0.4, 0, 0, null, 0.1, 0.8, 1]},
        'temperature': {'value': 50, 'unit': 'f'}
    }
};";

fn feature(attributes: Vec<(&str, Value)>) -> Value {
    Value::Feature(Arc::new(Feature {
        id: None,
        attributes: attributes
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
        geometry: None,
        class: None,
    }))
}

async fn on_feature(source: &str, feature: Value) -> Result<String, String> {
    let globals = globals().with("$feature", feature);
    evaluate_with(source, &globals)
        .await
        .map(|value| shown(&value))
        .map_err(|error| error.to_string())
}

#[tokio::test]
async fn dictionary_builds_from_pairs_json_or_a_copy() {
    assert_eq!(
        gives("var d = Dictionary('field1', 1, 'field2', 2); d.field1 + d.field2").await,
        "3"
    );
    assert_eq!(gives("Dictionary()").await, "{}");
    assert_eq!(
        gives("var d = Dictionary('{\"id\": 1, \"population\": 200, \"city\": \"Spencer, ID\"}'); d.population").await,
        "200"
    );
    let input = "var inputDict = {'company': {'name': 'Esri'}, 'office': 'M123'};";
    assert_eq!(
        gives(&format!("{input} var copied = Dictionary(inputDict); copied.office = 'x'; [inputDict.company == copied.company, inputDict.office]")).await,
        "[true,\"M123\"]"
    );
    assert_eq!(
        gives(&format!("{input} var deep = Dictionary(inputDict, true); [inputDict.company == deep.company, deep.company.name]")).await,
        "[false,\"Esri\"]"
    );
    assert!(fails("Dictionary('a', 1, 'b')").await.contains("pairs"));
    assert!(fails("Dictionary(1, 2)").await.contains("pairs"));
    assert!(fails("Dictionary('[1, 2]')").await.contains("object"));
    assert!(fails("Dictionary('{nope')").await.contains("JSON"));
}

#[tokio::test]
async fn dictionary_of_a_feature_holds_its_attributes_and_geometry() {
    let town = feature(vec![
        ("name", Value::text("Grafton")),
        ("population", Value::Number(900.0)),
    ]);
    assert_eq!(
        on_feature("Dictionary($feature)", town).await.unwrap(),
        "{\"geometry\":,\"attributes\":{\"name\":\"Grafton\",\"population\":900}}"
    );
}

#[tokio::test]
async fn from_json_parses_any_json_value() {
    assert_eq!(gives("FromJSON('true')").await, "true");
    assert_eq!(gives("fromJSON('731.1')").await, "731.1");
    assert_eq!(
        gives("var d = fromJSON('{\"kids\": 3, \"adults\": 4 }'); d.kids + d.adults").await,
        "7"
    );
    assert_eq!(
        gives("fromJSON('[\"one\", 2, \"three\", false]')").await,
        "[\"one\",2,\"three\",false]"
    );
    assert_eq!(gives("fromJSON('null')").await, "");
    assert!(fails("FromJSON('{')").await.contains("JSON"));
    assert!(fails("FromJSON(1)").await.contains("FromJSON takes"));
}

#[tokio::test]
async fn count_erase_and_insert_on_a_dictionary() {
    assert_eq!(gives(&format!("{TOWNS} Count(d)")).await, "3");
    assert_eq!(
        gives(&format!("{TOWNS} var r = Erase(d, 'grafton'); [r, d]")).await,
        "[,{\"Port Hope\":16214,\"Cobourg\":18519}]"
    );
    assert_eq!(
        gives(&format!("{TOWNS} Erase(d, 'Colborne'); Count(d)")).await,
        "3"
    );
    assert_eq!(
        gives(&format!(
            "{TOWNS} var r = Insert(d, 'Colborne', 1474); [r, d]"
        ))
        .await,
        "[,{\"Port Hope\":16214,\"Grafton\":\"<1000\",\"Cobourg\":18519,\"Colborne\":1474}]"
    );
    assert_eq!(
        gives(&format!("{TOWNS} Insert(d, 'Grafton', 1200); d")).await,
        "{\"Port Hope\":16214,\"Grafton\":1200,\"Cobourg\":18519}"
    );
    assert!(fails("Erase({}, 1)").await.contains("Erase takes"));
    assert!(fails("Insert({}, 'a')").await.contains("Insert takes"));
    assert!(fails("Count({}, 1)").await.contains("Count takes"));
}

#[tokio::test]
async fn get_keys_and_get_values_follow_the_alphabetical_key_order() {
    assert_eq!(
        gives(&format!("{TOWNS} GetKeys(d)")).await,
        "[\"Cobourg\",\"Grafton\",\"Port Hope\"]"
    );
    assert_eq!(
        gives(&format!("{TOWNS} GetValues(d)")).await,
        "[18519,\"<1000\",16214]"
    );
    assert_eq!(
        gives("GetKeys({'b': 1, 'A': 2, 'c': 3})").await,
        "[\"A\",\"b\",\"c\"]"
    );
    assert_eq!(gives("GetKeys(null)").await, "[]");
    assert!(fails("GetValues([1])").await.contains("GetValues takes"));
}

#[tokio::test]
async fn has_key_ignores_case() {
    assert_eq!(
        gives(&format!("{TOWNS} HasKey(d, 'Cobourg')")).await,
        "true"
    );
    assert_eq!(
        gives(&format!("{TOWNS} HasKey(d, 'COBOURG')")).await,
        "true"
    );
    assert_eq!(
        gives(&format!("{TOWNS} HasKey(d, 'Colborne')")).await,
        "false"
    );
    assert_eq!(gives("HasKey({'a': null}, 'a')").await, "true");
    assert!(fails("HasKey([1], 0)").await.contains("HasKey takes"));
    assert!(fails("HasKey({}, 1)").await.contains("HasKey takes"));
}

#[tokio::test]
async fn has_value_needs_a_key_with_a_value() {
    assert_eq!(
        gives(&format!("{TOWNS} HasValue(d, 'Cobourg')")).await,
        "true"
    );
    assert_eq!(
        gives("HasValue(Dictionary('Port Hope', 16214, 'Cobourg', null), 'Cobourg')").await,
        "false"
    );
    assert_eq!(
        gives("HasValue(Dictionary('Port Hope', 16214), 'Cobourg')").await,
        "false"
    );
    assert_eq!(
        gives(&format!(
            "{WEATHER} HasValue(data, ['weather', 'temperature', 'value'])"
        ))
        .await,
        "true"
    );
    assert_eq!(
        gives(&format!(
            "{WEATHER} HasValue(data, ['weather', 'precipitation', 'value'])"
        ))
        .await,
        "false"
    );
    assert_eq!(
        gives(&format!(
            "{WEATHER} HasValue(data, ['weather', 'wind', 'value', 0])"
        ))
        .await,
        "false"
    );
    assert_eq!(
        gives(&format!(
            "{WEATHER} HasValue(data, ['weather', 'precipitation', 'values', 6])"
        ))
        .await,
        "true"
    );
    assert_eq!(
        gives(&format!(
            "{WEATHER} HasValue(data, ['weather', 'precipitation', 'values', 3])"
        ))
        .await,
        "false"
    );
    assert_eq!(
        gives(&format!("{WEATHER} HasValue(data, ['interval', 0])")).await,
        "false"
    );
    assert_eq!(gives("HasValue(null, 'a')").await, "false");
    assert!(fails("HasValue(5, 'a')").await.contains("HasValue takes"));
    assert!(fails("HasValue({})").await.contains("HasValue takes"));
}

#[tokio::test]
async fn has_value_on_an_array_reads_an_index_or_a_path() {
    let a = "var a = [23,4,null,36,901];";
    assert_eq!(gives(&format!("{a} HasValue(a, 4)")).await, "true");
    assert_eq!(gives(&format!("{a} HasValue(a, 5)")).await, "false");
    assert_eq!(gives(&format!("{a} HasValue(a, 2)")).await, "false");
    assert_eq!(gives(&format!("{a} HasValue(a, -1)")).await, "true");
    assert_eq!(gives(&format!("{a} HasValue(a, 0.5)")).await, "false");
    let nested = "var a = [23,4,[0,0,1,1,0],36,901];";
    assert_eq!(
        gives(&format!("{nested} HasValue(a, [2, 4])")).await,
        "true"
    );
    assert_eq!(
        gives(&format!("{nested} HasValue(a, [2, 10])")).await,
        "false"
    );
    assert_eq!(
        gives(&format!("{nested} HasValue(a, [10, 5])")).await,
        "false"
    );
    assert_eq!(
        gives(&format!(
            "{WEATHER} var a = [data]; HasValue(a, [0, 'weather', 'precipitation', 'values', 6])"
        ))
        .await,
        "true"
    );
}

#[tokio::test]
async fn default_value_replaces_null_and_empty_text() {
    assert_eq!(gives("DefaultValue(null, 'none')").await, "\"none\"");
    assert_eq!(gives("DefaultValue('', 'none')").await, "\"none\"");
    assert_eq!(gives("DefaultValue(0, 'none')").await, "0");
    assert_eq!(
        gives("DefaultValue({'time': 5}, 'time', 'No time logged')").await,
        "5"
    );
    assert_eq!(
        gives("DefaultValue({'time': ''}, 'time', 'No time logged')").await,
        "\"No time logged\""
    );
    assert_eq!(
        gives("DefaultValue({'time': ''}, 'conditions', 'n/a')").await,
        "\"n/a\""
    );
    assert_eq!(
        gives(&format!(
            "{WEATHER} DefaultValue(data, ['weather', 'temperature', 'value'], 0)"
        ))
        .await,
        "50"
    );
    assert_eq!(
        gives(&format!(
            "{WEATHER} DefaultValue(data, ['weather', 'precipitation', 'value'], 0)"
        ))
        .await,
        "0"
    );
    assert_eq!(
        gives(&format!(
            "{WEATHER} DefaultValue(data, ['weather', 'wind', 'value'], 'n/a')"
        ))
        .await,
        "\"n/a\""
    );
    assert_eq!(
        gives(&format!(
            "{WEATHER} DefaultValue(data, ['weather', 'precipitation', 'values', 3], 0)"
        ))
        .await,
        "0"
    );
    assert_eq!(gives("DefaultValue(null, 'a', 1)").await, "1");
    assert!(
        fails("DefaultValue('text', 0, 1)")
            .await
            .contains("DefaultValue takes")
    );
    assert!(
        fails("DefaultValue(1)")
            .await
            .contains("DefaultValue takes")
    );
}

#[tokio::test]
async fn default_value_on_an_array_reads_an_index_or_a_path() {
    let a = "var a = [23,4,null,36,901];";
    assert_eq!(
        gives(&format!("{a} DefaultValue(a, 4, 'No data')")).await,
        "901"
    );
    assert_eq!(
        gives(&format!("{a} DefaultValue(a, 5, 'No data')")).await,
        "\"No data\""
    );
    assert_eq!(
        gives(&format!("{a} DefaultValue(a, 2, 'No data')")).await,
        "\"No data\""
    );
    let nested = "var a = [23,4,[0,0,1,1,0],36,901];";
    assert_eq!(
        gives(&format!("{nested} DefaultValue(a, [2, 3], 'No data')")).await,
        "1"
    );
    assert_eq!(
        gives(&format!("{nested} DefaultValue(a, [2, 10], 'No data')")).await,
        "\"No data\""
    );
    assert_eq!(
        gives(&format!("{nested} DefaultValue(a, [10, 3], 'No data')")).await,
        "\"No data\""
    );
    assert_eq!(
        gives(&format!("{WEATHER} var a = [data]; DefaultValue(a, [0, 'weather', 'precipitation', 'values', 6], 'No data')")).await,
        "1"
    );
}

#[tokio::test]
async fn feature_attributes_are_read_without_regard_to_case() {
    let town = || {
        feature(vec![
            ("Population", Value::Number(900.0)),
            ("Notes", Value::text("")),
            ("Mayor", Value::Null),
        ])
    };
    assert_eq!(
        on_feature("HasKey($feature, 'population')", town())
            .await
            .unwrap(),
        "true"
    );
    assert_eq!(
        on_feature("HasKey($feature, 'mayor')", town())
            .await
            .unwrap(),
        "true"
    );
    assert_eq!(
        on_feature("HasKey($feature, 'temp')", town())
            .await
            .unwrap(),
        "false"
    );
    assert_eq!(
        on_feature("HasValue($feature, 'POPULATION')", town())
            .await
            .unwrap(),
        "true"
    );
    assert_eq!(
        on_feature("HasValue($feature, 'mayor')", town())
            .await
            .unwrap(),
        "false"
    );
    assert_eq!(
        on_feature("HasValue($feature, 'temp')", town())
            .await
            .unwrap(),
        "false"
    );
    assert_eq!(
        on_feature("DefaultValue($feature, 'population', 'n/a')", town())
            .await
            .unwrap(),
        "900"
    );
    assert_eq!(
        on_feature("DefaultValue($feature, 'notes', 'n/a')", town())
            .await
            .unwrap(),
        "\"n/a\""
    );
    assert_eq!(
        on_feature("DefaultValue($feature, 'temp', 'n/a')", town())
            .await
            .unwrap(),
        "\"n/a\""
    );
}

#[tokio::test]
async fn feature_attributes_that_differ_only_in_case_raise() {
    let twins = || feature(vec![("name", Value::text("a")), ("NAME", Value::text("b"))]);
    for source in [
        "HasKey($feature, 'name')",
        "HasValue($feature, 'name')",
        "DefaultValue($feature, 'name', 'n/a')",
        "Dictionary($feature)",
    ] {
        let error = on_feature(source, twins()).await.unwrap_err();
        assert!(error.contains("two attributes"), "{source}: {error}");
    }
}
