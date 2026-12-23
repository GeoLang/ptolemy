// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

use ptolemy_arcade::functions::geometry::{esri_json, from_esri_value};
use ptolemy_arcade::value::{Feature, Geometry, lock};
use ptolemy_arcade::{
    Answer, ArcadeError, Bind, GeometryQuery, Host, Output, Value, evaluate, parse,
};
use serde_json::json;

use crate::common::{evaluate_with, fails, gives, globals, run};

#[derive(Default)]
struct RecordingHost {
    queries: Vec<GeometryQuery>,
    answers: Vec<Answer>,
}

impl Host for RecordingHost {
    async fn run_geometry_query(&mut self, query: GeometryQuery) -> Result<Answer, String> {
        self.queries.push(query);
        if self.answers.is_empty() {
            return Err("no canned answer left".into());
        }
        Ok(self.answers.remove(0))
    }
}

async fn evaluate_recording(
    source: &str,
    answers: Vec<Answer>,
) -> (Result<Value, ArcadeError>, Vec<GeometryQuery>) {
    let program = parse(source).unwrap_or_else(|e| panic!("{source}: {e}"));
    let mut host = RecordingHost {
        queries: Vec::new(),
        answers,
    };
    let result = evaluate(&program, &globals(), &mut host).await;
    (result, host.queries)
}

async fn asked(source: &str, answer: Answer) -> (Value, GeometryQuery) {
    let (result, mut queries) = evaluate_recording(source, vec![answer]).await;
    let value = result.unwrap_or_else(|e| panic!("{source}: {e}"));
    assert_eq!(queries.len(), 1, "{source} made {} queries", queries.len());
    (value, queries.remove(0))
}

async fn geometry_of(source: &str) -> Arc<Geometry> {
    match run(source).await {
        Value::Geometry(geometry) => geometry,
        other => panic!("{source} gave {other:?}, not a geometry"),
    }
}

async fn wkb_of(source: &str) -> Vec<u8> {
    geometry_of(source).await.wkb.clone()
}

fn type_code(wkb: &[u8]) -> u32 {
    u32::from_le_bytes([wkb[1], wkb[2], wkb[3], wkb[4]])
}

fn count_at(wkb: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([wkb[at], wkb[at + 1], wkb[at + 2], wkb[at + 3]])
}

const SQUARE: &str = "Polygon({rings: [[[0, 0], [0, 100], [200, 100], [200, 0], [0, 0]]], \
                      spatialReference: {wkid: 3857}})";
const LINE: &str = "Polyline({paths: [[[0, 0], [300, 400]]], spatialReference: {wkid: 3857}})";
const ORIGIN: &str = "Point({x: 0, y: 0, spatialReference: {wkid: 3857}})";

#[tokio::test]
async fn point_writes_little_endian_wkb() {
    let mut expected = vec![1, 1, 0, 0, 0];
    expected.extend_from_slice(&1.5f64.to_le_bytes());
    expected.extend_from_slice(&(-2.0f64).to_le_bytes());
    assert_eq!(wkb_of("Point({x: 1.5, y: -2})").await, expected);
    let with_z = wkb_of("Point({x: 1, y: 2, z: 3})").await;
    assert_eq!(type_code(&with_z), 1001);
    assert_eq!(with_z.len(), 5 + 24);
    let with_m = wkb_of("Point({x: 1, y: 2, m: 7, hasM: true})").await;
    assert_eq!(type_code(&with_m), 2001);
}

#[tokio::test]
async fn multipoint_and_polyline_write_wkb() {
    let multipoint = wkb_of("Multipoint({points: [[1, 2], [3, 4]]})").await;
    assert_eq!(type_code(&multipoint), 4);
    assert_eq!(count_at(&multipoint, 5), 2);
    let line = wkb_of("Polyline({paths: [[[0, 0], [1, 1], [2, 0]]]})").await;
    assert_eq!(type_code(&line), 2);
    assert_eq!(count_at(&line, 5), 3);
    let lines = wkb_of("Polyline({paths: [[[0, 0], [1, 1]], [[5, 5], [6, 6]]]})").await;
    assert_eq!(type_code(&lines), 5);
    let with_z = wkb_of("Polyline({hasZ: true, paths: [[[0, 0, 10], [1, 1, 20]]]})").await;
    assert_eq!(type_code(&with_z), 1002);
}

#[tokio::test]
async fn polygon_rings_group_by_winding() {
    // a clockwise outer ring with a counter-clockwise hole inside it
    let holed = wkb_of(
        "Polygon({rings: [[[0, 0], [0, 10], [10, 10], [10, 0], [0, 0]],
                          [[2, 2], [4, 2], [4, 4], [2, 4], [2, 2]]]})",
    )
    .await;
    assert_eq!(type_code(&holed), 3);
    assert_eq!(count_at(&holed, 5), 2);
    let two_parts = wkb_of(
        "Polygon({rings: [[[0, 0], [0, 1], [1, 1], [1, 0], [0, 0]],
                          [[5, 5], [5, 6], [6, 6], [6, 5], [5, 5]]]})",
    )
    .await;
    assert_eq!(type_code(&two_parts), 6);
    assert_eq!(count_at(&two_parts, 5), 2);
    let unclosed = wkb_of("Polygon({rings: [[[0, 0], [0, 1], [1, 1], [1, 0]]]})").await;
    assert_eq!(count_at(&unclosed, 9), 5);
}

