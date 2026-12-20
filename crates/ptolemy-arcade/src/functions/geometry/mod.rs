// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

mod esri;
mod shape;

use std::sync::Arc;

use serde_json::Value as Json;

use super::GEOMETRY;
use crate::ArcadeError;
use crate::host::{Answer, Bind, GeometryQuery, Host, Output};
use crate::value::{Geometry, SpatialReference, Value, geometry_type_name, lock, to_text};
use shape::{Parts, Shape, Vertex};

pub fn handles(name: &str, arguments: &[Value]) -> bool {
    GEOMETRY.contains(&name)
        || (name == "equals" && matches!(arguments, [Value::Geometry(_), Value::Geometry(_), ..]))
}

pub async fn call<H: Host>(
    name: &str,
    arguments: &[Value],
    host: &mut H,
) -> Result<Value, ArcadeError> {
    let (query, expected) = match plan(name, arguments)? {
        Step::Done(value) => return Ok(value),
        Step::Query(query, expected) => (query, expected),
    };
    let answer = host
        .run_geometry_query(query)
        .await
        .map_err(|e| ArcadeError::new(format!("{name} failed in the database: {e}")))?;
    expected.value(name, answer)
}

pub fn member(geometry: &Geometry, name: &str) -> Result<Option<Value>, ArcadeError> {
    let shape = shape::read_wkb(&geometry.wkb)?;
    let name = name.to_ascii_lowercase();
    let value = match name.as_str() {
        "type" => Value::text(geometry_type_name(geometry)),
        "spatialreference" => match &geometry.spatial_reference {
            Some(reference) => Value::from_json(&esri::spatial_reference_json(reference)),
            None => Value::Null,
        },
        "hasz" => Value::Boolean(shape.has_z),
        "hasm" => Value::Boolean(shape.has_m),
        _ if geometry.is_extent => return extent_member(geometry, &shape, &name),
        _ => return shape_member(geometry, &shape, &name),
    };
    Ok(Some(value))
}

fn extent_member(
    geometry: &Geometry,
    shape: &Shape,
    name: &str,
) -> Result<Option<Value>, ArcadeError> {
    let [x0, y0, x1, y1] = shape
        .bounds()
        .ok_or_else(|| ArcadeError::new("an Extent has no corners"))?;
    Ok(Some(match name {
        "xmin" => Value::Number(x0),
        "ymin" => Value::Number(y0),
        "xmax" => Value::Number(x1),
        "ymax" => Value::Number(y1),
        "width" => Value::Number(x1 - x0),
        "height" => Value::Number(y1 - y0),
        // extents are stored as their 2d rectangle
        "zmin" | "zmax" | "mmin" | "mmax" => Value::Null,
        "center" => {
            let center = Vertex {
                x: (x0 + x1) / 2.0,
                y: (y0 + y1) / 2.0,
                z: 0.0,
                m: 0.0,
            };
            point_value(center, shape, geometry)?
        }
        _ => return Ok(None),
    }))
}

fn point_value(vertex: Vertex, like: &Shape, geometry: &Geometry) -> Result<Value, ArcadeError> {
    let point = Shape {
        parts: Parts::Point(vertex),
        has_z: like.has_z,
        has_m: like.has_m,
    };
    Ok(Value::Geometry(Arc::new(Geometry {
        wkb: shape::wkb(&point)?,
        spatial_reference: geometry.spatial_reference.clone(),
        is_extent: false,
    })))
}

fn point_array(path: &[Vertex], shape: &Shape, geometry: &Geometry) -> Result<Value, ArcadeError> {
    let points = path
        .iter()
        .map(|vertex| point_value(*vertex, shape, geometry))
        .collect::<Result<_, _>>()?;
    Ok(Value::array(points))
}

fn path_arrays(
    paths: &[Vec<Vertex>],
    shape: &Shape,
    geometry: &Geometry,
) -> Result<Value, ArcadeError> {
    let paths = paths
        .iter()
        .map(|path| point_array(path, shape, geometry))
        .collect::<Result<_, _>>()?;
    Ok(Value::array(paths))
}

fn shape_member(
    geometry: &Geometry,
    shape: &Shape,
    name: &str,
) -> Result<Option<Value>, ArcadeError> {
    let optional = |wanted: bool, ordinate: f64| {
        if wanted {
            Value::Number(ordinate)
        } else {
            Value::Null
        }
    };
    Ok(Some(match (&shape.parts, name) {
        (Parts::Point(vertex), "x") => Value::Number(vertex.x),
        (Parts::Point(vertex), "y") => Value::Number(vertex.y),
        (Parts::Point(vertex), "z") => optional(shape.has_z, vertex.z),
        (Parts::Point(vertex), "m") => optional(shape.has_m, vertex.m),
        (Parts::Multipoint(points), "points") => point_array(points, shape, geometry)?,
        (Parts::Polyline(paths), "paths") => path_arrays(paths, shape, geometry)?,
        (Parts::Polygon(polygons), "rings") => {
            path_arrays(&Shape::esri_rings(polygons), shape, geometry)?
        }
        _ => return Ok(None),
    }))
}

