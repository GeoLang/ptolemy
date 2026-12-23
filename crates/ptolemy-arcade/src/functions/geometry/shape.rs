// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use crate::ArcadeError;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertex {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub m: f64,
}

pub type Path = Vec<Vertex>;

#[derive(Debug, Clone, PartialEq)]
pub enum Parts {
    Point(Vertex),
    Multipoint(Vec<Vertex>),
    Polyline(Vec<Path>),
    // each polygon's outer ring comes first, then its holes
    Polygon(Vec<Vec<Path>>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub parts: Parts,
    pub has_z: bool,
    pub has_m: bool,
}

impl Shape {
    pub fn vertices(&self) -> Vec<Vertex> {
        match &self.parts {
            Parts::Point(vertex) if vertex.x.is_nan() => Vec::new(),
            Parts::Point(vertex) => vec![*vertex],
            Parts::Multipoint(points) => points.clone(),
            Parts::Polyline(paths) => paths.concat(),
            Parts::Polygon(polygons) => polygons.concat().concat(),
        }
    }

    pub fn length(&self) -> f64 {
        let paths: Vec<&Path> = match &self.parts {
            Parts::Point(_) | Parts::Multipoint(_) => Vec::new(),
            Parts::Polyline(paths) => paths.iter().collect(),
            Parts::Polygon(polygons) => polygons.iter().flatten().collect(),
        };
        paths
            .iter()
            .flat_map(|path| path.windows(2))
            .map(|pair| (pair[1].x - pair[0].x).hypot(pair[1].y - pair[0].y))
            .sum()
    }

    pub fn bounds(&self) -> Option<[f64; 4]> {
        let vertices = self.vertices();
        let first = vertices.first()?;
        let start = [first.x, first.y, first.x, first.y];
        Some(vertices.iter().fold(start, |[x0, y0, x1, y1], v| {
            [x0.min(v.x), y0.min(v.y), x1.max(v.x), y1.max(v.y)]
        }))
    }

    pub fn esri_rings(polygons: &[Vec<Path>]) -> Vec<Path> {
        let mut rings = Vec::new();
        for polygon in polygons {
            for (index, ring) in polygon.iter().enumerate() {
                let mut ring = ring.clone();
                // esri winds outer rings clockwise and holes counter-clockwise
                if is_clockwise(&ring) != (index == 0) {
                    ring.reverse();
                }
                rings.push(ring);
            }
        }
        rings
    }
}

pub fn rectangle([x0, y0, x1, y1]: [f64; 4]) -> Shape {
    let corner = |x, y| Vertex {
        x,
        y,
        z: 0.0,
        m: 0.0,
    };
    let ring = vec![
        corner(x0, y0),
        corner(x0, y1),
        corner(x1, y1),
        corner(x1, y0),
        corner(x0, y0),
    ];
    Shape {
        parts: Parts::Polygon(vec![vec![ring]]),
        has_z: false,
        has_m: false,
    }
}

pub fn closed_ring(mut ring: Path) -> Result<Path, ArcadeError> {
    // wkb rings end on their first vertex, esri rings may leave it out
    if let (Some(first), Some(last)) = (ring.first().copied(), ring.last())
        && (first.x, first.y) != (last.x, last.y)
    {
        ring.push(first);
    }
    if ring.len() < 4 {
        return Err(ArcadeError::new("a ring needs at least three vertices"));
    }
    Ok(ring)
}

fn signed_area(ring: &[Vertex]) -> f64 {
    let mut sum = 0.0;
    for pair in ring.windows(2) {
        sum += pair[0].x * pair[1].y - pair[1].x * pair[0].y;
    }
    if let (Some(last), Some(first)) = (ring.last(), ring.first()) {
        sum += last.x * first.y - first.x * last.y;
    }
    sum / 2.0
}

fn is_clockwise(ring: &[Vertex]) -> bool {
    signed_area(ring) < 0.0
}

pub fn group_rings(rings: Vec<Path>) -> Vec<Vec<Path>> {
    // esri json lists the rings of every part in one array, clockwise ones are outer rings
    let (outer, holes): (Vec<Path>, Vec<Path>) =
        rings.into_iter().partition(|ring| signed_area(ring) <= 0.0);
    if outer.is_empty() {
        return holes.into_iter().map(|ring| vec![ring]).collect();
    }
    let mut polygons: Vec<Vec<Path>> = outer.into_iter().map(|ring| vec![ring]).collect();
    for hole in holes {
        // esri json puts a hole in the outer ring that contains it
        let container = hole.first().and_then(|first| {
            polygons
                .iter_mut()
                .find(|polygon| ring_contains(&polygon[0], first))
        });
        match container {
            Some(polygon) => polygon.push(hole),
            None => polygons.push(vec![hole]),
        }
    }
    polygons
}

fn ring_contains(ring: &[Vertex], point: &Vertex) -> bool {
    let Some(mut previous) = ring.last() else {
        return false;
    };
    let mut inside = false;
    for vertex in ring {
        if (vertex.y > point.y) != (previous.y > point.y) {
            let cross =
                (previous.x - vertex.x) * (point.y - vertex.y) / (previous.y - vertex.y) + vertex.x;
            if point.x < cross {
                inside = !inside;
            }
        }
        previous = vertex;
    }
    inside
}

const WKB_POINT: u32 = 1;
const WKB_LINE_STRING: u32 = 2;
const WKB_POLYGON: u32 = 3;
const WKB_MULTI_POINT: u32 = 4;
const WKB_MULTI_LINE_STRING: u32 = 5;
const WKB_MULTI_POLYGON: u32 = 6;
const WKB_GEOMETRY_COLLECTION: u32 = 7;

struct Writer<'a> {
    bytes: Vec<u8>,
    shape: &'a Shape,
}

