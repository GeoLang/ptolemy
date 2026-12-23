// Comprehensive tests for ptolemy-core data types and validation logic.

use ptolemy_core::geoconvert::{geojson_to_wkb, map_wkb_coordinates, wkb_shape, wkb_to_geojson};
use ptolemy_core::schema::{
    CodedValue, DatasetWriteRules, Domain, DomainConstraint, DomainFieldType, FieldBound,
    ResolvedVersion, Subtype, Subtypes, VersionOperation, parse_date,
};
use ptolemy_core::*;
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

// ═══════════════════════════════════════════════════════════════════════════
// Schema validation tests
// ═══════════════════════════════════════════════════════════════════════════

fn sample_schema() -> DatasetSchema {
    DatasetSchema {
        dataset_id: Uuid::now_v7(),
        fields: vec![
            FieldDef {
                name: "name".into(),
                field_type: FieldType::String,
                required: true,
                alias: None,
                allowed_values: vec![],
                min: None,
                max: None,
                domain: None,
            },
            FieldDef {
                name: "population".into(),
                field_type: FieldType::Integer,
                required: false,
                alias: None,
                allowed_values: vec![],
                min: Some(FieldBound::Number(0.0)),
                max: Some(FieldBound::Number(10_000_000.0)),
                domain: None,
            },
            FieldDef {
                name: "active".into(),
                field_type: FieldType::Boolean,
                required: true,
                alias: None,
                allowed_values: vec![],
                min: None,
                max: None,
                domain: None,
            },
        ],
        geometry_rules: GeometryRules {
            allowed_types: vec!["Point".into()],
            bounds: None,
            max_vertices: Some(1000),
        },
    }
}

#[test]
fn test_validate_valid_properties() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    let props = json!({
        "name": "Test City",
        "population": 50000,
        "active": true
    });
    let errors = schema.validate_properties(fid, &props);
    assert!(errors.is_empty(), "expected no errors, got: {errors:?}");
}

#[test]
fn test_validate_missing_required_field() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    let props = json!({
        "population": 100,
        "active": true
    });
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].rule, "required");
    assert_eq!(errors[0].field, Some("name".into()));
}

#[test]
fn test_validate_null_required_field() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    let props = json!({
        "name": null,
        "active": true
    });
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].rule, "required");
}

#[test]
fn test_validate_wrong_type_string_expected() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    let props = json!({
        "name": 123,
        "active": true
    });
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].rule, "type");
    assert!(errors[0].message.contains("expected type String"));
}

#[test]
fn test_validate_wrong_type_boolean_expected() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    let props = json!({
        "name": "Test",
        "active": "yes"
    });
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].rule, "type");
    assert!(errors[0].message.contains("Boolean"));
}

#[test]
fn test_validate_integer_below_min() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    let props = json!({
        "name": "Negative City",
        "population": -5,
        "active": true
    });
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].rule, "min");
}

#[test]
fn test_validate_integer_above_max() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    let props = json!({
        "name": "Mega City",
        "population": 99_999_999,
        "active": true
    });
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].rule, "max");
}

#[test]
fn test_validate_integer_at_min_boundary() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    let props = json!({
        "name": "Zero City",
        "population": 0,
        "active": true
    });
    let errors = schema.validate_properties(fid, &props);
    assert!(errors.is_empty());
}

#[test]
fn test_validate_integer_at_max_boundary() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    let props = json!({
        "name": "Max City",
        "population": 10_000_000,
        "active": true
    });
    let errors = schema.validate_properties(fid, &props);
    assert!(errors.is_empty());
}

#[test]
fn test_validate_multiple_errors() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    // Missing "name" (required) + "active" (required) + population out of range
    let props = json!({
        "population": -100
    });
    let errors = schema.validate_properties(fid, &props);
    assert!(
        errors.len() >= 2,
        "expected multiple errors, got: {errors:?}"
    );
}

#[test]
fn test_validate_properties_not_object() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    let props = json!("not an object");
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].rule, "properties_type");
}

#[test]
fn test_validate_optional_field_absent_is_ok() {
    let schema = sample_schema();
    let fid = Uuid::now_v7();
    // population is optional — not providing it should be fine
    let props = json!({
        "name": "Small Town",
        "active": false
    });
    let errors = schema.validate_properties(fid, &props);
    assert!(errors.is_empty());
}

#[test]
fn test_validate_allowed_values() {
    let schema = DatasetSchema {
        dataset_id: Uuid::now_v7(),
        fields: vec![FieldDef {
            name: "status".into(),
            field_type: FieldType::String,
            required: true,
            alias: None,
            allowed_values: vec![json!("active"), json!("inactive"), json!("pending")],
            min: None,
            max: None,
            domain: None,
        }],
        geometry_rules: GeometryRules {
            allowed_types: vec![],
            bounds: None,
            max_vertices: None,
        },
    };
    let fid = Uuid::now_v7();

    // Valid value
    let props = json!({"status": "active"});
    assert!(schema.validate_properties(fid, &props).is_empty());

    // Invalid value
    let props = json!({"status": "deleted"});
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].rule, "allowed_values");
}

#[test]
fn test_validate_float_field() {
    let schema = DatasetSchema {
        dataset_id: Uuid::now_v7(),
        fields: vec![FieldDef {
            name: "elevation".into(),
            field_type: FieldType::Float,
            required: true,
            alias: None,
            allowed_values: vec![],
            min: Some(FieldBound::Number(-500.0)),
            max: Some(FieldBound::Number(9000.0)),
            domain: None,
        }],
        geometry_rules: GeometryRules {
            allowed_types: vec![],
            bounds: None,
            max_vertices: None,
        },
    };
    let fid = Uuid::now_v7();

    let props = json!({"elevation": 1234.5});
    assert!(schema.validate_properties(fid, &props).is_empty());

    let props = json!({"elevation": 9001.0});
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].rule, "max");
}

// ═══════════════════════════════════════════════════════════════════════════
// Write rules tests
// ═══════════════════════════════════════════════════════════════════════════

