// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use serde_json::{Map, Value as Json, json};

use super::shape::{self, Parts, Path, Shape, Vertex};
use crate::ArcadeError;
use crate::value::{Geometry, SpatialReference};

type Object = Map<String, Json>;

fn field<'a>(object: &'a Object, name: &str) -> Option<&'a Json> {
    // arcade dictionary keys are not case sensitive, so {hasz: true} reads as hasZ
    object
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
        .filter(|value| !value.is_null())
}

fn number(object: &Object, name: &str) -> Result<Option<f64>, ArcadeError> {
    match field(object, name) {
        None => Ok(None),
        Some(value) => value
            .as_f64()
            .map(Some)
            .ok_or_else(|| ArcadeError::new(format!("{name} must be a number, not {value}"))),
    }
}

fn required_number(object: &Object, name: &str) -> Result<f64, ArcadeError> {
    number(object, name)?.ok_or_else(|| ArcadeError::new(format!("the geometry needs {name}")))
}

fn flag(object: &Object, name: &str) -> Result<bool, ArcadeError> {
    match field(object, name) {
        None => Ok(false),
        Some(Json::Bool(value)) => Ok(*value),
        Some(other) => Err(ArcadeError::new(format!(
            "{name} must be a Boolean, not {other}"
        ))),
    }
}

fn spatial_reference(object: &Object) -> Result<Option<SpatialReference>, ArcadeError> {
    let Some(reference) = field(object, "spatialReference") else {
        return Ok(None);
    };
    let reference = reference.as_object().ok_or_else(|| {
        ArcadeError::new(format!(
            "spatialReference must be a dictionary, not {reference}"
        ))
    })?;
    if let Some(wkid) = field(reference, "wkid") {
        // arcade numbers are f64, so a wkid from a dictionary arrives as 3857.0
        return wkid
            .as_f64()
            .filter(|wkid| wkid.fract() == 0.0 && *wkid >= 0.0 && *wkid <= f64::from(i32::MAX))
            .map(|wkid| Some(SpatialReference::Wkid(wkid as i32)))
            .ok_or_else(|| ArcadeError::new(format!("wkid must be a whole number, not {wkid}")));
    }
    match field(reference, "wkt") {
        Some(Json::String(wkt)) => Ok(Some(SpatialReference::Wkt(wkt.clone()))),
        _ => Err(ArcadeError::new("spatialReference needs a wkid or a wkt")),
    }
}

struct Dimensions {
    has_z: bool,
    has_m: bool,
}

fn vertex(value: &Json, dimensions: &Dimensions) -> Result<Vertex, ArcadeError> {
    if let Some(point) = value.as_object() {
        return point_vertex(point, dimensions);
    }
    let ordinates: Vec<f64> = value
        .as_array()
        .and_then(|items| items.iter().map(Json::as_f64).collect::<Option<_>>())
        .ok_or_else(|| ArcadeError::new(format!("a vertex is an array of numbers, not {value}")))?;
    let needed = 2 + usize::from(dimensions.has_z) + usize::from(dimensions.has_m);
    if ordinates.len() < needed {
        return Err(ArcadeError::new(format!(
            "the vertex {value} needs {needed} numbers"
        )));
    }
    let z = if dimensions.has_z { ordinates[2] } else { 0.0 };
    let m = match (dimensions.has_z, dimensions.has_m) {
        (true, true) => ordinates[3],
        (false, true) => ordinates[2],
        _ => 0.0,
    };
    Ok(Vertex {
        x: ordinates[0],
        y: ordinates[1],
        z,
        m,
    })
}

fn point_vertex(point: &Object, dimensions: &Dimensions) -> Result<Vertex, ArcadeError> {
    let ordinate = |name: &str, wanted: bool| -> Result<f64, ArcadeError> {
        if !wanted {
            return Ok(0.0);
        }
        number(point, name)?.ok_or_else(|| {
            ArcadeError::new(format!(
                "the geometry has {name}, so every vertex needs {name}"
            ))
        })
    };
    Ok(Vertex {
        x: required_number(point, "x")?,
        y: required_number(point, "y")?,
        z: ordinate("z", dimensions.has_z)?,
        m: ordinate("m", dimensions.has_m)?,
    })
}

fn list<'a>(value: &'a Json, what: &str) -> Result<&'a Vec<Json>, ArcadeError> {
    value
        .as_array()
        .ok_or_else(|| ArcadeError::new(format!("{what} must be an array, not {value}")))
}

fn path(value: &Json, dimensions: &Dimensions) -> Result<Path, ArcadeError> {
    list(value, "a path or ring")?
        .iter()
        .map(|item| vertex(item, dimensions))
        .collect()
}

fn paths(value: &Json, what: &str, dimensions: &Dimensions) -> Result<Vec<Path>, ArcadeError> {
    list(value, what)?
        .iter()
        .map(|item| path(item, dimensions))
        .collect()
}