impl Writer<'_> {
    fn header(&mut self, base: u32) {
        // iso wkb adds 1000 for z, 2000 for m and 3000 for both
        let dimensions = match (self.shape.has_z, self.shape.has_m) {
            (false, false) => 0,
            (true, false) => 1000,
            (false, true) => 2000,
            (true, true) => 3000,
        };
        self.bytes.push(1);
        self.count(base + dimensions);
    }

    fn count(&mut self, count: u32) {
        self.bytes.extend_from_slice(&count.to_le_bytes());
    }

    fn length(&mut self, items: usize) -> Result<(), ArcadeError> {
        let count = u32::try_from(items)
            .map_err(|_| ArcadeError::new(format!("a geometry with {items} parts is too large")))?;
        self.count(count);
        Ok(())
    }

    fn vertex(&mut self, vertex: &Vertex) {
        let mut ordinates = vec![vertex.x, vertex.y];
        if self.shape.has_z {
            ordinates.push(vertex.z);
        }
        if self.shape.has_m {
            ordinates.push(vertex.m);
        }
        for ordinate in ordinates {
            self.bytes.extend_from_slice(&ordinate.to_le_bytes());
        }
    }

    fn vertices(&mut self, vertices: &[Vertex]) -> Result<(), ArcadeError> {
        self.length(vertices.len())?;
        for vertex in vertices {
            self.vertex(vertex);
        }
        Ok(())
    }

    fn polygon(&mut self, rings: &[Path]) -> Result<(), ArcadeError> {
        self.length(rings.len())?;
        for ring in rings {
            self.vertices(ring)?;
        }
        Ok(())
    }
}

pub fn wkb(shape: &Shape) -> Result<Vec<u8>, ArcadeError> {
    let mut writer = Writer {
        bytes: Vec::new(),
        shape,
    };
    match &shape.parts {
        Parts::Point(vertex) => {
            writer.header(WKB_POINT);
            writer.vertex(vertex);
        }
        Parts::Multipoint(points) => {
            writer.header(WKB_MULTI_POINT);
            writer.length(points.len())?;
            for point in points {
                writer.header(WKB_POINT);
                writer.vertex(point);
            }
        }
        Parts::Polyline(paths) if paths.len() == 1 => {
            writer.header(WKB_LINE_STRING);
            writer.vertices(&paths[0])?;
        }
        Parts::Polyline(paths) => {
            writer.header(WKB_MULTI_LINE_STRING);
            writer.length(paths.len())?;
            for path in paths {
                writer.header(WKB_LINE_STRING);
                writer.vertices(path)?;
            }
        }
        Parts::Polygon(polygons) if polygons.len() == 1 => {
            writer.header(WKB_POLYGON);
            writer.polygon(&polygons[0])?;
        }
        Parts::Polygon(polygons) => {
            writer.header(WKB_MULTI_POLYGON);
            writer.length(polygons.len())?;
            for polygon in polygons {
                writer.header(WKB_POLYGON);
                writer.polygon(polygon)?;
            }
        }
    }
    Ok(writer.bytes)
}

struct Header {
    little_endian: bool,
    base: u32,
    has_z: bool,
    has_m: bool,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

fn short_wkb() -> ArcadeError {
    ArcadeError::new("the geometry's wkb ends early")
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], ArcadeError> {
        let end = self.at + N;
        let bytes = self.bytes.get(self.at..end).ok_or_else(short_wkb)?;
        self.at = end;
        bytes.try_into().map_err(|_| short_wkb())
    }