fn field(name: &str, field_type: FieldType) -> FieldDef {
    FieldDef {
        name: name.into(),
        field_type,
        required: false,
        alias: None,
        allowed_values: vec![],
        min: None,
        max: None,
        domain: None,
    }
}

fn schema_of(fields: Vec<FieldDef>) -> DatasetSchema {
    DatasetSchema {
        dataset_id: Uuid::now_v7(),
        fields,
        geometry_rules: GeometryRules {
            allowed_types: vec![],
            bounds: None,
            max_vertices: None,
        },
    }
}

fn date(text: &str) -> OffsetDateTime {
    parse_date(text).unwrap()
}

fn coded_domain(name: &str, field_type: DomainFieldType, codes: Value) -> Domain {
    let values = codes
        .as_array()
        .unwrap()
        .iter()
        .map(|code| CodedValue {
            code: code.clone(),
            name: code.to_string(),
        })
        .collect();
    Domain::new(
        Uuid::now_v7(),
        name.into(),
        field_type,
        DomainConstraint::Coded(values),
    )
    .unwrap()
}

fn range_domain(name: &str, field_type: DomainFieldType, min: f64, max: f64) -> Domain {
    Domain::new(
        Uuid::now_v7(),
        name.into(),
        field_type,
        DomainConstraint::Range { min, max },
    )
    .unwrap()
}

fn write_rules(geometry_type: GeometryType) -> DatasetWriteRules {
    DatasetWriteRules {
        schema: None,
        geometry_type,
        domains: vec![],
        subtypes: None,
    }
}

fn subtype(code: i32, default_values: Value, domain_assignments: &[(&str, Uuid)]) -> Subtype {
    Subtype {
        code,
        name: format!("subtype {code}"),
        default_values: default_values.as_object().unwrap().clone(),
        domain_assignments: domain_assignments
            .iter()
            .map(|(field, id)| (field.to_string(), *id))
            .collect(),
    }
}

fn wkb_header(type_id: u32) -> Vec<u8> {
    let mut out = vec![1u8];
    out.extend_from_slice(&type_id.to_le_bytes());
    out
}

fn push_points(out: &mut Vec<u8>, points: &[(f64, f64)]) {
    out.extend_from_slice(&(points.len() as u32).to_le_bytes());
    for (x, y) in points {
        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
    }
}

fn point_wkb(x: f64, y: f64) -> Vec<u8> {
    let mut out = wkb_header(1);
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    out
}

fn linestring_wkb(points: &[(f64, f64)]) -> Vec<u8> {
    let mut out = wkb_header(2);
    push_points(&mut out, points);
    out
}

fn polygon_wkb(ring: &[(f64, f64)]) -> Vec<u8> {
    let mut out = wkb_header(3);
    out.extend_from_slice(&1u32.to_le_bytes());
    push_points(&mut out, ring);
    out
}

fn multilinestring_wkb(lines: &[&[(f64, f64)]]) -> Vec<u8> {
    let mut out = wkb_header(5);
    out.extend_from_slice(&(lines.len() as u32).to_le_bytes());
    for line in lines {
        out.extend(linestring_wkb(line));
    }
    out
}

fn multipolygon_wkb(rings: &[&[(f64, f64)]]) -> Vec<u8> {
    let mut out = wkb_header(6);
    out.extend_from_slice(&(rings.len() as u32).to_le_bytes());
    for ring in rings {
        out.extend(polygon_wkb(ring));
    }
    out
}

fn square(min: f64, max: f64) -> Vec<(f64, f64)> {
    vec![(min, min), (max, min), (max, max), (min, max), (min, min)]
}

fn resolved(
    operation: VersionOperation,
    geometry: Option<Vec<u8>>,
    properties: Value,
) -> ResolvedVersion {
    ResolvedVersion {
        feature_id: Uuid::now_v7(),
        operation,
        geometry_wkb: geometry,
        properties,
        native: None,
        valid_from: None,
        valid_to: None,
    }
}

fn inserted(properties: Value) -> ResolvedVersion {
    resolved(
        VersionOperation::Insert,
        Some(point_wkb(1.0, 1.0)),
        properties,
    )
}

fn broken_rules(rules: &DatasetWriteRules, version: &ResolvedVersion) -> Vec<String> {
    rules
        .check(version)
        .into_iter()
        .map(|violation| violation.rule)
        .collect()
}

#[test]
fn test_write_rules_coded_domain_compares_numbers_as_numbers() {
    let mut rules = write_rules(GeometryType::Point);
    rules.schema = Some(schema_of(vec![FieldDef {
        domain: Some("widths".into()),
        ..field("width", FieldType::Float)
    }]));
    rules.domains = vec![coded_domain(
        "widths",
        DomainFieldType::Float,
        json!([1, 2.5]),
    )];

    for admitted in [json!(1), json!(1.0), json!(2.5)] {
        assert!(
            broken_rules(&rules, &inserted(json!({"width": admitted}))).is_empty(),
            "{admitted}"
        );
    }
    let version = inserted(json!({"width": 2}));
    let violations = rules.check(&version);
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert_eq!(violations[0].rule, "domain");
    assert_eq!(violations[0].feature_id, version.feature_id);
    assert_eq!(violations[0].field.as_deref(), Some("width"));
    assert!(violations[0].message.contains("'widths'"), "{violations:?}");
    assert!(violations[0].message.contains('2'), "{violations:?}");
}

#[test]
fn test_write_rules_range_domain_passes_null_and_the_bounds() {
    let mut rules = write_rules(GeometryType::Point);
    rules.schema = Some(schema_of(vec![FieldDef {
        domain: Some("lanes".into()),
        ..field("lanes", FieldType::Integer)
    }]));
    rules.domains = vec![range_domain("lanes", DomainFieldType::Integer, 1.0, 4.0)];

    for admitted in [
        json!({"lanes": 1}),
        json!({"lanes": 4}),
        json!({"lanes": null}),
        json!({}),
    ] {
        assert!(
            broken_rules(&rules, &inserted(admitted.clone())).is_empty(),
            "{admitted}"
        );
    }
    for refused in [json!({"lanes": 0}), json!({"lanes": 5})] {
        assert_eq!(
            broken_rules(&rules, &inserted(refused.clone())),
            vec!["domain"],
            "{refused}"
        );
    }
}