pub fn read(json: &Json) -> Result<Geometry, ArcadeError> {
    let object = json.as_object().ok_or_else(|| {
        ArcadeError::new(format!("a geometry definition is a dictionary, not {json}"))
    })?;
    let spatial_reference = spatial_reference(object)?;
    if field(object, "xmin").is_some() {
        let bounds = ["xmin", "ymin", "xmax", "ymax"].map(|name| required_number(object, name));
        let [x0, y0, x1, y1] = bounds;
        return Ok(Geometry {
            wkb: shape::wkb(&shape::rectangle([x0?, y0?, x1?, y1?]))?,
            spatial_reference,
            is_extent: true,
        });
    }
    let shape = if field(object, "x").is_some() {
        let dimensions = Dimensions {
            has_z: flag(object, "hasZ")? || field(object, "z").is_some(),
            has_m: flag(object, "hasM")? || field(object, "m").is_some(),
        };
        Shape {
            parts: Parts::Point(point_vertex(object, &dimensions)?),
            has_z: dimensions.has_z,
            has_m: dimensions.has_m,
        }
    } else {
        let dimensions = Dimensions {
            has_z: flag(object, "hasZ")?,
            has_m: flag(object, "hasM")?,
        };
        let parts = if let Some(points) = field(object, "points") {
            let points = list(points, "points")?
                .iter()
                .map(|item| vertex(item, &dimensions))
                .collect::<Result<_, _>>()?;
            Parts::Multipoint(points)
        } else if let Some(value) = field(object, "paths") {
            let paths = paths(value, "paths", &dimensions)?;
            if paths.iter().any(|path| path.len() < 2) {
                return Err(ArcadeError::new("a path needs at least two vertices"));
            }
            Parts::Polyline(paths)
        } else if let Some(value) = field(object, "rings") {
            let rings = paths(value, "rings", &dimensions)?
                .into_iter()
                .map(shape::closed_ring)
                .collect::<Result<_, _>>()?;
            Parts::Polygon(shape::group_rings(rings))
        } else {
            return Err(ArcadeError::new(format!(
                "a geometry definition needs x and y, points, paths, rings or xmin, not {json}"
            )));
        };
        Shape {
            parts,
            has_z: dimensions.has_z,
            has_m: dimensions.has_m,
        }
    };
    Ok(Geometry {
        wkb: shape::wkb(&shape)?,
        spatial_reference,
        is_extent: false,
    })
}

fn number_json(value: f64) -> Json {
    // serde_json has no NaN, and esri json writes an empty point's x as null
    serde_json::Number::from_f64(value).map_or(Json::Null, Json::Number)
}

pub fn spatial_reference_json(reference: &SpatialReference) -> Json {
    match reference {
        SpatialReference::Wkid(wkid) => json!({ "wkid": wkid }),
        SpatialReference::Wkt(wkt) => json!({ "wkt": wkt }),
    }
}

fn vertex_json(vertex: &Vertex, shape: &Shape) -> Json {
    let mut ordinates = vec![number_json(vertex.x), number_json(vertex.y)];
    if shape.has_z {
        ordinates.push(number_json(vertex.z));
    }
    if shape.has_m {
        ordinates.push(number_json(vertex.m));
    }
    Json::Array(ordinates)
}

fn paths_json(paths: &[Path], shape: &Shape) -> Json {
    paths
        .iter()
        .map(|path| Json::Array(path.iter().map(|v| vertex_json(v, shape)).collect()))
        .collect()
}

pub fn write(geometry: &Geometry) -> Result<Json, ArcadeError> {
    let shape = shape::read_wkb(&geometry.wkb)?;
    let mut object = Object::new();
    if geometry.is_extent {
        let [x0, y0, x1, y1] = shape
            .bounds()
            .ok_or_else(|| ArcadeError::new("an Extent has no corners"))?;
        object.insert("xmin".into(), number_json(x0));
        object.insert("ymin".into(), number_json(y0));
        object.insert("xmax".into(), number_json(x1));
        object.insert("ymax".into(), number_json(y1));
    } else {
        match &shape.parts {
            Parts::Point(vertex) => {
                object.insert("x".into(), number_json(vertex.x));
                object.insert("y".into(), number_json(vertex.y));
                if shape.has_z {
                    object.insert("z".into(), number_json(vertex.z));
                }
                if shape.has_m {
                    object.insert("m".into(), number_json(vertex.m));
                }
            }
            Parts::Multipoint(points) => {
                let points = points.iter().map(|v| vertex_json(v, &shape)).collect();
                object.insert("points".into(), points);
            }
            Parts::Polyline(paths) => {
                object.insert("paths".into(), paths_json(paths, &shape));
            }
            Parts::Polygon(polygons) => {
                let rings = Shape::esri_rings(polygons);
                object.insert("rings".into(), paths_json(&rings, &shape));
            }
        }
        let is_point = matches!(shape.parts, Parts::Point(_));
        if shape.has_z && !is_point {
            object.insert("hasZ".into(), Json::Bool(true));
        }
        if shape.has_m && !is_point {
            object.insert("hasM".into(), Json::Bool(true));
        }
    }
    if let Some(reference) = &geometry.spatial_reference {
        object.insert("spatialReference".into(), spatial_reference_json(reference));
    }
    Ok(Json::Object(object))
}