#[tokio::test]
async fn constructors_read_json_text_and_point_objects() {
    assert_eq!(
        gives(
            r#"Point('{"x": 3, "y": 4, "spatialReference": {"wkid": 2193}}').spatialReference.wkid"#
        )
        .await,
        "2193"
    );
    assert_eq!(
        gives("Polyline({paths: [[Point({x: 1, y: 2}), Point({x: 3, y: 4})]]}).paths[0][1].y")
            .await,
        "4"
    );
    assert_eq!(
        gives("Multipoint({points: [Point({x: 9, y: 8})]}).points[0].x").await,
        "9"
    );
    assert_eq!(
        gives("Geometry({x: 1, y: 2, spatialReference: {wkt: 'PROJCS[x]'}}).spatialReference.wkt")
            .await,
        "\"PROJCS[x]\""
    );
}

#[tokio::test]
async fn constructors_refuse_the_wrong_definition() {
    assert!(
        fails("Point({paths: [[[0, 0], [1, 1]]]})")
            .await
            .contains("Polyline")
    );
    assert!(fails("Polygon({x: 1, y: 2})").await.contains("Point"));
    assert!(fails("Extent({x: 1, y: 2})").await.contains("Extent"));
    assert!(fails("Point({x: 1})").await.contains("y"));
    assert!(
        fails("Polyline({hasZ: true, paths: [[[0, 0], [1, 1]]]})")
            .await
            .contains("3 numbers")
    );
    assert!(
        fails("Polygon({rings: [[[0, 0], [1, 1]]]})")
            .await
            .contains("three vertices")
    );
    assert!(fails("Point('not json')").await.contains("JSON"));
    assert!(fails("Point(5)").await.contains("Dictionary"));
    assert!(
        fails("Point({x: 1, y: 2, spatialReference: {}})")
            .await
            .contains("wkid")
    );
}

#[tokio::test]
async fn point_members() {
    let point = "Point({x: 1, y: 2, z: 3, spatialReference: {wkid: 3857}})";
    assert_eq!(gives(&format!("{point}.x")).await, "1");
    assert_eq!(gives(&format!("{point}.Y")).await, "2");
    assert_eq!(gives(&format!("{point}.z")).await, "3");
    assert_eq!(gives(&format!("{point}.m")).await, "");
    assert_eq!(gives(&format!("{point}.hasZ")).await, "true");
    assert_eq!(gives(&format!("{point}.hasM")).await, "false");
    assert_eq!(gives(&format!("{point}.type")).await, "\"Point\"");
    assert_eq!(
        gives(&format!("{point}.spatialReference")).await,
        "{\"wkid\":3857}"
    );
    assert!(matches!(
        run("Point({x: 1, y: 2}).spatialReference").await,
        Value::Null
    ));
    assert!(fails(&format!("{point}.rings")).await.contains("rings"));
}

#[tokio::test]
async fn polygon_rings_come_out_clockwise_as_points() {
    // the ring is counter-clockwise, so it reads back reversed
    let polygon = "Polygon({rings: [[[0, 0], [1, 0], [1, 1], [0, 0]]]})";
    assert_eq!(
        gives(&format!("{polygon}.rings[0][1].type")).await,
        "\"Point\""
    );
    assert_eq!(gives(&format!("{polygon}.rings[0][1].x")).await, "1");
    assert_eq!(gives(&format!("{polygon}.rings[0][1].y")).await, "1");
    assert_eq!(gives(&format!("{polygon}.rings[0][3].y")).await, "0");
    assert!(
        fails(&format!("{polygon}.rings[0][4]"))
            .await
            .contains("outside")
    );
}

#[tokio::test]
async fn extent_members_and_extent_of_a_geometry() {
    let extent = "Extent({xmin: 1, ymin: 2, xmax: 5, ymax: 10, spatialReference: {wkid: 3857}})";
    assert_eq!(gives(&format!("{extent}.type")).await, "\"Extent\"");
    assert_eq!(gives(&format!("{extent}.xmin")).await, "1");
    assert_eq!(gives(&format!("{extent}.yMax")).await, "10");
    assert_eq!(gives(&format!("{extent}.width")).await, "4");
    assert_eq!(gives(&format!("{extent}.height")).await, "8");
    assert_eq!(gives(&format!("{extent}.center.x")).await, "3");
    assert_eq!(gives(&format!("{extent}.center.y")).await, "6");
    assert_eq!(
        gives(&format!("{extent}.center.spatialReference.wkid")).await,
        "3857"
    );
    assert_eq!(gives(&format!("{extent}.zmin")).await, "");
    let of_line = format!("Extent({LINE})");
    assert_eq!(gives(&format!("{of_line}.xmax")).await, "300");
    assert_eq!(gives(&format!("{of_line}.ymax")).await, "400");
    assert_eq!(gives(&format!("{of_line}.type")).await, "\"Extent\"");
    assert!(matches!(run("Extent(null)").await, Value::Null));
}

