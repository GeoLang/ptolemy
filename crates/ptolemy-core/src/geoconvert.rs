// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

//! Geometry conversions shared by data store plugins: standard WKB (as stored
//! in `Feature::geometry_wkb`, srid 4326) to and from GeoJSON, plus a bbox
//! extractor. Backends that speak GeoJSON (mongodb, elasticsearch) reuse these
//! so the encoding stays identical across stores.

use crate::DataStoreError;
use geozero::{CoordDimensions, GeomProcessor, ToJson, ToWkb};
use serde_json::Value;

/// Convert standard WKB to a GeoJSON geometry value.
pub fn wkb_to_geojson(wkb: &[u8]) -> Result<Value, DataStoreError> {
    let json = geozero::wkb::Wkb(wkb)
        .to_json()
        .map_err(|e| DataStoreError::Internal(format!("wkb to geojson: {e}")))?;
    serde_json::from_str(&json).map_err(|e| DataStoreError::Internal(format!("parse geojson: {e}")))
}

/// Convert a GeoJSON geometry value to standard WKB (2d).
pub fn geojson_to_wkb(geom: &Value) -> Result<Vec<u8>, DataStoreError> {
    let s = geom.to_string();
    geozero::geojson::GeoJson(&s)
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

pub fn wkb_shape(wkb: &[u8]) -> Result<WkbShape, DataStoreError> {
    use geozero::GeozeroGeometry;
    let mut processor = ShapeProcessor::default();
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
    let read = if ewkb {
        geozero::wkb::Ewkb(wkb).process_geom(&mut processor)
    } else {
        geozero::wkb::Wkb(wkb).process_geom(&mut processor)
    };
    read.map_err(|e| DataStoreError::Internal(format!("read wkb: {e}")))?;
    Ok(WkbShape {
        kind: processor.kind,
        vertex_count: processor.vertex_count,
        bbox: processor
            .min_x
            .map(|min_x| [min_x, processor.min_y, processor.max_x, processor.max_y]),
    })
}

#[derive(Default)]
struct ShapeProcessor {
    kind: Option<WkbKind>,
    kind_seen: bool,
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