#[test]
fn test_write_rules_subtype_assignment_replaces_the_fields_domain() {
    let surface = coded_domain(
        "surface",
        DomainFieldType::String,
        json!(["paved", "gravel"]),
    );
    let paved_only = coded_domain("paved_only", DomainFieldType::String, json!(["paved"]));
    let mut rules = write_rules(GeometryType::Point);
    rules.schema = Some(schema_of(vec![FieldDef {
        domain: Some("surface".into()),
        ..field("surface", FieldType::String)
    }]));
    rules.subtypes = Some(Subtypes {
        field: "kind".into(),
        default_code: Some(1),
        subtypes: vec![
            subtype(1, json!({}), &[("surface", paved_only.id)]),
            subtype(2, json!({}), &[]),
        ],
    });
    rules.domains = vec![surface, paved_only];

    let violations = rules.check(&inserted(json!({"kind": 1, "surface": "gravel"})));
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert_eq!(violations[0].rule, "domain");
    assert!(
        violations[0].message.contains("'paved_only'"),
        "{violations:?}"
    );

    assert!(broken_rules(&rules, &inserted(json!({"kind": 2, "surface": "gravel"}))).is_empty());
    let violations = rules.check(&inserted(json!({"kind": 2, "surface": "mud"})));
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert!(
        violations[0].message.contains("'surface'"),
        "{violations:?}"
    );
}

#[test]
fn test_write_rules_refuse_a_value_that_is_not_a_subtype_code() {
    let mut rules = write_rules(GeometryType::Point);
    rules.subtypes = Some(Subtypes {
        field: "kind".into(),
        default_code: Some(1),
        subtypes: vec![subtype(1, json!({}), &[]), subtype(2, json!({}), &[])],
    });

    assert!(broken_rules(&rules, &inserted(json!({"kind": 2}))).is_empty());
    for refused in [json!({"kind": 9}), json!({"kind": "1"})] {
        let violations = rules.check(&inserted(refused.clone()));
        assert_eq!(violations.len(), 1, "{refused}: {violations:?}");
        assert_eq!(violations[0].rule, "subtype");
        assert_eq!(violations[0].field.as_deref(), Some("kind"));
    }
}

#[test]
fn test_write_rules_insert_defaults_fill_absent_keys_only() {
    let mut rules = write_rules(GeometryType::Point);
    rules.subtypes = Some(Subtypes {
        field: "kind".into(),
        default_code: Some(1),
        subtypes: vec![
            subtype(1, json!({"surface": "paved", "lanes": 2}), &[]),
            subtype(2, json!({"surface": "gravel"}), &[]),
        ],
    });

    let mut properties = json!({});
    rules.apply_insert_defaults(&mut properties);
    assert_eq!(
        properties,
        json!({"kind": 1, "surface": "paved", "lanes": 2})
    );

    let mut properties = json!({"kind": null, "lanes": null, "name": "a"});
    rules.apply_insert_defaults(&mut properties);
    assert_eq!(
        properties,
        json!({"kind": 1, "surface": "paved", "lanes": null, "name": "a"})
    );

    let mut properties = json!({"kind": 2, "surface": "dirt"});
    rules.apply_insert_defaults(&mut properties);
    assert_eq!(properties, json!({"kind": 2, "surface": "dirt"}));

    let mut properties = json!({"kind": 2});
    rules.apply_insert_defaults(&mut properties);
    assert_eq!(properties, json!({"kind": 2, "surface": "gravel"}));
}

#[test]
fn test_write_rules_without_a_default_subtype_refuse_an_empty_subtype_field() {
    let mut rules = write_rules(GeometryType::Point);
    rules.subtypes = Some(Subtypes {
        field: "kind".into(),
        default_code: None,
        subtypes: vec![subtype(1, json!({"surface": "paved"}), &[])],
    });

    let mut properties = json!({"name": "a"});
    rules.apply_insert_defaults(&mut properties);
    assert_eq!(properties, json!({"name": "a"}));
    let violations = rules.check(&inserted(properties));
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert_eq!(violations[0].rule, "subtype");
    assert!(
        violations[0].message.contains("no default subtype"),
        "{violations:?}"
    );
}

#[test]
fn test_write_rules_geometry_type_accepts_its_family_only() {
    let line = [(0.0, 0.0), (1.0, 1.0)];
    let mut ewkb_point = wkb_header(1 | 0x2000_0000);
    ewkb_point.extend_from_slice(&4326u32.to_le_bytes());
    ewkb_point.extend_from_slice(&1.0f64.to_le_bytes());
    ewkb_point.extend_from_slice(&2.0f64.to_le_bytes());
    let cases = [
        (GeometryType::Point, point_wkb(1.0, 1.0), true),
        (GeometryType::Point, ewkb_point, true),
        (GeometryType::Point, linestring_wkb(&line), false),
        (GeometryType::Polygon, point_wkb(1.0, 1.0), false),
        (GeometryType::Polygon, polygon_wkb(&square(0.0, 1.0)), true),
        (
            GeometryType::Polygon,
            multipolygon_wkb(&[&square(0.0, 1.0), &square(2.0, 3.0)]),
            true,
        ),
        (
            GeometryType::MultiPolygon,
            polygon_wkb(&square(0.0, 1.0)),
            true,
        ),
        (
            GeometryType::LineString,
            multilinestring_wkb(&[&line]),
            true,
        ),
        (GeometryType::MultiLineString, linestring_wkb(&line), true),
        (
            GeometryType::LineString,
            polygon_wkb(&square(0.0, 1.0)),
            false,
        ),
        (GeometryType::GeometryCollection, point_wkb(1.0, 1.0), false),
        (GeometryType::Geometry, polygon_wkb(&square(0.0, 1.0)), true),
        (GeometryType::Geometry, linestring_wkb(&line), true),
    ];
    for (geometry_type, wkb, accepted) in cases {
        let rules = write_rules(geometry_type);
        let broken = broken_rules(
            &rules,
            &resolved(VersionOperation::Insert, Some(wkb), json!({})),
        );
        let expected: Vec<String> = if accepted {
            vec![]
        } else {
            vec!["geometry_type".into()]
        };
        assert_eq!(broken, expected, "{geometry_type:?}");
    }
}