pub fn esri_json(geometry: &Geometry) -> Result<Json, ArcadeError> {
    esri::write(geometry)
}

pub fn from_esri_value(value: &Value) -> Result<Arc<Geometry>, ArcadeError> {
    match value {
        Value::Dictionary(_) => Ok(Arc::new(esri::read(&json_of_value(value)?)?)),
        other => Err(ArcadeError::new(format!(
            "a geometry definition is a Dictionary, not a {}",
            other.type_name()
        ))),
    }
}

fn json_of_value(value: &Value) -> Result<Json, ArcadeError> {
    match value {
        Value::Geometry(geometry) => esri::write(geometry),
        Value::Array(items) => {
            let items = lock(items).clone();
            items.iter().map(json_of_value).collect()
        }
        Value::Dictionary(dictionary) => {
            let entries = lock(dictionary).entries().to_vec();
            entries
                .iter()
                .map(|(key, item)| Ok((key.clone(), json_of_value(item)?)))
                .collect::<Result<_, ArcadeError>>()
                .map(Json::Object)
        }
        other => other.to_json(),
    }
}

fn definition(name: &str, value: &Value) -> Result<Geometry, ArcadeError> {
    match value {
        Value::Dictionary(_) => esri::read(&json_of_value(value)?),
        Value::Text(text) => {
            let json = serde_json::from_str(text)
                .map_err(|e| ArcadeError::new(format!("{name} cannot read the JSON text: {e}")))?;
            esri::read(&json)
        }
        other => Err(ArcadeError::new(format!(
            "{name} takes a Dictionary or JSON text, not a {}",
            other.type_name()
        ))),
    }
}

fn takes(name: &str, expected: &str) -> ArcadeError {
    ArcadeError::new(format!("{name} takes {expected}"))
}

enum Step {
    Done(Value),
    Query(GeometryQuery, Expected),
}

enum Expected {
    Boolean,
    // the database answers in metres or the CRS's units, divided here by the unit's size
    Number { unit_size: f64 },
    Geometry(Option<SpatialReference>),
    // Cut gives an empty array when the cutter leaves the geometry whole
    CutPieces(Option<SpatialReference>),
    Parts(Option<SpatialReference>),
}

impl Expected {
    fn value(self, name: &str, answer: Answer) -> Result<Value, ArcadeError> {
        match (self, answer) {
            (Expected::Boolean, Answer::Boolean(b)) => Ok(Value::Boolean(b)),
            (Expected::Number { unit_size }, Answer::Number(n)) => Ok(Value::Number(n / unit_size)),
            (Expected::Geometry(reference), Answer::Geometry(wkb)) => {
                if shape::read_wkb(&wkb)?.vertices().is_empty() {
                    return Ok(Value::Null);
                }
                Ok(Value::Geometry(Arc::new(Geometry {
                    wkb,
                    spatial_reference: reference,
                    is_extent: false,
                })))
            }
            (Expected::CutPieces(reference), Answer::Geometry(wkb)) => {
                let pieces = geometries(&wkb, reference)?;
                if pieces.len() < 2 {
                    return Ok(Value::array(Vec::new()));
                }
                Ok(Value::array(pieces))
            }
            (Expected::Parts(reference), Answer::Geometry(wkb)) => {
                Ok(Value::array(geometries(&wkb, reference)?))
            }
            (Expected::CutPieces(_) | Expected::Parts(_), Answer::Null) => {
                Ok(Value::array(Vec::new()))
            }
            (_, Answer::Null) => Ok(Value::Null),
            (_, answer) => Err(ArcadeError::new(format!(
                "{name} got the wrong kind of answer from the database: {answer:?}"
            ))),
        }
    }
}

fn geometries(wkb: &[u8], reference: Option<SpatialReference>) -> Result<Vec<Value>, ArcadeError> {
    let mut values = Vec::new();
    for part in shape::split_wkb(wkb)? {
        if shape::read_wkb(&part)?.vertices().is_empty() {
            continue;
        }
        values.push(Value::Geometry(Arc::new(Geometry {
            wkb: part,
            spatial_reference: reference.clone(),
            is_extent: false,
        })));
    }
    Ok(values)
}

#[derive(Default)]
struct Binds(Vec<Bind>);

impl Binds {
    fn push(&mut self, bind: Bind) -> String {
        self.0.push(bind);
        format!("${}", self.0.len())
    }

    fn planar(&mut self, geometry: &Geometry) -> String {
        let placeholder = self.push(Bind::PlanarGeometry(geometry.wkb.clone()));
        format!("ST_GeomFromWKB({placeholder}, 0)")
    }

    fn geodetic(&mut self, geometry: &Geometry) -> String {
        let placeholder = self.push(Bind::GeodeticGeometry(geometry.wkb.clone()));
        format!("ST_GeomFromWKB({placeholder}, 4326)::geography")
    }

    fn query(self, select: String, output: Output) -> GeometryQuery {
        GeometryQuery {
            select,
            binds: self.0,
            output,
        }
    }
}