#[tokio::test]
async fn esri_json_of_each_geometry_type() {
    let point = geometry_of("Point({x: 1, y: 2, z: 3, spatialReference: {wkid: 3857}})").await;
    assert_eq!(
        esri_json(&point).unwrap(),
        json!({"x": 1.0, "y": 2.0, "z": 3.0, "spatialReference": {"wkid": 3857}})
    );
    let line = geometry_of("Polyline({hasM: true, paths: [[[0, 0, 5], [1, 1, 6]]]})").await;
    assert_eq!(
        esri_json(&line).unwrap(),
        json!({"paths": [[[0.0, 0.0, 5.0], [1.0, 1.0, 6.0]]], "hasM": true})
    );
    let polygon = geometry_of("Polygon({rings: [[[0, 0], [1, 0], [1, 1], [0, 0]]]})").await;
    assert_eq!(
        esri_json(&polygon).unwrap(),
        json!({"rings": [[[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]]})
    );
    let extent = geometry_of("Extent({xmin: 1, ymin: 2, xmax: 3, ymax: 4})").await;
    assert_eq!(
        esri_json(&extent).unwrap(),
        json!({"xmin": 1.0, "ymin": 2.0, "xmax": 3.0, "ymax": 4.0})
    );
    let multipoint = geometry_of("Multipoint({points: [[1, 2]]})").await;
    assert_eq!(
        esri_json(&multipoint).unwrap(),
        json!({"points": [[1.0, 2.0]]})
    );
}

#[tokio::test]
async fn from_esri_value_reads_a_dictionary() {
    let value = Value::from_json(&json!({"x": 4, "y": 5, "spatialReference": {"wkid": 2193}}));
    let geometry = from_esri_value(&value).unwrap();
    assert_eq!(esri_json(&geometry).unwrap()["x"], json!(4.0));
    assert!(from_esri_value(&Value::Number(1.0)).is_err());
}

#[tokio::test]
async fn geometry_of_a_feature_a_geometry_and_null() {
    let point = geometry_of("Point({x: 7, y: 8})").await;
    let with_geometry = Feature {
        id: None,
        attributes: Vec::new(),
        geometry: Some(point.as_ref().clone()),
        class: None,
    };
    let without = Feature {
        geometry: None,
        ..with_geometry.clone()
    };
    let globals = globals()
        .with("$feature", Value::Feature(Arc::new(with_geometry)))
        .with("$other", Value::Feature(Arc::new(without)));
    let x = evaluate_with("Geometry($feature).x", &globals)
        .await
        .unwrap();
    assert!(matches!(x, Value::Number(n) if n == 7.0));
    let missing = evaluate_with("Geometry($other)", &globals).await.unwrap();
    assert!(matches!(missing, Value::Null));
    assert_eq!(
        gives("var p = Point({x: 1, y: 1}); Geometry(p) == p").await,
        "true"
    );
    assert!(matches!(run("Geometry(null)").await, Value::Null));
}

#[tokio::test]
async fn area_runs_st_area_and_converts_units() {
    let square = wkb_of(SQUARE).await;
    let (value, query) = asked(
        &format!("Area({SQUARE}, 'hectares')"),
        Answer::Number(20_000.0),
    )
    .await;
    assert_eq!(query.select, "ST_Area(ST_GeomFromWKB($1, 0))");
    assert_eq!(query.binds, vec![Bind::PlanarGeometry(square)]);
    assert_eq!(query.output, Output::Number);
    assert!(matches!(value, Value::Number(n) if n == 2.0));
    let (value, _) = asked(&format!("Area({SQUARE})"), Answer::Number(20_000.0)).await;
    assert!(matches!(value, Value::Number(n) if n == 20_000.0));
    let (value, _) = asked(&format!("Area({SQUARE}, 109404)"), Answer::Number(5.0)).await;
    assert!(matches!(value, Value::Number(n) if n == 5.0));
}

#[tokio::test]
async fn planar_units_refuse_a_geographic_spatial_reference() {
    let source = "Area(Polygon({rings: [[[0, 0], [0, 1], [1, 1], [0, 0]]], \
                  spatialReference: {wkid: 4326}}), 'square-meters')";
    let (result, queries) = evaluate_recording(source, Vec::new()).await;
    assert!(result.unwrap_err().message.contains("geographic"));
    assert!(queries.is_empty());
    assert!(
        fails(&format!("Length({LINE}, 'furlongs')"))
            .await
            .contains("furlongs")
    );
    assert!(
        fails(&format!("Length({LINE}, true)"))
            .await
            .contains("unit")
    );
}

fn line_in(reference: &str) -> String {
    format!("Polyline({{paths: [[[0, 0], [30, 40]]], spatialReference: {reference}}})")
}

async fn number_asked(source: &str, answer: f64) -> f64 {
    match asked(source, Answer::Number(answer)).await.0 {
        Value::Number(n) => n,
        other => panic!("{source} gave {other:?}"),
    }
}

const US_FOOT: f64 = 1200.0 / 3937.0;
const FOOT_WKT: &str = r#"'PROJCS["feet",GEOGCS["NAD83",DATUM["North_American_Datum_1983",SPHEROID["GRS 1980",6378137,298.257222101]],PRIMEM["Greenwich",0],UNIT["degree",0.0174532925199433]],PROJECTION["Transverse_Mercator"],PARAMETER["latitude_of_origin",0],PARAMETER["central_meridian",-75],PARAMETER["scale_factor",0.9996],PARAMETER["false_easting",0],PARAMETER["false_northing",0],UNIT["foot",0.3048]]'"#;

#[tokio::test]
async fn planar_units_convert_from_the_unit_of_the_spatial_reference() {
    for (reference, metres) in [
        ("{wkid: 2263}".to_string(), US_FOOT),
        ("{wkid: 3857}".to_string(), 1.0),
        ("{wkid: 102100}".to_string(), 1.0),
        // projected codes among the geographic 4000s
        ("{wkid: 4647}".to_string(), 1.0),
        ("{wkid: 4547}".to_string(), 1.0),
        (format!("{{wkt: {FOOT_WKT}}}"), 0.3048),
    ] {
        let line = line_in(&reference);
        for (source, answer, expected) in [
            (format!("Length({line})"), 50.0, 50.0),
            (format!("Length({line}, 'meters')"), 50.0, 50.0 * metres),
            (
                format!("Distance({line}, {line}, 'kilometers')"),
                50.0,
                0.05 * metres,
            ),
        ] {
            let got = number_asked(&source, answer).await;
            assert!(
                (got - expected).abs() < 1e-9,
                "{source} {got} not {expected}"
            );
        }
        for source in [
            format!("Buffer({line}, 10, 'meters')"),
            format!("Densify({line}, 10, 'meters')"),
            format!("Generalize({line}, 10, false, 'meters')"),
        ] {
            let (_, query) = asked(&source, Answer::Null).await;
            let Bind::Number(length) = query.binds[1] else {
                panic!("{:?}", query.binds);
            };
            assert!((length - 10.0 / metres).abs() < 1e-9, "{source} {length}");
        }
    }
    let square = SQUARE.replace("3857", "2263");
    let acres = number_asked(&format!("Area({square}, 'acres')"), 500_000.0).await;
    let expected = 500_000.0 * US_FOOT * US_FOOT / 4_046.856_422_4;
    assert!((acres - expected).abs() < 1e-9, "{acres} not {expected}");
}

#[tokio::test]
async fn planar_units_refuse_degrees_and_an_unknown_spatial_reference() {
    // geographic codes outside the 4000s, and one of esri's
    for wkid in [4326, 6318, 7844, 104_199] {
        let line = line_in(&format!("{{wkid: {wkid}}}"));
        let message = fails(&format!("Length({line}, 'meters')")).await;
        assert!(message.contains("geographic"), "{wkid} {message}");
    }
    let line = line_in("{wkid: 999999}");
    let message = fails(&format!("Length({line}, 'meters')")).await;
    assert!(
        message.contains("cannot read the spatial reference"),
        "{message}"
    );
    let message = fails("Length(Polyline({paths: [[[0, 0], [3, 4]]]}), 'meters')").await;
    assert!(message.contains("no spatial reference"), "{message}");
}

#[tokio::test]
async fn acre_codes_are_the_international_acre_and_the_name_matches_it() {
    let by_name = number_asked(&format!("Area({SQUARE}, 'acres')"), 20_000.0).await;
    let by_code = number_asked(&format!("Area({SQUARE}, 109402)"), 20_000.0).await;
    assert_eq!(by_name, by_code);
    assert!((by_name - 20_000.0 / 4_046.856_422_4).abs() < 1e-12);
}

#[tokio::test]
async fn the_geometric_centroid_of_an_array_is_the_mean_of_its_points() {
    let points = "[Point({x: 0, y: 0}), Point({x: 0, y: 1}), Point({x: 1, y: 1})]";
    let (_, query) = asked(&format!("Centroid({points})"), Answer::Null).await;
    let Bind::PlanarGeometry(wkb) = &query.binds[0] else {
        panic!("{:?}", query.binds);
    };
    assert_eq!(type_code(wkb), 4);
    let (_, query) = asked(&format!("Centroid({points}, 'labelPoint')"), Answer::Null).await;
    let Bind::PlanarGeometry(wkb) = &query.binds[0] else {
        panic!("{:?}", query.binds);
    };
    assert_eq!(type_code(wkb), 3);
}

#[tokio::test]
async fn densify_past_the_memory_limit_is_refused_before_the_geometry_is_made() {
    let (result, queries) = evaluate_recording(&format!("Densify({LINE}, 1e-9)"), Vec::new()).await;
    assert!(result.unwrap_err().message.contains("of memory"));
    assert!(queries.is_empty());
    let (result, queries) = evaluate_recording(
        &format!("DensifyGeodetic({LINE}, 1e-9)"),
        vec![Answer::Number(500.0)],
    )
    .await;
    assert!(result.unwrap_err().message.contains("of memory"));
    assert_eq!(
        queries[0].select,
        "ST_Length(ST_GeomFromWKB($1, 4326)::geography) + \
         ST_Perimeter(ST_GeomFromWKB($1, 4326)::geography)"
    );
}

#[tokio::test]
async fn geometry_functions_past_the_memory_limit_are_refused() {
    let wkt = "var w = 'aaaaaaaa'; for (var i = 0; i < 17; i++) { w += w }
               var p = Multipoint({points: Array(1000, [1, 2]), spatialReference: {wkt: w}});";
    assert!(
        fails(&format!("{wkt} p.points"))
            .await
            .contains("of memory")
    );
    let many = "var p = Multipoint({points: Array(100000, [1, 2])});";
    assert!(
        fails(&format!("{many} Union(Array(1000, p))"))
            .await
            .contains("of memory")
    );
}

#[tokio::test]
async fn area_of_an_array_of_points_is_a_ring() {
    let (_, query) = asked(
        "Area([Point({x: 0, y: 0}), Point({x: 0, y: 1}), Point({x: 1, y: 1})])",
        Answer::Number(0.5),
    )
    .await;
    let Bind::PlanarGeometry(wkb) = &query.binds[0] else {
        panic!("{:?}", query.binds);
    };
    assert_eq!(type_code(wkb), 3);
    assert_eq!(count_at(wkb, 9), 4);
}

#[tokio::test]
async fn geodetic_measures_bind_geodetic_geometry() {
    let square = wkb_of(SQUARE).await;
    let (value, query) = asked(
        &format!("AreaGeodetic({SQUARE}, 'square-kilometers')"),
        Answer::Number(3_000_000.0),
    )
    .await;
    assert_eq!(query.select, "ST_Area(ST_GeomFromWKB($1, 4326)::geography)");
    assert_eq!(query.binds, vec![Bind::GeodeticGeometry(square)]);
    assert!(matches!(value, Value::Number(n) if n == 3.0));
    let (value, query) = asked(&format!("LengthGeodetic({LINE})"), Answer::Number(500.0)).await;
    assert_eq!(
        query.select,
        "ST_Length(ST_GeomFromWKB($1, 4326)::geography)"
    );
    assert!(matches!(value, Value::Number(n) if n == 500.0));
    assert!(
        fails(&format!("AreaGeodetic({SQUARE}, 'acres', 'loxodrome')"))
            .await
            .contains("Geodesic")
    );
}

#[tokio::test]
async fn length_of_a_polygon_is_its_perimeter() {
    let (_, query) = asked(&format!("Length({SQUARE})"), Answer::Number(600.0)).await;
    assert_eq!(query.select, "ST_Perimeter(ST_GeomFromWKB($1, 0))");
    let (value, query) = asked(&format!("Length({LINE}, 'feet')"), Answer::Number(0.3048)).await;
    assert_eq!(query.select, "ST_Length(ST_GeomFromWKB($1, 0))");
    assert!(matches!(value, Value::Number(n) if (n - 1.0).abs() < 1e-12));
}

#[tokio::test]
async fn distance_planar_and_geodetic() {
    let (value, query) = asked(
        &format!("Distance({ORIGIN}, {LINE}, 'kilometers')"),
        Answer::Number(2500.0),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_Distance(ST_GeomFromWKB($1, 0), ST_GeomFromWKB($2, 0))"
    );
    assert_eq!(
        query.binds,
        vec![
            Bind::PlanarGeometry(wkb_of(ORIGIN).await),
            Bind::PlanarGeometry(wkb_of(LINE).await)
        ]
    );
    assert!(matches!(value, Value::Number(n) if n == 2.5));
    let (_, query) = asked(
        &format!("DistanceGeodetic({ORIGIN}, Point({{x: 1, y: 1}}), 'meters')"),
        Answer::Number(10.0),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_Distance(ST_GeomFromWKB($1, 4326)::geography, ST_GeomFromWKB($2, 4326)::geography)"
    );
    assert!(matches!(query.binds[1], Bind::GeodeticGeometry(_)));
    assert!(
        fails(&format!("DistanceGeodetic({ORIGIN}, {LINE})"))
            .await
            .contains("Point")
    );
}

#[tokio::test]
async fn geometries_in_two_spatial_references_raise() {
    let other = "Point({x: 0, y: 0, spatialReference: {wkid: 2193}})";
    let (result, queries) =
        evaluate_recording(&format!("Intersects({ORIGIN}, {other})"), Vec::new()).await;
    assert!(
        result
            .unwrap_err()
            .message
            .contains("two spatial references")
    );
    assert!(queries.is_empty());
    // a geometry with no spatial reference matches any
    let (value, _) = asked(
        &format!("Intersects({ORIGIN}, Point({{x: 0, y: 0}}))"),
        Answer::Boolean(true),
    )
    .await;
    assert!(matches!(value, Value::Boolean(true)));
}

#[tokio::test]
async fn buffer_converts_the_distance_and_keeps_the_spatial_reference() {
    let polygon = wkb_of(SQUARE).await;
    let (value, query) = asked(
        &format!("Buffer({ORIGIN}, 2, 'kilometers')"),
        Answer::Geometry(polygon.clone()),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_Buffer(ST_GeomFromWKB($1, 0), $2))"
    );
    assert_eq!(
        query.binds,
        vec![
            Bind::PlanarGeometry(wkb_of(ORIGIN).await),
            Bind::Number(2000.0)
        ]
    );
    assert_eq!(query.output, Output::PlanarGeometry);
    let Value::Geometry(buffered) = value else {
        panic!("{value:?}");
    };
    assert_eq!(buffered.wkb, polygon);
    assert_eq!(
        esri_json(&buffered).unwrap()["spatialReference"],
        json!({"wkid": 3857})
    );
    assert!(
        fails(&format!("Buffer({ORIGIN}, '2')"))
            .await
            .contains("Number")
    );
}