#[test]
fn test_write_rules_allowed_types_narrow_the_family() {
    let mut rules = write_rules(GeometryType::Polygon);
    let mut schema = schema_of(vec![]);
    schema.geometry_rules.allowed_types = vec!["multipolygon".into()];
    rules.schema = Some(schema);

    let polygon = resolved(
        VersionOperation::Insert,
        Some(polygon_wkb(&square(0.0, 1.0))),
        json!({}),
    );
    let violations = rules.check(&polygon);
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert_eq!(violations[0].rule, "geometry_type");
    assert!(violations[0].message.contains("Polygon"), "{violations:?}");

    let multipolygon = resolved(
        VersionOperation::Insert,
        Some(multipolygon_wkb(&[&square(0.0, 1.0)])),
        json!({}),
    );
    assert!(broken_rules(&rules, &multipolygon).is_empty());
}

#[test]
fn test_write_rules_check_bounds_and_max_vertices() {
    let mut rules = write_rules(GeometryType::Geometry);
    let mut schema = schema_of(vec![]);
    schema.geometry_rules.bounds = Some(ptolemy_core::schema::BoundingBox {
        min_x: 0.0,
        min_y: 0.0,
        max_x: 10.0,
        max_y: 10.0,
    });
    schema.geometry_rules.max_vertices = Some(4);
    rules.schema = Some(schema);

    let geometry = |wkb: Vec<u8>| resolved(VersionOperation::Update, Some(wkb), json!({}));
    assert!(broken_rules(&rules, &geometry(point_wkb(5.0, 5.0))).is_empty());
    assert_eq!(
        broken_rules(&rules, &geometry(point_wkb(20.0, 5.0))),
        vec!["bounds"]
    );
    assert_eq!(
        broken_rules(&rules, &geometry(polygon_wkb(&square(1.0, 2.0)))),
        vec!["max_vertices"]
    );
    assert_eq!(
        broken_rules(&rules, &geometry(polygon_wkb(&square(-1.0, 20.0)))),
        vec!["bounds", "max_vertices"]
    );
}

#[test]
fn test_write_rules_do_not_check_a_delete() {
    let mut rules = write_rules(GeometryType::Polygon);
    rules.schema = Some(schema_of(vec![FieldDef {
        required: true,
        ..field("name", FieldType::String)
    }]));
    let delete = resolved(VersionOperation::Delete, None, json!({}));
    assert!(rules.check(&delete).is_empty());

    let update = resolved(
        VersionOperation::Update,
        Some(point_wkb(0.0, 0.0)),
        json!({}),
    );
    assert_eq!(
        broken_rules(&rules, &update),
        vec!["required", "geometry_type"]
    );
}

#[test]
fn test_validate_date_field_type_and_bounds() {
    let schema = schema_of(vec![FieldDef {
        min: Some(FieldBound::Date(date("2020-01-01T00:00:00Z"))),
        max: Some(FieldBound::Date(date("2030-01-01T00:00:00Z"))),
        ..field("inspected", FieldType::Date)
    }]);
    let rules_of = |value: Value| -> Vec<String> {
        schema
            .validate_properties(Uuid::now_v7(), &json!({"inspected": value}))
            .into_iter()
            .map(|error| error.rule)
            .collect()
    };

    assert!(rules_of(json!("2024-05-01T12:00:00Z")).is_empty());
    assert!(rules_of(json!("2029-12-31T20:00:00-02:00")).is_empty());
    assert_eq!(rules_of(json!("2024-05-01")), vec!["type"]);
    assert_eq!(rules_of(json!(1_700_000_000_000i64)), vec!["type"]);
    assert_eq!(rules_of(json!("2019-12-31T23:59:59Z")), vec!["min"]);
    assert_eq!(rules_of(json!("2030-01-01T00:00:01Z")), vec!["max"]);
    // 00:00 in UTC+2 is 22:00 the day before in UTC
    assert!(rules_of(json!("2030-01-01T00:00:00+02:00")).is_empty());
}

#[test]
fn test_field_bound_reads_a_number_or_rfc3339_text() {
    let numeric: FieldDef = serde_json::from_value(json!({
        "name": "lanes", "field_type": "integer", "required": false, "min": 0, "max": 10
    }))
    .unwrap();
    assert_eq!(numeric.min, Some(FieldBound::Number(0.0)));
    assert_eq!(numeric.max, Some(FieldBound::Number(10.0)));
    assert_eq!(numeric.domain, None);

    let dated: FieldDef = serde_json::from_value(json!({
        "name": "inspected", "field_type": "date", "required": false, "min": "2020-01-01T00:00:00Z",
        "domain": "inspections"
    }))
    .unwrap();
    assert_eq!(dated.field_type, FieldType::Date);
    assert_eq!(
        dated.min,
        Some(FieldBound::Date(date("2020-01-01T00:00:00Z")))
    );
    assert_eq!(dated.domain.as_deref(), Some("inspections"));
}

#[test]
fn test_write_rules_date_range_domain() {
    let inspections = Domain::new(
        Uuid::now_v7(),
        "inspections".into(),
        DomainFieldType::Date,
        DomainConstraint::DateRange {
            min: date("2020-01-01T00:00:00Z"),
            max: date("2030-01-01T00:00:00Z"),
        },
    )
    .unwrap();
    let mut rules = write_rules(GeometryType::Point);
    rules.schema = Some(schema_of(vec![FieldDef {
        domain: Some("inspections".into()),
        ..field("inspected", FieldType::Date)
    }]));
    rules.domains = vec![inspections];

    assert!(
        broken_rules(
            &rules,
            &inserted(json!({"inspected": "2025-06-01T00:00:00Z"}))
        )
        .is_empty()
    );
    assert_eq!(
        broken_rules(
            &rules,
            &inserted(json!({"inspected": "2019-06-01T00:00:00Z"}))
        ),
        vec!["domain"]
    );
}