fn geometry_argument(name: &str, value: &Value) -> Result<Option<Arc<Geometry>>, ArcadeError> {
    match value {
        Value::Null => Ok(None),
        Value::Geometry(geometry) => Ok(Some(geometry.clone())),
        Value::Feature(feature) => Ok(feature.geometry.clone().map(Arc::new)),
        other => Err(ArcadeError::new(format!(
            "{name} takes a geometry or a Feature, not a {}",
            other.type_name()
        ))),
    }
}

fn typed_argument(
    name: &str,
    value: &Value,
    types: &[&str],
) -> Result<Option<Arc<Geometry>>, ArcadeError> {
    let geometry = geometry_argument(name, value)?;
    if let Some(geometry) = &geometry
        && !types.contains(&geometry_type_name(geometry))
    {
        return Err(ArcadeError::new(format!(
            "{name} takes a {}, not a {}",
            types.join(" or "),
            geometry_type_name(geometry)
        )));
    }
    Ok(geometry)
}

#[derive(Clone, Copy)]
enum PointList {
    Ring,
    Path,
    Points,
}

fn measured_argument(
    name: &str,
    value: &Value,
    list: PointList,
) -> Result<Option<Arc<Geometry>>, ArcadeError> {
    let Value::Array(items) = value else {
        return geometry_argument(name, value);
    };
    let items = lock(items).clone();
    let mut points = Vec::new();
    for item in &items {
        match typed_argument(name, item, &["Point"])? {
            Some(point) => points.push(point),
            None => return Err(ArcadeError::new(format!("{name} got a null in its Array"))),
        }
    }
    let spatial_reference = common_reference(name, &points)?;
    let shapes = points
        .iter()
        .map(|point| shape::read_wkb(&point.wkb))
        .collect::<Result<Vec<_>, _>>()?;
    let vertices: Vec<Vertex> = shapes.iter().flat_map(Shape::vertices).collect();
    let parts = match list {
        PointList::Ring => Parts::Polygon(vec![vec![shape::closed_ring(vertices)?]]),
        PointList::Path => Parts::Polyline(vec![vertices]),
        PointList::Points => Parts::Multipoint(vertices),
    };
    let shape = Shape {
        parts,
        has_z: shapes.iter().all(|s| s.has_z),
        has_m: shapes.iter().all(|s| s.has_m),
    };
    Ok(Some(Arc::new(Geometry {
        wkb: shape::wkb(&shape)?,
        spatial_reference,
        is_extent: false,
    })))
}

fn common_reference(
    name: &str,
    geometries: &[Arc<Geometry>],
) -> Result<Option<SpatialReference>, ArcadeError> {
    let mut found: Option<&SpatialReference> = None;
    for reference in geometries
        .iter()
        .filter_map(|g| g.spatial_reference.as_ref())
    {
        match found {
            Some(earlier) if earlier != reference => {
                return Err(ArcadeError::new(format!(
                    "{name} got geometries in two spatial references, {earlier:?} and {reference:?}"
                )));
            }
            _ => found = Some(reference),
        }
    }
    Ok(found.cloned())
}

fn is_geographic(reference: &SpatialReference) -> bool {
    match reference {
        SpatialReference::Wkid(wkid) => {
            // epsg numbers most geographic CRSs from 4000 to 4999, esri from 104000 to 104999
            (4000..5000).contains(wkid) || (104_000..105_000).contains(wkid)
        }
        SpatialReference::Wkt(wkt) => {
            let wkt = wkt.trim_start().to_ascii_uppercase();
            wkt.starts_with("GEOGCS") || wkt.starts_with("GEOGCRS")
        }
    }
}

struct Unit {
    name: &'static str,
    // esriSRUnitType, esriSRUnit2Type and ArcGIS Pro area unit codes
    code: Option<u32>,
    metres: f64,
}

const US_FOOT: f64 = 1200.0 / 3937.0;
const US_MILE: f64 = 5280.0 * US_FOOT;

const LINEAR_UNITS: &[Unit] = &[
    Unit {
        name: "centimeters",
        code: Some(1033),
        metres: 0.01,
    },
    Unit {
        name: "decimeters",
        code: Some(109_005),
        metres: 0.1,
    },
    Unit {
        name: "feet",
        code: Some(9002),
        metres: 0.3048,
    },
    Unit {
        name: "inches",
        code: Some(109_008),
        metres: 0.0254,
    },
    Unit {
        name: "kilometers",
        code: Some(9036),
        metres: 1000.0,
    },
    Unit {
        name: "meters",
        code: Some(9001),
        metres: 1.0,
    },
    Unit {
        name: "miles",
        code: Some(9093),
        metres: 1609.344,
    },
    Unit {
        name: "millimeters",
        code: Some(1025),
        metres: 0.001,
    },
    Unit {
        name: "nautical-miles",
        code: Some(9030),
        metres: 1852.0,
    },
    Unit {
        name: "us-feet",
        code: Some(9003),
        metres: US_FOOT,
    },
    Unit {
        name: "us-miles",
        code: Some(9035),
        metres: US_MILE,
    },
    Unit {
        name: "yards",
        code: Some(9096),
        metres: 0.9144,
    },
];