#[tokio::test]
async fn geodetic_buffer_and_densify_return_geodetic_geometry() {
    let polygon = wkb_of(SQUARE).await;
    let (_, query) = asked(
        &format!("BufferGeodetic({ORIGIN}, 1, 'kilometers')"),
        Answer::Geometry(polygon.clone()),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_Buffer(ST_GeomFromWKB($1, 4326)::geography, $2)::geometry)"
    );
    assert_eq!(query.binds[1], Bind::Number(1000.0));
    assert_eq!(query.output, Output::GeodeticGeometry);
    let (result, queries) = evaluate_recording(
        &format!("DensifyGeodetic({LINE}, 50)"),
        vec![Answer::Number(500.0), Answer::Geometry(wkb_of(LINE).await)],
    )
    .await;
    result.unwrap();
    let query = &queries[1];
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_Segmentize(ST_GeomFromWKB($1, 4326)::geography, $2)::geometry)"
    );
    assert_eq!(query.output, Output::GeodeticGeometry);
    let (_, query) = asked(
        &format!("Densify({LINE}, 10)"),
        Answer::Geometry(wkb_of(LINE).await),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_Segmentize(ST_GeomFromWKB($1, 0), $2))"
    );
    assert!(
        fails(&format!("Densify({LINE}, 0)"))
            .await
            .contains("above zero")
    );
}