#[test]
fn test_domain_new_refuses_a_definition_that_does_not_fit() {
    let code = |code: Value| {
        DomainConstraint::Coded(vec![CodedValue {
            code,
            name: "one".into(),
        }])
    };
    let refused = [
        (DomainFieldType::Date, code(json!("2020-01-01T00:00:00Z"))),
        (DomainFieldType::Integer, code(json!("1"))),
        (DomainFieldType::Integer, code(json!(1.5))),
        (DomainFieldType::String, code(json!(1))),
        (
            DomainFieldType::Float,
            DomainConstraint::Range { min: 2.0, max: 1.0 },
        ),
        (
            DomainFieldType::String,
            DomainConstraint::Range { min: 0.0, max: 1.0 },
        ),
        (
            DomainFieldType::Integer,
            DomainConstraint::DateRange {
                min: date("2020-01-01T00:00:00Z"),
                max: date("2021-01-01T00:00:00Z"),
            },
        ),
        (
            DomainFieldType::Date,
            DomainConstraint::DateRange {
                min: date("2021-01-01T00:00:00Z"),
                max: date("2020-01-01T00:00:00Z"),
            },
        ),
    ];
    for (field_type, constraint) in refused {
        let result = Domain::new(Uuid::now_v7(), "d".into(), field_type, constraint.clone());
        assert!(result.is_err(), "{field_type:?} {constraint:?}");
    }
    assert!(
        Domain::new(
            Uuid::now_v7(),
            "d".into(),
            DomainFieldType::Float,
            code(json!(1))
        )
        .is_ok()
    );
}

#[test]
fn test_check_definition_refuses_an_unknown_domain_a_type_mismatch_and_a_wrong_bound() {
    let domains = vec![
        coded_domain("surface", DomainFieldType::String, json!(["paved"])),
        range_domain("widths", DomainFieldType::Float, 0.0, 9.0),
    ];
    let refused = [
        FieldDef {
            domain: Some("nope".into()),
            ..field("surface", FieldType::String)
        },
        FieldDef {
            domain: Some("surface".into()),
            ..field("lanes", FieldType::Integer)
        },
        FieldDef {
            domain: Some("widths".into()),
            ..field("lanes", FieldType::Integer)
        },
        FieldDef {
            min: Some(FieldBound::Date(date("2020-01-01T00:00:00Z"))),
            ..field("lanes", FieldType::Integer)
        },
        FieldDef {
            max: Some(FieldBound::Number(5.0)),
            ..field("inspected", FieldType::Date)
        },
        FieldDef {
            min: Some(FieldBound::Number(0.0)),
            ..field("name", FieldType::String)
        },
    ];
    for definition in refused {
        let message = format!("{definition:?}");
        let schema = schema_of(vec![definition]);
        assert!(schema.check_definition(&domains).is_err(), "{message}");
    }

    let fitting = schema_of(vec![
        FieldDef {
            domain: Some("widths".into()),
            min: Some(FieldBound::Number(0.0)),
            ..field("width", FieldType::Float)
        },
        FieldDef {
            domain: Some("surface".into()),
            ..field("surface", FieldType::String)
        },
        FieldDef {
            max: Some(FieldBound::Date(date("2030-01-01T00:00:00Z"))),
            ..field("inspected", FieldType::Date)
        },
    ]);
    assert_eq!(fitting.check_definition(&domains), Ok(()));
}