const AREA_UNITS: &[Unit] = &[
    Unit {
        name: "acres",
        code: Some(109_403),
        metres: 4_046.856_422_4,
    },
    Unit {
        name: "hectares",
        code: Some(109_401),
        metres: 10_000.0,
    },
    Unit {
        name: "square-centimeters",
        code: Some(109_451),
        metres: 1e-4,
    },
    Unit {
        name: "square-decimeters",
        code: Some(109_450),
        metres: 0.01,
    },
    Unit {
        name: "square-feet",
        code: Some(109_405),
        metres: 0.092_903_04,
    },
    Unit {
        name: "square-inches",
        code: Some(109_453),
        metres: 0.000_645_16,
    },
    Unit {
        name: "square-kilometers",
        code: Some(109_414),
        metres: 1e6,
    },
    Unit {
        name: "square-meters",
        code: Some(109_404),
        metres: 1.0,
    },
    Unit {
        name: "square-miles",
        code: Some(109_439),
        metres: 2_589_988.110_336,
    },
    Unit {
        name: "square-millimeters",
        code: Some(109_452),
        metres: 1e-6,
    },
    Unit {
        name: "square-us-feet",
        code: None,
        metres: US_FOOT * US_FOOT,
    },
    Unit {
        name: "square-us-miles",
        code: None,
        metres: US_MILE * US_MILE,
    },
    Unit {
        name: "square-yards",
        code: Some(109_442),
        metres: 0.836_127_36,
    },
];

fn unit_size(name: &str, unit: &Value, units: &[Unit]) -> Result<f64, ArcadeError> {
    let found = match unit {
        Value::Text(text) => units.iter().find(|u| u.name.eq_ignore_ascii_case(text)),
        Value::Number(code) => units
            .iter()
            .find(|u| u.code.is_some_and(|c| f64::from(c) == *code)),
        other => {
            return Err(ArcadeError::new(format!(
                "{name} takes a unit name or code, not a {}",
                other.type_name()
            )));
        }
    };
    match found {
        Some(unit) => Ok(unit.metres),
        None => Err(ArcadeError::new(format!(
            "{name} has no unit {}",
            to_text(unit)?
        ))),
    }
}

fn planar_unit_size(
    name: &str,
    unit: Option<&Value>,
    units: &[Unit],
    reference: Option<&SpatialReference>,
) -> Result<f64, ArcadeError> {
    let Some(unit) = unit else {
        return Ok(1.0);
    };
    // planar unit arguments convert from metres, which a geographic CRS is not in
    if let Some(reference) = reference.filter(|r| is_geographic(r)) {
        return Err(ArcadeError::new(format!(
            "{name} cannot give a unit for a geometry in the geographic spatial reference \
             {reference:?}, use the geodetic function"
        )));
    }
    unit_size(name, unit, units)
}

fn geodetic_unit_size(
    name: &str,
    unit: Option<&Value>,
    units: &[Unit],
) -> Result<f64, ArcadeError> {
    unit.map_or(Ok(1.0), |unit| unit_size(name, unit, units))
}

fn require_geodesic(name: &str, curve_type: Option<&Value>) -> Result<(), ArcadeError> {
    // postgis geography measures along geodesics on the spheroid
    match curve_type {
        None => Ok(()),
        Some(Value::Text(text)) if text.eq_ignore_ascii_case("geodesic") => Ok(()),
        Some(other) => Err(ArcadeError::new(format!(
            "{name} supports only the Geodesic curve type, not {}",
            to_text(other)?
        ))),
    }
}

fn number_argument(name: &str, value: &Value, what: &str) -> Result<f64, ArcadeError> {
    match value {
        Value::Number(n) => Ok(*n),
        other => Err(ArcadeError::new(format!(
            "{name} takes a Number as its {what}, not a {}",
            other.type_name()
        ))),
    }
}

fn is_areal(geometry: &Geometry) -> bool {
    matches!(geometry_type_name(geometry), "Polygon" | "Extent")
}

fn collection_extract_type(geometry: &Geometry) -> u8 {
    match geometry_type_name(geometry) {
        "Point" | "Multipoint" => 1,
        "Polyline" => 2,
        _ => 3,
    }
}

fn plan(name: &str, arguments: &[Value]) -> Result<Step, ArcadeError> {
    match name {
        "point" | "multipoint" | "polyline" | "polygon" => {
            constructed(name, arguments).map(Step::Done)
        }
        "extent" => extent(arguments).map(Step::Done),
        "geometry" => geometry(arguments).map(Step::Done),
        "area" | "areageodetic" | "length" | "lengthgeodetic" => measure(name, arguments),
        "distance" => distance(arguments),
        "distancegeodetic" => distance_geodetic(arguments),
        "buffer" | "buffergeodetic" | "densify" | "densifygeodetic" => by_distance(name, arguments),
        "generalize" => generalize(arguments),
        "centroid" => centroid(arguments),
        "convexhull" | "simplify" | "multiparttosinglepart" => unary(name, arguments),
        "clip" | "difference" | "intersection" | "symmetricdifference" => overlay(name, arguments),
        "cut" => cut(arguments),
        "union" => union(arguments),
        "relate" => relate(arguments),
        "contains" | "crosses" | "disjoint" | "envelopeintersects" | "equals" | "intersects"
        | "overlaps" | "touches" | "within" => relation(name, arguments),
        "isselfintersecting" | "issimple" => simplicity(name, arguments),
        "angle" | "bearing" => direction(name, arguments),
        other => Err(ArcadeError::new(format!(
            "{other} is not a geometry function"
        ))),
    }
}