#[tokio::test]
async fn overlays_keep_the_lower_dimension() {
    let (value, query) = asked(
        &format!("Intersection({SQUARE}, {LINE})"),
        Answer::Geometry(wkb_of(LINE).await),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_CollectionExtract(ST_Intersection(ST_GeomFromWKB($1, 0), \
         ST_GeomFromWKB($2, 0)), 2))"
    );
    assert_eq!(gives_value(&value), "\"Polyline\"");
    let (_, query) = asked(&format!("Difference({SQUARE}, {LINE})"), Answer::Null).await;
    assert!(query.select.contains("ST_Difference"));
    assert!(query.select.ends_with(", 3))"));
    let (_, query) = asked(
        &format!("SymmetricDifference({SQUARE}, {SQUARE})"),
        Answer::Null,
    )
    .await;
    assert!(query.select.contains("ST_SymDifference"));
}

fn gives_value(value: &Value) -> String {
    match value {
        Value::Geometry(_) => format!("\"{}\"", value.type_name()),
        other => format!("{other:?}"),
    }
}

#[tokio::test]
async fn an_empty_result_is_null() {
    let empty_polygon = vec![1, 3, 0, 0, 0, 0, 0, 0, 0];
    let (value, _) = asked(
        &format!("Intersection({SQUARE}, {SQUARE})"),
        Answer::Geometry(empty_polygon),
    )
    .await;
    assert!(matches!(value, Value::Null));
}