#[test]
fn test_check_new_subtype_refuses_a_definition_that_does_not_fit() {
    let surface = coded_domain("surface", DomainFieldType::String, json!(["paved"]));
    let mut rules = write_rules(GeometryType::Point);
    rules.schema = Some(schema_of(vec![field("lanes", FieldType::Integer)]));
    rules.domains = vec![surface.clone()];

    assert!(
        rules
            .check_new_subtype("kind", &subtype(1, json!({}), &[]), false)
            .is_err()
    );
    assert_eq!(
        rules.check_new_subtype(
            "kind",
            &subtype(1, json!({"lanes": null}), &[("surface", surface.id)]),
            true
        ),
        Ok(())
    );

    rules.subtypes = Some(Subtypes {
        field: "kind".into(),
        default_code: Some(1),
        subtypes: vec![subtype(1, json!({}), &[])],
    });
    let refused = [
        ("type", subtype(2, json!({}), &[])),
        ("kind", subtype(1, json!({}), &[])),
        (
            "kind",
            subtype(2, json!({}), &[("surface", Uuid::now_v7())]),
        ),
        ("kind", subtype(2, json!({"lanes": "two"}), &[])),
    ];
    for (field_name, new_subtype) in refused {
        assert!(
            rules
                .check_new_subtype(field_name, &new_subtype, false)
                .is_err(),
            "{field_name} {new_subtype:?}"
        );
    }
    assert_eq!(
        rules.check_new_subtype("kind", &subtype(2, json!({"lanes": 2}), &[]), false),
        Ok(())
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// Data model tests
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn test_feature_serialization_roundtrip() {
    let feature = Feature {
        id: Uuid::now_v7(),
        dataset_id: Uuid::now_v7(),
        geometry_wkb: vec![0x01, 0x01, 0x00, 0x00, 0x00], // WKB point header
        properties: json!({"name": "test", "value": 42}),
        valid_from: None,
        valid_to: None,
    };
    let serialized = serde_json::to_string(&feature).unwrap();
    let deserialized: Feature = serde_json::from_str(&serialized).unwrap();
    assert_eq!(feature.id, deserialized.id);
    assert_eq!(feature.dataset_id, deserialized.dataset_id);
    assert_eq!(feature.properties, deserialized.properties);
}

#[test]
fn test_dataset_geometry_types() {
    use ptolemy_core::dataset::GeometryType;

    let types = vec![
        GeometryType::Point,
        GeometryType::LineString,
        GeometryType::Polygon,
        GeometryType::MultiPoint,
        GeometryType::MultiLineString,
        GeometryType::MultiPolygon,
        GeometryType::GeometryCollection,
        GeometryType::Geometry,
    ];
    for gt in types {
        let json = serde_json::to_string(&gt).unwrap();
        let back: GeometryType = serde_json::from_str(&json).unwrap();
        assert_eq!(gt, back);
    }
}

#[test]
fn test_mixed_geometry_type_serialises_as_geometry() {
    use ptolemy_core::dataset::GeometryType;

    assert_eq!(
        serde_json::to_string(&GeometryType::Geometry).unwrap(),
        "\"geometry\""
    );
    let back: GeometryType = serde_json::from_str("\"geometry\"").unwrap();
    assert_eq!(back, GeometryType::Geometry);
    // the two are distinct: one feature's collection vs a dataset's mixed types
    assert_ne!(GeometryType::Geometry, GeometryType::GeometryCollection);
}

#[test]
fn test_feature_valid_time_serde_round_trip() {
    let with_range = Feature {
        id: Uuid::now_v7(),
        dataset_id: Uuid::now_v7(),
        geometry_wkb: vec![1, 2, 3],
        properties: json!({}),
        valid_from: Some(OffsetDateTime::from_unix_timestamp(1_000).unwrap()),
        valid_to: Some(OffsetDateTime::from_unix_timestamp(2_000).unwrap()),
    };
    let back: Feature = serde_json::from_str(&serde_json::to_string(&with_range).unwrap()).unwrap();
    assert_eq!(back.valid_from, with_range.valid_from);
    assert_eq!(back.valid_to, with_range.valid_to);

    // absent fields deserialise as no time recorded
    let json = json!({
        "id": Uuid::now_v7(),
        "dataset_id": Uuid::now_v7(),
        "geometry_wkb": [1, 2, 3],
        "properties": {},
    });
    let back: Feature = serde_json::from_value(json).unwrap();
    assert_eq!(back.valid_from, None);
    assert_eq!(back.valid_to, None);
}

#[test]
fn test_branch_serialization() {
    let branch = Branch {
        id: Uuid::now_v7(),
        dataset_id: Uuid::now_v7(),
        name: "main".into(),
        head: Some(Uuid::now_v7()),
        created_at: OffsetDateTime::now_utc(),
        created_by: "test_user".into(),
    };
    let json = serde_json::to_string(&branch).unwrap();
    assert!(json.contains("\"main\""));
    let back: Branch = serde_json::from_str(&json).unwrap();
    assert_eq!(branch.name, back.name);
}

#[test]
fn test_changeset_serialization() {
    let cs = Changeset {
        id: Uuid::now_v7(),
        branch_id: Uuid::now_v7(),
        parent_id: None,
        merge_parent_id: None,
        message: "Initial commit".into(),
        author: "user@example.com".into(),
        created_at: OffsetDateTime::now_utc(),
    };
    let json = serde_json::to_string(&cs).unwrap();
    let back: Changeset = serde_json::from_str(&json).unwrap();
    assert_eq!(cs.id, back.id);
    assert_eq!(cs.message, back.message);
    assert!(back.parent_id.is_none());
    assert!(back.merge_parent_id.is_none());
}

#[test]
fn test_changeset_with_parent() {
    let parent_id = Uuid::now_v7();
    let merge_parent_id = Uuid::now_v7();
    let cs = Changeset {
        id: Uuid::now_v7(),
        branch_id: Uuid::now_v7(),
        parent_id: Some(parent_id),
        merge_parent_id: Some(merge_parent_id),
        message: "Second commit".into(),
        author: "user@example.com".into(),
        created_at: OffsetDateTime::now_utc(),
    };
    let json = serde_json::to_string(&cs).unwrap();
    let back: Changeset = serde_json::from_str(&json).unwrap();
    assert_eq!(back.parent_id, Some(parent_id));
    assert_eq!(back.merge_parent_id, Some(merge_parent_id));
}

// ═══════════════════════════════════════════════════════════════════════════
// Diff tests
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn test_diff_insert_operation() {
    use ptolemy_core::diff::{Diff, DiffOp};
    let fid = Uuid::now_v7();
    let diff = Diff {
        from_changeset: None,
        to_changeset: Uuid::now_v7(),
        operations: vec![DiffOp::Insert {
            feature_id: fid,
            geometry_wkb: vec![1, 2, 3],
            properties: json!({"name": "new feature"}),
            native: None,
            valid_from: None,
            valid_to: None,
        }],
    };
    assert_eq!(diff.operations.len(), 1);
    let json = serde_json::to_string(&diff).unwrap();
    assert!(json.contains("Insert"));
}

#[test]
fn test_diff_update_operation() {
    use ptolemy_core::diff::{Diff, DiffOp};
    let fid = Uuid::now_v7();
    let diff = Diff {
        from_changeset: Some(Uuid::now_v7()),
        to_changeset: Uuid::now_v7(),
        operations: vec![DiffOp::Update {
            feature_id: fid,
            geometry_wkb: Some(vec![4, 5, 6]),
            properties: None,
            native: None,
            valid_from: None,
            valid_to: None,
        }],
    };
    let json = serde_json::to_string(&diff).unwrap();
    let back: Diff = serde_json::from_str(&json).unwrap();
    assert_eq!(back.operations.len(), 1);
}

#[test]
fn test_diff_delete_operation() {
    use ptolemy_core::diff::{Diff, DiffOp};
    let fid = Uuid::now_v7();
    let diff = Diff {
        from_changeset: Some(Uuid::now_v7()),
        to_changeset: Uuid::now_v7(),
        operations: vec![DiffOp::Delete { feature_id: fid }],
    };
    let json = serde_json::to_string(&diff).unwrap();
    assert!(json.contains("Delete"));
}

#[test]
fn test_native_geometry_refuses_4326() {
    use ptolemy_core::diff::NativeGeometry;
    assert!(NativeGeometry::epsg(vec![1, 2, 3], 4326).is_none());
    let native = NativeGeometry::epsg(vec![1, 2, 3], 26919).unwrap();
    assert_eq!(native.wkb(), &[1, 2, 3]);
    assert_eq!(native.srid(), Some(26919));
    assert_eq!(native.crs_wkt(), None);
}

#[test]
fn test_native_geometry_wkt_reference() {
    use ptolemy_core::diff::NativeGeometry;
    assert!(NativeGeometry::wkt(vec![1, 2, 3], "  ".into()).is_none());
    let native = NativeGeometry::wkt(vec![1, 2, 3], "COMPD_CS[\"NAD83 + NAVD88\"]".into()).unwrap();
    assert_eq!(native.srid(), None);
    assert_eq!(native.crs_wkt(), Some("COMPD_CS[\"NAD83 + NAVD88\"]"));

    // the wire says exactly one of srid or crs_wkt, never a tagged enum
    let json = serde_json::to_value(&native).unwrap();
    assert!(json.get("srid").is_none(), "{json}");
    assert_eq!(json["crs_wkt"], "COMPD_CS[\"NAD83 + NAVD88\"]");
    let back: NativeGeometry = serde_json::from_value(json).unwrap();
    assert_eq!(back, native);
}

#[test]
fn test_diff_multiple_operations() {
    use ptolemy_core::diff::{Diff, DiffOp, NativeGeometry};
    let diff = Diff {
        from_changeset: Some(Uuid::now_v7()),
        to_changeset: Uuid::now_v7(),
        operations: vec![
            DiffOp::Insert {
                feature_id: Uuid::now_v7(),
                geometry_wkb: vec![1],
                properties: json!({}),
                native: NativeGeometry::epsg(vec![7, 8, 9], 26919),
                valid_from: None,
                valid_to: None,
            },
            DiffOp::Update {
                feature_id: Uuid::now_v7(),
                geometry_wkb: None,
                properties: Some(json!({"updated": true})),
                native: None,
                valid_from: None,
                valid_to: None,
            },
            DiffOp::Delete {
                feature_id: Uuid::now_v7(),
            },
        ],
    };
    assert_eq!(diff.operations.len(), 3);
}

// ═══════════════════════════════════════════════════════════════════════════
// Review / Merge Request tests
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn test_merge_request_status_serialization() {
    use ptolemy_core::review::MergeRequestStatus;
    let statuses = vec![
        MergeRequestStatus::Open,
        MergeRequestStatus::Approved,
        MergeRequestStatus::Merged,
        MergeRequestStatus::Closed,
    ];
    for status in statuses {
        let json = serde_json::to_string(&status).unwrap();
        let back: MergeRequestStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(status, back);
    }
}

#[test]
fn test_merge_request_roundtrip() {
    let mr = MergeRequest {
        id: Uuid::now_v7(),
        dataset_id: Uuid::now_v7(),
        source_branch_id: Uuid::now_v7(),
        target_branch_id: Uuid::now_v7(),
        title: "Add new parcels".into(),
        description: "10 new parcels from survey".into(),
        author: "surveyor@example.com".into(),
        status: MergeRequestStatus::Open,
        created_at: OffsetDateTime::now_utc(),
        updated_at: OffsetDateTime::now_utc(),
    };
    let json = serde_json::to_string(&mr).unwrap();
    let back: MergeRequest = serde_json::from_str(&json).unwrap();
    assert_eq!(mr.id, back.id);
    assert_eq!(mr.title, back.title);
    assert_eq!(back.status, MergeRequestStatus::Open);
}

#[test]
fn test_review_comment_with_feature_link() {
    let comment = ReviewComment {
        id: Uuid::now_v7(),
        merge_request_id: Uuid::now_v7(),
        feature_id: Some(Uuid::now_v7()),
        author: "reviewer@example.com".into(),
        body: "This polygon overlaps parcel 42".into(),
        created_at: OffsetDateTime::now_utc(),
    };
    let json = serde_json::to_string(&comment).unwrap();
    let back: ReviewComment = serde_json::from_str(&json).unwrap();
    assert!(back.feature_id.is_some());
}

#[test]
fn test_review_comment_without_feature_link() {
    let comment = ReviewComment {
        id: Uuid::now_v7(),
        merge_request_id: Uuid::now_v7(),
        feature_id: None,
        author: "reviewer@example.com".into(),
        body: "Looks good overall".into(),
        created_at: OffsetDateTime::now_utc(),
    };
    let json = serde_json::to_string(&comment).unwrap();
    let back: ReviewComment = serde_json::from_str(&json).unwrap();
    assert!(back.feature_id.is_none());
}

// ═══════════════════════════════════════════════════════════════════════════
// Event tests
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn test_event_type_display() {
    assert_eq!(EventType::Commit.to_string(), "commit");
    assert_eq!(EventType::Merge.to_string(), "merge");
    assert_eq!(EventType::BranchCreated.to_string(), "branch_created");
    assert_eq!(EventType::SchemaChanged.to_string(), "schema_changed");
}

#[test]
fn test_event_type_serde_roundtrip() {
    for et in EventType::ALL {
        let json = serde_json::to_string(&et).unwrap();
        let back: EventType = serde_json::from_str(&json).unwrap();
        assert_eq!(et, back);
    }
}

#[test]
fn test_webhook_serialization() {
    use ptolemy_core::event::Webhook;
    let wh = Webhook {
        id: Uuid::now_v7(),
        dataset_id: Uuid::now_v7(),
        url: "https://example.com/webhook".into(),
        events: vec!["commit".into(), "merge".into()],
        secret: Some("s3cr3t".into()),
        active: true,
    };
    let json = serde_json::to_string(&wh).unwrap();
    let back: Webhook = serde_json::from_str(&json).unwrap();
    assert_eq!(back.url, "https://example.com/webhook");
    assert_eq!(back.events.len(), 2);
    assert!(back.active);
}

// ═══════════════════════════════════════════════════════════════════════════
// Quality report tests
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn test_quality_report_serialization() {
    use ptolemy_core::schema::{FieldNullCount, QualityStatistics};
    let report = QualityReport {
        branch_id: Uuid::now_v7(),
        total_features: 1000,
        valid_features: 980,
        errors: vec![ValidationError {
            feature_id: Uuid::now_v7(),
            field: Some("name".into()),
            rule: "required".into(),
            message: "field 'name' is required".into(),
        }],
        statistics: QualityStatistics {
            null_geometry_count: 2,
            invalid_geometry_count: 5,
            null_fields: vec![FieldNullCount {
                field_name: "email".into(),
                null_count: 15,
            }],
            out_of_bounds_count: 3,
        },
    };
    let json = serde_json::to_string(&report).unwrap();
    let back: QualityReport = serde_json::from_str(&json).unwrap();
    assert_eq!(back.total_features, 1000);
    assert_eq!(back.valid_features, 980);
    assert_eq!(back.errors.len(), 1);
    assert_eq!(back.statistics.null_geometry_count, 2);
}

// ═══════════════════════════════════════════════════════════════════════════
// Edge case tests
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn test_validate_empty_schema_accepts_anything() {
    let schema = DatasetSchema {
        dataset_id: Uuid::now_v7(),
        fields: vec![],
        geometry_rules: GeometryRules {
            allowed_types: vec![],
            bounds: None,
            max_vertices: None,
        },
    };
    let fid = Uuid::now_v7();
    let props = json!({"anything": "goes", "nested": {"deep": true}});
    let errors = schema.validate_properties(fid, &props);
    assert!(errors.is_empty());
}

#[test]
fn test_validate_extra_properties_are_ignored() {
    let schema = DatasetSchema {
        dataset_id: Uuid::now_v7(),
        fields: vec![FieldDef {
            name: "name".into(),
            field_type: FieldType::String,
            required: true,
            alias: None,
            allowed_values: vec![],
            min: None,
            max: None,
            domain: None,
        }],
        geometry_rules: GeometryRules {
            allowed_types: vec![],
            bounds: None,
            max_vertices: None,
        },
    };
    let fid = Uuid::now_v7();
    let props = json!({"name": "valid", "extra_field": 123, "another": true});
    let errors = schema.validate_properties(fid, &props);
    assert!(errors.is_empty());
}

#[test]
fn test_validate_array_field_type() {
    let schema = DatasetSchema {
        dataset_id: Uuid::now_v7(),
        fields: vec![FieldDef {
            name: "tags".into(),
            field_type: FieldType::Array,
            required: true,
            alias: None,
            allowed_values: vec![],
            min: None,
            max: None,
            domain: None,
        }],
        geometry_rules: GeometryRules {
            allowed_types: vec![],
            bounds: None,
            max_vertices: None,
        },
    };
    let fid = Uuid::now_v7();

    // Valid
    let props = json!({"tags": ["urban", "residential"]});
    assert!(schema.validate_properties(fid, &props).is_empty());

    // Invalid
    let props = json!({"tags": "not an array"});
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].rule, "type");
}

