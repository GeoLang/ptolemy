// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

//! Geometry conversions shared by data store plugins: standard WKB (as stored
//! in `Feature::geometry_wkb`, srid 4326) to and from GeoJSON, plus a bbox
//! extractor. Backends that speak GeoJSON (mongodb, elasticsearch) reuse these
//! so the encoding stays identical across stores.

use crate::DataStoreError;
use geozero::error::GeozeroError;
use geozero::{CoordDimensions, GeomProcessor, GeozeroGeometry, ToJson, ToWkb};
use serde_json::Value;

/// Convert standard WKB to a GeoJSON geometry value.
pub fn wkb_to_geojson(wkb: &[u8]) -> Result<Value, DataStoreError> {
    let wkb = geozero::wkb::Wkb(wkb);
    geometry_shape(&wkb)?;
    let json = wkb
        .to_json()
        .map_err(|e| DataStoreError::Internal(format!("wkb to geojson: {e}")))?;
    serde_json::from_str(&json).map_err(|e| DataStoreError::Internal(format!("parse geojson: {e}")))
}

/// Convert a GeoJSON geometry value to standard WKB (2d).
pub fn geojson_to_wkb(geom: &Value) -> Result<Vec<u8>, DataStoreError> {
    let s = geom.to_string();
    let geojson = geozero::geojson::GeoJson(&s);
    geometry_shape(&geojson)?;
    geojson
        .to_wkb(CoordDimensions::xy())
        .map_err(|e| DataStoreError::Internal(format!("geojson to wkb: {e}")))
}

pub fn ensure_geojson_is_wgs84(collection: &Value) -> Result<(), DataStoreError> {
    let crs = match collection.get("crs") {
        None | Some(Value::Null) => return Ok(()),
        Some(crs) => crs,
    };
    let code = crs["properties"]["name"]
        .as_str()
        .and_then(|name| name.rsplit([':', '/', '#']).next());
    match code {
        Some("4326" | "CRS84") => Ok(()),
        _ => Err(DataStoreError::Unsupported(format!(
            "GeoJSON crs {crs}, coordinates must be in EPSG:4326 or CRS84"
        ))),
    }
}