fn constructed(name: &str, arguments: &[Value]) -> Result<Value, ArcadeError> {
    let expected = match name {
        "point" => "Point",
        "multipoint" => "Multipoint",
        "polyline" => "Polyline",
        _ => "Polygon",
    };
    let [definition_value] = arguments else {
        return Err(takes(name, "one Dictionary or JSON text"));
    };
    let geometry = definition(name, definition_value)?;
    let found = geometry_type_name(&geometry);
    if found != expected {
        return Err(ArcadeError::new(format!(
            "{name} got the definition of a {found}, not a {expected}"
        )));
    }
    Ok(Value::Geometry(Arc::new(geometry)))
}

fn extent(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let [argument] = arguments else {
        return Err(takes(
            "Extent",
            "one geometry, Feature, Dictionary or JSON text",
        ));
    };
    if matches!(argument, Value::Dictionary(_) | Value::Text(_)) {
        let geometry = definition("Extent", argument)?;
        if !geometry.is_extent {
            return Err(ArcadeError::new(format!(
                "Extent got the definition of a {}, not an Extent",
                geometry_type_name(&geometry)
            )));
        }
        return Ok(Value::Geometry(Arc::new(geometry)));
    }
    let Some(geometry) = geometry_argument("Extent", argument)? else {
        return Ok(Value::Null);
    };
    let Some(bounds) = shape::read_wkb(&geometry.wkb)?.bounds() else {
        return Ok(Value::Null);
    };
    Ok(Value::Geometry(Arc::new(Geometry {
        wkb: shape::wkb(&shape::rectangle(bounds))?,
        spatial_reference: geometry.spatial_reference.clone(),
        is_extent: true,
    })))
}

fn geometry(arguments: &[Value]) -> Result<Value, ArcadeError> {
    let [argument] = arguments else {
        return Err(takes(
            "Geometry",
            "one Feature, geometry, Dictionary or JSON text",
        ));
    };
    match argument {
        Value::Dictionary(_) | Value::Text(_) => {
            Ok(Value::Geometry(Arc::new(definition("Geometry", argument)?)))
        }
        _ => Ok(geometry_argument("Geometry", argument)?.map_or(Value::Null, Value::Geometry)),
    }
}

fn measure(name: &str, arguments: &[Value]) -> Result<Step, ArcadeError> {
    let geodetic = name.ends_with("geodetic");
    let is_area = name.starts_with("area");
    let maximum = if geodetic { 3 } else { 2 };
    if arguments.is_empty() || arguments.len() > maximum {
        let expected = if geodetic {
            "a geometry, an optional unit and an optional curve type"
        } else {
            "a geometry and an optional unit"
        };
        return Err(takes(name, expected));
    }
    let list = if is_area {
        PointList::Ring
    } else {
        PointList::Path
    };
    let Some(geometry) = measured_argument(name, &arguments[0], list)? else {
        return Ok(Step::Done(Value::Null));
    };
    let units = if is_area { AREA_UNITS } else { LINEAR_UNITS };
    let function = match (is_area, is_areal(&geometry)) {
        (true, _) => "ST_Area",
        (false, true) => "ST_Perimeter",
        (false, false) => "ST_Length",
    };
    let mut binds = Binds::default();
    let (input, unit_size) = if geodetic {
        require_geodesic(name, arguments.get(2))?;
        (
            binds.geodetic(&geometry),
            geodetic_unit_size(name, arguments.get(1), units)?,
        )
    } else {
        let reference = geometry.spatial_reference.as_ref();
        (
            binds.planar(&geometry),
            planar_unit_size(name, arguments.get(1), units, reference)?,
        )
    };
    Ok(Step::Query(
        binds.query(format!("{function}({input})"), Output::Number),
        Expected::Number { unit_size },
    ))
}

fn distance(arguments: &[Value]) -> Result<Step, ArcadeError> {
    let name = "Distance";
    if !(2..=3).contains(&arguments.len()) {
        return Err(takes(name, "two geometries and an optional unit"));
    }
    let first = measured_argument(name, &arguments[0], PointList::Points)?;
    let second = measured_argument(name, &arguments[1], PointList::Points)?;
    let (Some(first), Some(second)) = (first, second) else {
        return Ok(Step::Done(Value::Null));
    };
    let reference = common_reference(name, &[first.clone(), second.clone()])?;
    let unit_size = planar_unit_size(name, arguments.get(2), LINEAR_UNITS, reference.as_ref())?;
    let mut binds = Binds::default();
    let first = binds.planar(&first);
    let second = binds.planar(&second);
    Ok(Step::Query(
        binds.query(format!("ST_Distance({first}, {second})"), Output::Number),
        Expected::Number { unit_size },
    ))
}