#[test]
fn test_validate_object_field_type() {
    let schema = DatasetSchema {
        dataset_id: Uuid::now_v7(),
        fields: vec![FieldDef {
            name: "metadata".into(),
            field_type: FieldType::Object,
            required: false,
            alias: None,
            allowed_values: vec![],
            min: None,
            max: None,
            domain: None,
        }],
        geometry_rules: GeometryRules {
            allowed_types: vec![],
            bounds: None,
            max_vertices: None,
        },
    };
    let fid = Uuid::now_v7();

    let props = json!({"metadata": {"source": "gps", "accuracy": 2.5}});
    assert!(schema.validate_properties(fid, &props).is_empty());

    let props = json!({"metadata": [1, 2, 3]});
    let errors = schema.validate_properties(fid, &props);
    assert_eq!(errors.len(), 1);
}

#[test]
fn test_dataset_creation() {
    use ptolemy_core::dataset::GeometryType;
    let ds = Dataset {
        id: Uuid::now_v7(),
        name: "parcels".into(),
        srid: 4326,
        geometry_type: GeometryType::Polygon,
        created_at: OffsetDateTime::now_utc(),
        created_by: "admin".into(),
        external: None,
        visibility: Default::default(),
        project_id: None,
        native_srid: None,
        native_crs_wkt: None,
        source_catalog_id: None,
    };
    let json = serde_json::to_string(&ds).unwrap();
    let back: Dataset = serde_json::from_str(&json).unwrap();
    assert_eq!(back.name, "parcels");
    assert_eq!(back.srid, 4326);
    assert_eq!(back.geometry_type, GeometryType::Polygon);
}