#[tokio::test]
async fn clip_takes_an_extent() {
    let extent = "Extent({xmin: 0, ymin: 0, xmax: 50, ymax: 50, spatialReference: {wkid: 3857}})";
    let (_, query) = asked(&format!("Clip({SQUARE}, {extent})"), Answer::Null).await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_CollectionExtract(ST_Intersection(ST_GeomFromWKB($1, 0), \
         ST_GeomFromWKB($2, 0)), 3))"
    );
    assert_eq!(query.binds[1], Bind::PlanarGeometry(wkb_of(extent).await));
    assert!(
        fails(&format!("Clip({SQUARE}, {SQUARE})"))
            .await
            .contains("Extent")
    );
}

#[tokio::test]
async fn relations_run_their_postgis_twin() {
    for (name, function) in [
        ("Contains", "ST_Contains"),
        ("Crosses", "ST_Crosses"),
        ("Disjoint", "ST_Disjoint"),
        ("Equals", "ST_Equals"),
        ("Intersects", "ST_Intersects"),
        ("Overlaps", "ST_Overlaps"),
        ("Touches", "ST_Touches"),
        ("Within", "ST_Within"),
    ] {
        let (value, query) =
            asked(&format!("{name}({SQUARE}, {LINE})"), Answer::Boolean(true)).await;
        assert_eq!(
            query.select,
            format!("{function}(ST_GeomFromWKB($1, 0), ST_GeomFromWKB($2, 0))")
        );
        assert_eq!(query.output, Output::Boolean);
        assert!(matches!(value, Value::Boolean(true)));
    }
    let (_, query) = asked(
        &format!("EnvelopeIntersects({SQUARE}, {LINE})"),
        Answer::Boolean(false),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_GeomFromWKB($1, 0) && ST_GeomFromWKB($2, 0)"
    );
    let (result, queries) =
        evaluate_recording(&format!("Intersects({SQUARE}, null)"), Vec::new()).await;
    assert!(matches!(result.unwrap(), Value::Boolean(false)));
    assert!(queries.is_empty());
    assert!(
        fails(&format!("Contains({SQUARE}, 5)"))
            .await
            .contains("geometry")
    );
}