fn distance_geodetic(arguments: &[Value]) -> Result<Step, ArcadeError> {
    let name = "DistanceGeodetic";
    if !(2..=4).contains(&arguments.len()) {
        return Err(takes(
            name,
            "two Points, an optional unit and an optional curve type",
        ));
    }
    let first = typed_argument(name, &arguments[0], &["Point"])?;
    let second = typed_argument(name, &arguments[1], &["Point"])?;
    let (Some(first), Some(second)) = (first, second) else {
        return Ok(Step::Done(Value::Null));
    };
    common_reference(name, &[first.clone(), second.clone()])?;
    require_geodesic(name, arguments.get(3))?;
    let unit_size = geodetic_unit_size(name, arguments.get(2), LINEAR_UNITS)?;
    let mut binds = Binds::default();
    let first = binds.geodetic(&first);
    let second = binds.geodetic(&second);
    Ok(Step::Query(
        binds.query(format!("ST_Distance({first}, {second})"), Output::Number),
        Expected::Number { unit_size },
    ))
}

fn by_distance(name: &str, arguments: &[Value]) -> Result<Step, ArcadeError> {
    let geodetic = name.ends_with("geodetic");
    let (function, what) = if name.starts_with("buffer") {
        ("ST_Buffer", "distance")
    } else {
        ("ST_Segmentize", "maximum segment length")
    };
    let maximum = if geodetic { 4 } else { 3 };
    if !(2..=maximum).contains(&arguments.len()) {
        return Err(takes(
            name,
            &format!("a geometry, a {what} and an optional unit"),
        ));
    }
    let length = number_argument(name, &arguments[1], what)?;
    if function == "ST_Segmentize" && length <= 0.0 {
        return Err(ArcadeError::new(format!(
            "{name} takes a {what} above zero, not {length}"
        )));
    }
    let Some(geometry) = geometry_argument(name, &arguments[0])? else {
        return Ok(Step::Done(Value::Null));
    };
    let reference = geometry.spatial_reference.clone();
    let mut binds = Binds::default();
    let (select, output) = if geodetic {
        require_geodesic(name, arguments.get(3))?;
        let metres = length * geodetic_unit_size(name, arguments.get(2), LINEAR_UNITS)?;
        let input = binds.geodetic(&geometry);
        let length = binds.push(Bind::Number(metres));
        (
            format!("ST_AsBinary({function}({input}, {length})::geometry)"),
            Output::GeodeticGeometry,
        )
    } else {
        let unit_size = planar_unit_size(name, arguments.get(2), LINEAR_UNITS, reference.as_ref())?;
        let input = binds.planar(&geometry);
        let length = binds.push(Bind::Number(length * unit_size));
        (
            format!("ST_AsBinary({function}({input}, {length}))"),
            Output::PlanarGeometry,
        )
    };
    Ok(Step::Query(
        binds.query(select, output),
        Expected::Geometry(reference),
    ))
}

fn generalize(arguments: &[Value]) -> Result<Step, ArcadeError> {
    let name = "Generalize";
    if !(2..=4).contains(&arguments.len()) {
        return Err(takes(
            name,
            "a geometry, a maximum deviation, an optional Boolean and an optional unit",
        ));
    }
    let deviation = number_argument(name, &arguments[1], "maximum deviation")?;
    let remove_degenerate_parts = match arguments.get(2) {
        None => false,
        Some(Value::Boolean(remove)) => *remove,
        Some(other) => {
            return Err(ArcadeError::new(format!(
                "{name} takes a Boolean for removeDegenerateParts, not a {}",
                other.type_name()
            )));
        }
    };
    let Some(geometry) = geometry_argument(name, &arguments[0])? else {
        return Ok(Step::Done(Value::Null));
    };
    let reference = geometry.spatial_reference.clone();
    let unit_size = planar_unit_size(name, arguments.get(3), LINEAR_UNITS, reference.as_ref())?;
    let mut binds = Binds::default();
    let input = binds.planar(&geometry);
    let tolerance = binds.push(Bind::Number(deviation * unit_size));
    // ST_Simplify's third argument keeps parts that collapse below the tolerance
    let keep_collapsed = !remove_degenerate_parts;
    let select = format!("ST_AsBinary(ST_Simplify({input}, {tolerance}, {keep_collapsed}))");
    Ok(Step::Query(
        binds.query(select, Output::PlanarGeometry),
        Expected::Geometry(reference),
    ))
}

fn centroid(arguments: &[Value]) -> Result<Step, ArcadeError> {
    let name = "Centroid";
    if !(1..=2).contains(&arguments.len()) {
        return Err(takes(name, "a geometry and an optional algorithm"));
    }
    let function = match arguments.get(1) {
        None => "ST_Centroid",
        Some(Value::Text(text)) if text.eq_ignore_ascii_case("geometric") => "ST_Centroid",
        Some(Value::Text(text)) if text.eq_ignore_ascii_case("labelpoint") => "ST_PointOnSurface",
        Some(other) => {
            return Err(ArcadeError::new(format!(
                "{name} takes geometric or labelPoint as its algorithm, not {}",
                to_text(other)?
            )));
        }
    };
    let Some(geometry) = measured_argument(name, &arguments[0], PointList::Ring)? else {
        return Ok(Step::Done(Value::Null));
    };
    let mut binds = Binds::default();
    let input = binds.planar(&geometry);
    Ok(Step::Query(
        binds.query(
            format!("ST_AsBinary({function}({input}))"),
            Output::PlanarGeometry,
        ),
        Expected::Geometry(geometry.spatial_reference.clone()),
    ))
}