    fn count(&mut self, header: &Header) -> Result<u32, ArcadeError> {
        let bytes = self.take::<4>()?;
        Ok(if header.little_endian {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }

    fn ordinate(&mut self, header: &Header) -> Result<f64, ArcadeError> {
        let bytes = self.take::<8>()?;
        Ok(if header.little_endian {
            f64::from_le_bytes(bytes)
        } else {
            f64::from_be_bytes(bytes)
        })
    }

    fn header(&mut self) -> Result<Header, ArcadeError> {
        let little_endian = match self.take::<1>()? {
            [0] => false,
            [1] => true,
            [other] => return Err(ArcadeError::new(format!("wkb byte order {other}"))),
        };
        let mut header = Header {
            little_endian,
            base: 0,
            has_z: false,
            has_m: false,
        };
        let raw = self.count(&header)?;
        // ewkb marks z, m and an srid in the top three bits, iso wkb adds 1000 for z and 2000 for m
        let code = raw & 0x0fff_ffff;
        header.base = code % 1000;
        header.has_z = raw & 0x8000_0000 != 0 || matches!(code / 1000, 1 | 3);
        header.has_m = raw & 0x4000_0000 != 0 || matches!(code / 1000, 2 | 3);
        if raw & 0x2000_0000 != 0 {
            self.take::<4>()?;
        }
        Ok(header)
    }

    fn member(&mut self, base: u32) -> Result<Header, ArcadeError> {
        let header = self.header()?;
        if header.base != base {
            return Err(ArcadeError::new(format!(
                "a wkb collection of type {base} holds a part of type {}",
                header.base
            )));
        }
        Ok(header)
    }

    fn vertex(&mut self, header: &Header) -> Result<Vertex, ArcadeError> {
        let x = self.ordinate(header)?;
        let y = self.ordinate(header)?;
        let z = if header.has_z {
            self.ordinate(header)?
        } else {
            0.0
        };
        let m = if header.has_m {
            self.ordinate(header)?
        } else {
            0.0
        };
        Ok(Vertex { x, y, z, m })
    }

    fn path(&mut self, header: &Header) -> Result<Path, ArcadeError> {
        let count = self.count(header)?;
        (0..count).map(|_| self.vertex(header)).collect()
    }

    fn polygon(&mut self, header: &Header) -> Result<Vec<Path>, ArcadeError> {
        let count = self.count(header)?;
        (0..count).map(|_| self.path(header)).collect()
    }

    fn members<T>(
        &mut self,
        header: &Header,
        base: u32,
        mut read: impl FnMut(&mut Self, &Header) -> Result<T, ArcadeError>,
    ) -> Result<Vec<T>, ArcadeError> {
        let count = self.count(header)?;
        (0..count)
            .map(|_| {
                let member = self.member(base)?;
                read(self, &member)
            })
            .collect()
    }

    fn shape(&mut self) -> Result<Shape, ArcadeError> {
        let header = self.header()?;
        let parts = match header.base {
            WKB_POINT => Parts::Point(self.vertex(&header)?),
            WKB_LINE_STRING => Parts::Polyline(vec![self.path(&header)?]),
            WKB_POLYGON => Parts::Polygon(vec![self.polygon(&header)?]),
            WKB_MULTI_POINT => Parts::Multipoint(self.members(&header, WKB_POINT, Self::vertex)?),
            WKB_MULTI_LINE_STRING => {
                Parts::Polyline(self.members(&header, WKB_LINE_STRING, Self::path)?)
            }
            WKB_MULTI_POLYGON => {
                Parts::Polygon(self.members(&header, WKB_POLYGON, Self::polygon)?)
            }
            other => {
                return Err(ArcadeError::new(format!(
                    "wkb geometry type {other} has no Arcade geometry"
                )));
            }
        };
        Ok(Shape {
            parts,
            has_z: header.has_z,
            has_m: header.has_m,
        })
    }
}

pub fn read_wkb(wkb: &[u8]) -> Result<Shape, ArcadeError> {
    let mut reader = Reader { bytes: wkb, at: 0 };
    let shape = reader.shape()?;
    if reader.at != wkb.len() {
        return Err(ArcadeError::new(format!(
            "the geometry's wkb has {} bytes after its end",
            wkb.len() - reader.at
        )));
    }
    Ok(shape)
}

pub fn split_wkb(wkb: &[u8]) -> Result<Vec<Vec<u8>>, ArcadeError> {
    let mut reader = Reader { bytes: wkb, at: 0 };
    let header = reader.header()?;
    if !(WKB_MULTI_POINT..=WKB_GEOMETRY_COLLECTION).contains(&header.base) {
        return Ok(vec![wkb.to_vec()]);
    }
    let count = reader.count(&header)?;
    let mut parts = Vec::new();
    for _ in 0..count {
        let start = reader.at;
        reader.shape()?;
        parts.push(wkb[start..reader.at].to_vec());
    }
    Ok(parts)
}