#[tokio::test]
async fn relate_binds_the_de9im_text() {
    let (_, query) = asked(
        &format!("Relate({SQUARE}, {LINE}, 't*****ff*')"),
        Answer::Boolean(true),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_Relate(ST_GeomFromWKB($1, 0), ST_GeomFromWKB($2, 0), $3)"
    );
    assert_eq!(query.binds[2], Bind::Text("T*****FF*".into()));
    assert!(
        fails(&format!("Relate({SQUARE}, {LINE}, 'TTX')"))
            .await
            .contains("nine")
    );
}

#[tokio::test]
async fn simplicity_tests() {
    let (_, query) = asked(&format!("IsSimple({SQUARE})"), Answer::Boolean(true)).await;
    assert_eq!(query.select, "ST_IsValid(ST_GeomFromWKB($1, 0))");
    let (_, query) = asked(&format!("IsSimple({LINE})"), Answer::Boolean(true)).await;
    assert_eq!(query.select, "ST_IsSimple(ST_GeomFromWKB($1, 0))");
    let (_, query) = asked(
        &format!("IsSelfIntersecting({SQUARE})"),
        Answer::Boolean(false),
    )
    .await;
    assert_eq!(
        query.select,
        "NOT ST_IsSimple(ST_Boundary(ST_GeomFromWKB($1, 0)))"
    );
    let (_, query) = asked(
        &format!("IsSelfIntersecting({LINE})"),
        Answer::Boolean(false),
    )
    .await;
    assert_eq!(query.select, "NOT ST_IsSimple(ST_GeomFromWKB($1, 0))");
}

#[tokio::test]
async fn unary_geometry_functions() {
    let (_, query) = asked(&format!("ConvexHull({LINE})"), Answer::Null).await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_ConvexHull(ST_GeomFromWKB($1, 0)))"
    );
    let (_, query) = asked(&format!("Simplify({SQUARE})"), Answer::Null).await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_CollectionExtract(ST_MakeValid(ST_GeomFromWKB($1, 0)), 3))"
    );
    let (value, query) = asked(
        &format!("Centroid({SQUARE})"),
        Answer::Geometry(wkb_of(ORIGIN).await),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_Centroid(ST_GeomFromWKB($1, 0)))"
    );
    assert_eq!(gives_value(&value), "\"Point\"");
    let (_, query) = asked(&format!("Centroid({SQUARE}, 'labelPoint')"), Answer::Null).await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_PointOnSurface(ST_GeomFromWKB($1, 0)))"
    );
    assert!(
        fails(&format!("Centroid({SQUARE}, 'middle')"))
            .await
            .contains("labelPoint")
    );
}

#[tokio::test]
async fn generalize_maps_remove_degenerate_parts() {
    let (_, query) = asked(&format!("Generalize({LINE}, 5)"), Answer::Null).await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_Simplify(ST_GeomFromWKB($1, 0), $2, true))"
    );
    assert_eq!(query.binds[1], Bind::Number(5.0));
    let (_, query) = asked(
        &format!("Generalize({LINE}, 5, true, 'kilometers')"),
        Answer::Null,
    )
    .await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_Simplify(ST_GeomFromWKB($1, 0), $2, false))"
    );
    assert_eq!(query.binds[1], Bind::Number(5000.0));
}

fn collection(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut wkb = vec![1, 7, 0, 0, 0];
    wkb.extend_from_slice(&(parts.len() as u32).to_le_bytes());
    for part in parts {
        wkb.extend_from_slice(part);
    }
    wkb
}