fn unary(name: &str, arguments: &[Value]) -> Result<Step, ArcadeError> {
    let [argument] = arguments else {
        return Err(takes(name, "one geometry"));
    };
    let Some(geometry) = geometry_argument(name, argument)? else {
        return Ok(Step::Done(Value::Null));
    };
    let reference = geometry.spatial_reference.clone();
    let mut binds = Binds::default();
    let input = binds.planar(&geometry);
    let (select, expected) = match name {
        "convexhull" => (
            format!("ST_AsBinary(ST_ConvexHull({input}))"),
            Expected::Geometry(reference),
        ),
        "simplify" => (
            format!(
                "ST_AsBinary(ST_CollectionExtract(ST_MakeValid({input}), {}))",
                collection_extract_type(&geometry)
            ),
            Expected::Geometry(reference),
        ),
        _ => (
            format!("ST_AsBinary(ST_Collect(ARRAY(SELECT (ST_Dump({input})).geom)))"),
            Expected::Parts(reference),
        ),
    };
    Ok(Step::Query(
        binds.query(select, Output::PlanarGeometry),
        expected,
    ))
}

struct GeometryPair {
    first: Arc<Geometry>,
    second: Arc<Geometry>,
    spatial_reference: Option<SpatialReference>,
}

fn two_geometries(
    name: &str,
    first: &Value,
    second: &Value,
) -> Result<Option<GeometryPair>, ArcadeError> {
    let first = geometry_argument(name, first)?;
    let second = geometry_argument(name, second)?;
    let (Some(first), Some(second)) = (first, second) else {
        return Ok(None);
    };
    let spatial_reference = common_reference(name, &[first.clone(), second.clone()])?;
    Ok(Some(GeometryPair {
        first,
        second,
        spatial_reference,
    }))
}

fn overlay(name: &str, arguments: &[Value]) -> Result<Step, ArcadeError> {
    let [first, second] = arguments else {
        return Err(takes(name, "two geometries"));
    };
    let Some(pair) = two_geometries(name, first, second)? else {
        return Ok(Step::Done(Value::Null));
    };
    if name == "clip" && !pair.second.is_extent {
        return Err(ArcadeError::new(format!(
            "Clip takes an Extent as its envelope, not a {}",
            geometry_type_name(&pair.second)
        )));
    }
    let first_type = collection_extract_type(&pair.first);
    let (function, kept) = match name {
        "intersection" => (
            "ST_Intersection",
            first_type.min(collection_extract_type(&pair.second)),
        ),
        "clip" => ("ST_Intersection", first_type),
        "difference" => ("ST_Difference", first_type),
        _ => ("ST_SymDifference", first_type),
    };
    let mut binds = Binds::default();
    let first = binds.planar(&pair.first);
    let second = binds.planar(&pair.second);
    let select =
        format!("ST_AsBinary(ST_CollectionExtract({function}({first}, {second}), {kept}))");
    Ok(Step::Query(
        binds.query(select, Output::PlanarGeometry),
        Expected::Geometry(pair.spatial_reference),
    ))
}

fn cut(arguments: &[Value]) -> Result<Step, ArcadeError> {
    let name = "Cut";
    let [target, cutter] = arguments else {
        return Err(takes(name, "a Polyline or Polygon and a cutting Polyline"));
    };
    typed_argument(name, target, &["Polyline", "Polygon"])?;
    typed_argument(name, cutter, &["Polyline"])?;
    let Some(pair) = two_geometries(name, target, cutter)? else {
        return Ok(Step::Done(Value::array(Vec::new())));
    };
    let mut binds = Binds::default();
    let target = binds.planar(&pair.first);
    let cutter = binds.planar(&pair.second);
    Ok(Step::Query(
        binds.query(
            format!("ST_AsBinary(ST_Split({target}, {cutter}))"),
            Output::PlanarGeometry,
        ),
        Expected::CutPieces(pair.spatial_reference),
    ))
}

fn union(arguments: &[Value]) -> Result<Step, ArcadeError> {
    let name = "Union";
    let items = match arguments {
        [Value::Array(items)] => lock(items).clone(),
        [] => {
            return Err(takes(
                name,
                "an Array of geometries or one or more geometries",
            ));
        }
        _ => arguments.to_vec(),
    };
    let mut geometries = Vec::new();
    for item in &items {
        match geometry_argument(name, item)? {
            Some(geometry) => geometries.push(geometry),
            None => return Err(ArcadeError::new(format!("{name} got a null geometry"))),
        }
    }
    let Some(first) = geometries.first() else {
        return Ok(Step::Done(Value::Null));
    };
    if let Some(other) = geometries
        .iter()
        .find(|g| collection_extract_type(g) != collection_extract_type(first))
    {
        return Err(ArcadeError::new(format!(
            "{name} takes geometries of one type, not a {} and a {}",
            geometry_type_name(first),
            geometry_type_name(other)
        )));
    }
    let reference = common_reference(name, &geometries)?;
    let mut binds = Binds::default();
    let inputs: Vec<String> = geometries.iter().map(|g| binds.planar(g)).collect();
    let select = format!("ST_AsBinary(ST_Union(ARRAY[{}]))", inputs.join(", "));
    Ok(Step::Query(
        binds.query(select, Output::PlanarGeometry),
        Expected::Geometry(reference),
    ))
}