/// Compute the [minx, miny, maxx, maxy] envelope of a WKB geometry.
pub fn wkb_bbox(wkb: &[u8]) -> Result<[f64; 4], DataStoreError> {
    wkb_shape(wkb)?
        .bbox
        .ok_or_else(|| DataStoreError::Internal("empty geometry has no bbox".into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WkbKind {
    Point,
    LineString,
    Polygon,
    MultiPoint,
    MultiLineString,
    MultiPolygon,
    GeometryCollection,
}

impl WkbKind {
    pub fn name(self) -> &'static str {
        match self {
            WkbKind::Point => "Point",
            WkbKind::LineString => "LineString",
            WkbKind::Polygon => "Polygon",
            WkbKind::MultiPoint => "MultiPoint",
            WkbKind::MultiLineString => "MultiLineString",
            WkbKind::MultiPolygon => "MultiPolygon",
            WkbKind::GeometryCollection => "GeometryCollection",
        }
    }
}

pub struct WkbShape {
    pub kind: Option<WkbKind>,
    pub vertex_count: usize,
    pub bbox: Option<[f64; 4]>,
}

// geozero and copy_geometry call themselves once per nested collection, and serde_json reads 128 levels, two per collection
const MAX_NESTED_COLLECTIONS: usize = 32;

fn nested_too_deep() -> String {
    format!("geometry collections are nested more than {MAX_NESTED_COLLECTIONS} deep")
}

pub fn geometry_shape(geometry: &impl GeozeroGeometry) -> Result<WkbShape, DataStoreError> {
    let mut processor = ShapeProcessor::default();
    geometry
        .process_geom(&mut processor)
        .map_err(|e| DataStoreError::Internal(format!("read geometry: {e}")))?;
    Ok(WkbShape {
        kind: processor.kind,
        vertex_count: processor.vertex_count,
        bbox: processor
            .min_x
            .map(|min_x| [min_x, processor.min_y, processor.max_x, processor.max_y]),
    })
}

pub fn wkb_shape(wkb: &[u8]) -> Result<WkbShape, DataStoreError> {
    let type_id = wkb
        .get(1..5)
        .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
        .map(|bytes| {
            if wkb[0] == 0 {
                u32::from_be_bytes(bytes)
            } else {
                u32::from_le_bytes(bytes)
            }
        });
    // postgis reads EWKB wherever it reads WKB, and EWKB marks Z, M and SRID in the top three bits
    let ewkb = type_id.is_some_and(|type_id| type_id & 0xE000_0000 != 0);
    if ewkb {
        geometry_shape(&geozero::wkb::Ewkb(wkb))
    } else {
        geometry_shape(&geozero::wkb::Wkb(wkb))
    }
}

#[derive(Default)]
struct ShapeProcessor {
    kind: Option<WkbKind>,
    kind_seen: bool,
    open_collections: usize,
    vertex_count: usize,
    min_x: Option<f64>,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

impl ShapeProcessor {
    fn begin(&mut self, kind: Option<WkbKind>) {
        // geozero calls the outermost geometry's begin first
        if !self.kind_seen {
            self.kind = kind;
            self.kind_seen = true;
        }
    }
}

impl GeomProcessor for ShapeProcessor {
    fn xy(&mut self, x: f64, y: f64, _idx: usize) -> geozero::error::Result<()> {
        self.vertex_count += 1;
        match self.min_x {
            None => {
                self.min_x = Some(x);
                self.min_y = y;
                self.max_x = x;
                self.max_y = y;
            }
            Some(min_x) => {
                self.min_x = Some(min_x.min(x));
                self.min_y = self.min_y.min(y);
                self.max_x = self.max_x.max(x);
                self.max_y = self.max_y.max(y);
            }
        }
        Ok(())
    }
    fn empty_point(&mut self, _idx: usize) -> geozero::error::Result<()> {
        self.begin(Some(WkbKind::Point));
        Ok(())
    }
    fn point_begin(&mut self, _idx: usize) -> geozero::error::Result<()> {
        self.begin(Some(WkbKind::Point));
        Ok(())
    }
    fn multipoint_begin(&mut self, _size: usize, _idx: usize) -> geozero::error::Result<()> {
        self.begin(Some(WkbKind::MultiPoint));
        Ok(())
    }
    fn linestring_begin(
        &mut self,
        _tagged: bool,
        _size: usize,
        _idx: usize,
    ) -> geozero::error::Result<()> {
        self.begin(Some(WkbKind::LineString));
        Ok(())
    }
    fn multilinestring_begin(&mut self, _size: usize, _idx: usize) -> geozero::error::Result<()> {
        self.begin(Some(WkbKind::MultiLineString));
        Ok(())
    }
    fn polygon_begin(
        &mut self,
        _tagged: bool,
        _size: usize,
        _idx: usize,
    ) -> geozero::error::Result<()> {
        self.begin(Some(WkbKind::Polygon));
        Ok(())
    }
    fn multipolygon_begin(&mut self, _size: usize, _idx: usize) -> geozero::error::Result<()> {
        self.begin(Some(WkbKind::MultiPolygon));
        Ok(())
    }
    fn geometrycollection_begin(
        &mut self,
        _size: usize,
        _idx: usize,
    ) -> geozero::error::Result<()> {
        self.begin(Some(WkbKind::GeometryCollection));
        self.open_collections += 1;
        if self.open_collections > MAX_NESTED_COLLECTIONS {
            return Err(GeozeroError::Geometry(nested_too_deep()));
        }
        Ok(())
    }
    fn geometrycollection_end(&mut self, _idx: usize) -> geozero::error::Result<()> {
        self.open_collections -= 1;
        Ok(())
    }
    fn circularstring_begin(&mut self, _size: usize, _idx: usize) -> geozero::error::Result<()> {
        self.begin(None);
        Ok(())
    }
    fn compoundcurve_begin(&mut self, _size: usize, _idx: usize) -> geozero::error::Result<()> {
        self.begin(None);
        Ok(())
    }
    fn curvepolygon_begin(&mut self, _size: usize, _idx: usize) -> geozero::error::Result<()> {
        self.begin(None);
        Ok(())
    }
    fn multicurve_begin(&mut self, _size: usize, _idx: usize) -> geozero::error::Result<()> {
        self.begin(None);
        Ok(())
    }
    fn multisurface_begin(&mut self, _size: usize, _idx: usize) -> geozero::error::Result<()> {
        self.begin(None);
        Ok(())
    }
    fn triangle_begin(
        &mut self,
        _tagged: bool,
        _size: usize,
        _idx: usize,
    ) -> geozero::error::Result<()> {
        self.begin(None);
        Ok(())
    }
    fn polyhedralsurface_begin(&mut self, _size: usize, _idx: usize) -> geozero::error::Result<()> {
        self.begin(None);
        Ok(())
    }
    fn tin_begin(&mut self, _size: usize, _idx: usize) -> geozero::error::Result<()> {
        self.begin(None);
        Ok(())
    }
}

pub fn map_wkb_coordinates(
    wkb: &[u8],
    map: &mut impl FnMut(f64, f64) -> Result<(f64, f64), String>,
) -> Result<Vec<u8>, DataStoreError> {
    let mut out = Vec::with_capacity(wkb.len());
    let rest = copy_geometry(wkb, 0, &mut out, map)?;
    if !rest.is_empty() {
        return Err(DataStoreError::Internal(format!(
            "wkb has {} bytes after its geometry",
            rest.len()
        )));
    }
    Ok(out)
}

fn copy_geometry<'a>(
    wkb: &'a [u8],
    depth: usize,
    out: &mut Vec<u8>,
    map: &mut impl FnMut(f64, f64) -> Result<(f64, f64), String>,
) -> Result<&'a [u8], DataStoreError> {
    // parts of a multi geometry in the innermost collection are one level deeper than its members
    if depth > MAX_NESTED_COLLECTIONS + 1 {
        return Err(DataStoreError::Internal(nested_too_deep()));
    }
    let (&byte_order, rest) = wkb.split_first().ok_or_else(short_wkb)?;
    let little_endian = match byte_order {
        0 => false,
        1 => true,
        other => {
            return Err(DataStoreError::Internal(format!("wkb byte order {other}")));
        }
    };
    out.push(byte_order);
    let (type_id, rest) = read_u32(rest, little_endian)?;
    write_u32(out, type_id, little_endian);
    // ISO wkb adds 1000 for Z, 2000 for M and 3000 for both
    let dimensions = match type_id / 1000 {
        0 => 2,
        1 | 2 => 3,
        3 => 4,
        _ => return Err(unsupported_wkb(type_id)),
    };
    match type_id % 1000 {
        1 => copy_points(rest, 1, dimensions, little_endian, out, map),
        2 => {
            let (count, rest) = read_u32(rest, little_endian)?;
            write_u32(out, count, little_endian);
            copy_points(rest, count, dimensions, little_endian, out, map)
        }
        3 => {
            let (rings, mut rest) = read_u32(rest, little_endian)?;
            write_u32(out, rings, little_endian);
            for _ in 0..rings {
                let (count, after_count) = read_u32(rest, little_endian)?;
                write_u32(out, count, little_endian);
                rest = copy_points(after_count, count, dimensions, little_endian, out, map)?;
            }
            Ok(rest)
        }
        4..=7 => {
            let (parts, mut rest) = read_u32(rest, little_endian)?;
            write_u32(out, parts, little_endian);
            for _ in 0..parts {
                rest = copy_geometry(rest, depth + 1, out, map)?;
            }
            Ok(rest)
        }
        _ => Err(unsupported_wkb(type_id)),
    }
}

fn copy_points<'a>(
    mut wkb: &'a [u8],
    count: u32,
    dimensions: usize,
    little_endian: bool,
    out: &mut Vec<u8>,
    map: &mut impl FnMut(f64, f64) -> Result<(f64, f64), String>,
) -> Result<&'a [u8], DataStoreError> {
    for _ in 0..count {
        let (x, rest) = read_f64(wkb, little_endian)?;
        let (y, rest) = read_f64(rest, little_endian)?;
        // wkb writes an empty point as NaN coordinates
        let (x, y) = if x.is_nan() || y.is_nan() {
            (x, y)
        } else {
            map(x, y).map_err(DataStoreError::Internal)?
        };
        write_f64(out, x, little_endian);
        write_f64(out, y, little_endian);
        let extra = (dimensions - 2) * 8;
        let (kept, rest) = rest.split_at_checked(extra).ok_or_else(short_wkb)?;
        out.extend_from_slice(kept);
        wkb = rest;
    }
    Ok(wkb)
}

