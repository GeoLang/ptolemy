// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::collections::HashMap;
use std::sync::Arc;

use ptolemy_arcade::Value;
use ptolemy_arcade::value::{Feature, FeatureClass, SpatialReference};
use ptolemy_core::GeometryType;
use ptolemy_core::schema::{
    CodedValue, Domain, DomainConstraint, DomainFieldType, FieldDef, Subtype, Subtypes,
};
use serde_json::json;
use uuid::Uuid;

use crate::common::{evaluate_with, globals, shown};

fn coded(name: &str, codes: &[(i64, &str)]) -> Domain {
    let values = codes
        .iter()
        .map(|(code, label)| CodedValue {
            code: json!(code),
            name: label.to_string(),
        })
        .collect();
    Domain::new(
        Uuid::now_v7(),
        name.into(),
        DomainFieldType::Integer,
        DomainConstraint::Coded(values),
    )
    .unwrap()
}

fn pole(kind: i64, material: i64) -> Value {
    let all_materials = coded("materials", &[(1, "Wood"), (2, "Steel"), (3, "Concrete")]);
    let steel_only = coded("steel", &[(2, "Steel")]);
    let fields: Vec<FieldDef> = serde_json::from_value(json!([
        {"name": "kind", "field_type": "integer", "required": true},
        {"name": "material", "field_type": "integer", "required": false,
         "domain": "materials", "alias": "Material"},
    ]))
    .unwrap();
    let subtype = |code: i32, name: &str, assignments: HashMap<String, Uuid>| Subtype {
        code,
        name: name.into(),
        default_values: serde_json::Map::new(),
        domain_assignments: assignments,
    };
    let class = FeatureClass {
        dataset_id: Uuid::nil(),
        fields,
        domains: vec![all_materials, steel_only.clone()],
        subtypes: Some(Subtypes {
            field: "kind".into(),
            default_code: Some(1),
            subtypes: vec![
                subtype(1, "Distribution", HashMap::new()),
                subtype(
                    2,
                    "Transmission",
                    HashMap::from([("material".to_string(), steel_only.id)]),
                ),
            ],
        }),
        geometry_type: GeometryType::Point,
        spatial_reference: SpatialReference::Wkid(4326),
    };
    Value::Feature(Arc::new(Feature {
        id: Some(Uuid::parse_str("018f3a2b-7c4d-7e1f-8a9b-0c1d2e3f4a5b").unwrap()),
        attributes: vec![
            ("kind".into(), Value::Number(kind as f64)),
            ("material".into(), Value::Number(material as f64)),
        ],
        geometry: None,
        class: Some(Arc::new(class)),
    }))
}

async fn on_pole(source: &str, feature: Value) -> String {
    let globals = globals().with("$feature", feature);
    shown(&evaluate_with(source, &globals).await.unwrap())
}

#[tokio::test]
async fn domain_reads_the_subtype_assignment_before_the_field_domain() {
    assert_eq!(
        on_pole("Domain($feature, 'material').name", pole(1, 1)).await,
        "\"materials\""
    );
    assert_eq!(
        on_pole("Domain($feature, 'MATERIAL')", pole(2, 2)).await,
        "{\"type\":\"codedValue\",\"name\":\"steel\",\"dataType\":\"esriFieldTypeInteger\",\"codedValues\":[{\"name\":\"Steel\",\"code\":2}]}"
    );
    assert_eq!(on_pole("Domain($feature, 'kind')", pole(1, 1)).await, "");
}

#[tokio::test]
async fn domain_name_and_code_translate_coded_values() {
    assert_eq!(
        on_pole("DomainName($feature, 'material')", pole(1, 3)).await,
        "\"Concrete\""
    );
    assert_eq!(
        on_pole("DomainName($feature, 'material', 2)", pole(1, 3)).await,
        "\"Steel\""
    );
    assert_eq!(
        on_pole("DomainName($feature, 'material', 3, 2)", pole(1, 3)).await,
        ""
    );
    assert_eq!(
        on_pole("DomainCode($feature, 'material', 'Wood')", pole(1, 3)).await,
        "1"
    );
}

#[tokio::test]
async fn subtype_functions_read_the_feature_subtype() {
    assert_eq!(on_pole("SubtypeCode($feature)", pole(2, 2)).await, "2");
    assert_eq!(
        on_pole("SubtypeName($feature)", pole(2, 2)).await,
        "\"Transmission\""
    );
    assert_eq!(
        on_pole("Subtypes($feature)", pole(1, 1)).await,
        "{\"subtypeField\":\"kind\",\"subtypes\":[{\"name\":\"Distribution\",\"code\":1},{\"name\":\"Transmission\",\"code\":2}]}"
    );
}

#[tokio::test]
async fn schema_lists_fields_with_esri_types() {
    assert_eq!(
        on_pole(
            "var s = Schema($feature); [s.geometryType, s.fields[1].alias, s.fields[1].type, s.fields[0].nullable]",
            pole(1, 1)
        )
        .await,
        "[\"esriGeometryPoint\",\"Material\",\"esriFieldTypeInteger\",false]"
    );
}

#[tokio::test]
async fn global_id_reads_the_feature_id_in_esri_form() {
    assert_eq!(
        on_pole("$feature.GlobalID", pole(1, 1)).await,
        "\"{018F3A2B-7C4D-7E1F-8A9B-0C1D2E3F4A5B}\""
    );
}

#[tokio::test]
async fn feature_builds_a_feature_from_its_forms() {
    assert_eq!(
        on_pole("Feature(null, 'a', 1, 'b', 'x').b", Value::Null).await,
        "\"x\""
    );
    assert_eq!(
        on_pole("Feature(null, {'Name': 'n'}).name", Value::Null).await,
        "\"n\""
    );
    assert_eq!(
        on_pole("Feature('{\"attributes\": {\"v\": 2}}').v", Value::Null).await,
        "2"
    );
    assert_eq!(
        on_pole(
            "Geometry(Feature({'geometry': {'x': 1, 'y': 2}, 'attributes': {}})).y",
            Value::Null
        )
        .await,
        "2"
    );
    assert_eq!(on_pole("Expects($feature, 'kind')", pole(1, 1)).await, "");
}