fn relation(name: &str, arguments: &[Value]) -> Result<Step, ArcadeError> {
    let [first, second] = arguments else {
        return Err(takes(name, "two geometries"));
    };
    let Some(pair) = two_geometries(name, first, second)? else {
        return Ok(Step::Done(Value::Boolean(false)));
    };
    let mut binds = Binds::default();
    let first = binds.planar(&pair.first);
    let second = binds.planar(&pair.second);
    let function = match name {
        "envelopeintersects" => {
            return Ok(Step::Query(
                binds.query(format!("{first} && {second}"), Output::Boolean),
                Expected::Boolean,
            ));
        }
        "contains" => "ST_Contains",
        "crosses" => "ST_Crosses",
        "disjoint" => "ST_Disjoint",
        "equals" => "ST_Equals",
        "intersects" => "ST_Intersects",
        "overlaps" => "ST_Overlaps",
        "touches" => "ST_Touches",
        _ => "ST_Within",
    };
    Ok(Step::Query(
        binds.query(format!("{function}({first}, {second})"), Output::Boolean),
        Expected::Boolean,
    ))
}

fn relate(arguments: &[Value]) -> Result<Step, ArcadeError> {
    let name = "Relate";
    let [first, second, Value::Text(relation)] = arguments else {
        return Err(takes(name, "two geometries and a DE-9IM text"));
    };
    let relation = relation.to_ascii_uppercase();
    if relation.len() != 9 || !relation.chars().all(|c| "TF*012".contains(c)) {
        return Err(ArcadeError::new(format!(
            "{name} takes nine of T, F, *, 0, 1 and 2 as its relation, not {relation}"
        )));
    }
    let Some(pair) = two_geometries(name, first, second)? else {
        return Ok(Step::Done(Value::Boolean(false)));
    };
    let mut binds = Binds::default();
    let first = binds.planar(&pair.first);
    let second = binds.planar(&pair.second);
    let relation = binds.push(Bind::Text(relation));
    Ok(Step::Query(
        binds.query(
            format!("ST_Relate({first}, {second}, {relation})"),
            Output::Boolean,
        ),
        Expected::Boolean,
    ))
}

fn simplicity(name: &str, arguments: &[Value]) -> Result<Step, ArcadeError> {
    let [argument] = arguments else {
        return Err(takes(name, "one geometry"));
    };
    let Some(geometry) = geometry_argument(name, argument)? else {
        return Ok(Step::Done(Value::Boolean(false)));
    };
    let mut binds = Binds::default();
    let input = binds.planar(&geometry);
    let select = match (name, is_areal(&geometry)) {
        ("issimple", true) => format!("ST_IsValid({input})"),
        ("issimple", false) => format!("ST_IsSimple({input})"),
        (_, true) => format!("NOT ST_IsSimple(ST_Boundary({input}))"),
        (_, false) => format!("NOT ST_IsSimple({input})"),
    };
    Ok(Step::Query(
        binds.query(select, Output::Boolean),
        Expected::Boolean,
    ))
}

fn direction(name: &str, arguments: &[Value]) -> Result<Step, ArcadeError> {
    if !(2..=3).contains(&arguments.len()) {
        return Err(takes(name, "two or three Points"));
    }
    let mut points = Vec::new();
    for argument in arguments {
        match typed_argument(name, argument, &["Point"])? {
            Some(point) => points.push(point),
            None => return Ok(Step::Done(Value::Null)),
        }
    }
    common_reference(name, &points)?;
    let mut binds = Binds::default();
    let inputs: Vec<String> = points.iter().map(|p| binds.planar(p)).collect();
    // ST_Azimuth is in radians clockwise from north, and null for two equal points
    let azimuth = |from: &str, to: &str| format!("degrees(ST_Azimuth({from}, {to}))");
    let degrees = match (name, inputs.as_slice()) {
        ("bearing", [a, b]) => azimuth(a, b),
        ("bearing", [a, b, c]) => format!("{} - {}", azimuth(b, c), azimuth(b, a)),
        ("angle", [a, b]) => format!("90 - {}", azimuth(a, b)),
        ("angle", [a, b, c]) => format!("{} - {}", azimuth(b, a), azimuth(b, c)),
        _ => return Err(takes(name, "two or three Points")),
    };
    let select = format!("COALESCE(({degrees}) - 360 * floor(({degrees}) / 360), 0)");
    Ok(Step::Query(
        binds.query(select, Output::Number),
        Expected::Number { unit_size: 1.0 },
    ))
}