#[tokio::test]
async fn cut_returns_the_split_pieces() {
    let piece = wkb_of("Polyline({paths: [[[0, 0], [1, 1]]]})").await;
    let other = wkb_of("Polyline({paths: [[[1, 1], [2, 2]]]})").await;
    let cutter = "Polyline({paths: [[[1, 0], [0, 1]]]})";
    let (value, query) = asked(
        &format!("Cut({LINE}, {cutter})"),
        Answer::Geometry(collection(&[piece.clone(), other])),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_Split(ST_GeomFromWKB($1, 0), ST_GeomFromWKB($2, 0)))"
    );
    let Value::Array(pieces) = value else {
        panic!("{value:?}");
    };
    let pieces = lock(&pieces).clone();
    assert_eq!(pieces.len(), 2);
    let Value::Geometry(first) = &pieces[0] else {
        panic!("{pieces:?}");
    };
    assert_eq!(first.wkb, piece);
    assert_eq!(
        first.spatial_reference,
        geometry_of(LINE).await.spatial_reference
    );
    let (value, _) = asked(
        &format!("Cut({LINE}, {cutter})"),
        Answer::Geometry(collection(&[piece])),
    )
    .await;
    assert_eq!(gives_array_length(&value), 0);
    assert!(
        fails(&format!("Cut({LINE}, {ORIGIN})"))
            .await
            .contains("Polyline")
    );
}

fn gives_array_length(value: &Value) -> usize {
    match value {
        Value::Array(items) => lock(items).len(),
        other => panic!("{other:?} is not an Array"),
    }
}

#[tokio::test]
async fn multipart_to_single_part_splits_the_collected_parts() {
    let multipoint = wkb_of("Multipoint({points: [[1, 2], [3, 4]]})").await;
    let (value, query) = asked(
        "MultiPartToSinglePart(Multipoint({points: [[1, 2], [3, 4]]}))",
        Answer::Geometry(multipoint),
    )
    .await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_Collect(ARRAY(SELECT (ST_Dump(ST_GeomFromWKB($1, 0))).geom)))"
    );
    let Value::Array(parts) = value else {
        panic!("{value:?}");
    };
    let parts = lock(&parts).clone();
    assert_eq!(parts.len(), 2);
    assert_eq!(gives_value(&parts[1]), "\"Point\"");
}

#[tokio::test]
async fn union_takes_an_array_or_several_geometries() {
    let (_, query) = asked(&format!("Union([{SQUARE}, {SQUARE}])"), Answer::Null).await;
    assert_eq!(
        query.select,
        "ST_AsBinary(ST_Union(ARRAY[ST_GeomFromWKB($1, 0), ST_GeomFromWKB($2, 0)]))"
    );
    let (_, query) = asked(&format!("Union({LINE}, {LINE}, {LINE})"), Answer::Null).await;
    assert_eq!(query.binds.len(), 3);
    assert!(
        fails(&format!("Union({SQUARE}, {LINE})"))
            .await
            .contains("one type")
    );
    assert!(matches!(run("Union([])").await, Value::Null));
}

#[tokio::test]
async fn angle_and_bearing_use_azimuths() {
    let a = "Point({x: 0, y: 0})";
    let b = "Point({x: 1, y: 1})";
    let c = "Point({x: 2, y: 0})";
    let (value, query) = asked(&format!("Bearing({a}, {b})"), Answer::Number(45.0)).await;
    let bearing = "degrees(ST_Azimuth(ST_GeomFromWKB($1, 0), ST_GeomFromWKB($2, 0)))";
    assert_eq!(
        query.select,
        format!("COALESCE(({bearing}) - 360 * floor(({bearing}) / 360), 0)")
    );
    assert!(matches!(value, Value::Number(n) if n == 45.0));
    let (_, query) = asked(&format!("Angle({a}, {b})"), Answer::Number(45.0)).await;
    assert!(
        query
            .select
            .starts_with(&format!("COALESCE((90 - {bearing})"))
    );
    let (_, query) = asked(&format!("Angle({a}, {b}, {c})"), Answer::Number(90.0)).await;
    assert_eq!(query.binds.len(), 3);
    assert!(query.select.contains(
        "degrees(ST_Azimuth(ST_GeomFromWKB($2, 0), ST_GeomFromWKB($1, 0))) - \
         degrees(ST_Azimuth(ST_GeomFromWKB($2, 0), ST_GeomFromWKB($3, 0)))"
    ));
    assert!(
        fails(&format!("Angle({a}, {LINE})"))
            .await
            .contains("Point")
    );
    assert!(
        fails(&format!("Bearing({a})"))
            .await
            .contains("two or three")
    );
}

#[tokio::test]
async fn null_geometries_give_null_without_a_query() {
    for source in [
        "Area(null)",
        "Buffer(null, 5)",
        "Intersection(null, null)",
        "Centroid(null)",
        "Bearing(null, null)",
    ] {
        let (result, queries) = evaluate_recording(source, Vec::new()).await;
        assert!(matches!(result.unwrap(), Value::Null), "{source}");
        assert!(queries.is_empty(), "{source}");
    }
}

#[tokio::test]
async fn database_errors_raise() {
    let (result, _) = evaluate_recording(&format!("Area({SQUARE})"), Vec::new()).await;
    assert!(result.unwrap_err().message.contains("no canned answer"));
    let (result, _) =
        evaluate_recording(&format!("Area({SQUARE})"), vec![Answer::Text("x".into())]).await;
    assert!(result.unwrap_err().message.contains("wrong kind of answer"));
}