fn read_u32(wkb: &[u8], little_endian: bool) -> Result<(u32, &[u8]), DataStoreError> {
    let (bytes, rest) = wkb.split_first_chunk::<4>().ok_or_else(short_wkb)?;
    let value = if little_endian {
        u32::from_le_bytes(*bytes)
    } else {
        u32::from_be_bytes(*bytes)
    };
    Ok((value, rest))
}

fn read_f64(wkb: &[u8], little_endian: bool) -> Result<(f64, &[u8]), DataStoreError> {
    let (bytes, rest) = wkb.split_first_chunk::<8>().ok_or_else(short_wkb)?;
    let value = if little_endian {
        f64::from_le_bytes(*bytes)
    } else {
        f64::from_be_bytes(*bytes)
    };
    Ok((value, rest))
}

fn write_u32(out: &mut Vec<u8>, value: u32, little_endian: bool) {
    out.extend_from_slice(&if little_endian {
        value.to_le_bytes()
    } else {
        value.to_be_bytes()
    });
}

fn write_f64(out: &mut Vec<u8>, value: f64, little_endian: bool) {
    out.extend_from_slice(&if little_endian {
        value.to_le_bytes()
    } else {
        value.to_be_bytes()
    });
}

fn short_wkb() -> DataStoreError {
    DataStoreError::Internal("wkb ends inside a geometry".into())
}

fn unsupported_wkb(type_id: u32) -> DataStoreError {
    DataStoreError::Unsupported(format!("wkb geometry type {type_id}"))
}