// ═══════════════════════════════════════════════════════════════════════════
// Nested geometry collections
// ═══════════════════════════════════════════════════════════════════════════

fn nested_collections(depth: usize) -> Vec<u8> {
    let mut wkb = [1, 7, 0, 0, 0, 1, 0, 0, 0].repeat(depth);
    wkb.extend([1, 1, 0, 0, 0]);
    wkb.extend([0; 16]);
    wkb
}

#[test]
fn deeply_nested_wkb_is_refused_by_every_reader() {
    let deep = nested_collections(100_000);
    let refusals = [
        wkb_shape(&deep).err(),
        wkb_to_geojson(&deep).err(),
        map_wkb_coordinates(&deep, &mut |x, y| Ok((x, y))).err(),
    ];
    for refusal in refusals {
        let message = refusal.unwrap().to_string();
        assert!(message.contains("nested"), "{message}");
    }

    let shallow = nested_collections(3);
    assert_eq!(wkb_shape(&shallow).unwrap().vertex_count, 1);
    assert_eq!(
        map_wkb_coordinates(&shallow, &mut |x, y| Ok((x, y))).unwrap(),
        shallow
    );
}

#[test]
fn deeply_nested_geojson_is_refused() {
    let nested = |depth: usize| {
        (0..depth).fold(
            json!({"type": "Point", "coordinates": [1.0, 2.0]}),
            |inner, _| json!({"type": "GeometryCollection", "geometries": [inner]}),
        )
    };
    let message = geojson_to_wkb(&nested(50)).unwrap_err().to_string();
    assert!(message.contains("nested"), "{message}");
    assert_eq!(
        wkb_to_geojson(&geojson_to_wkb(&nested(3)).unwrap()).unwrap()["type"],
        "GeometryCollection"
    );
}
