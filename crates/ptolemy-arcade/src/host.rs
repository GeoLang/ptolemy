// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::future::Future;

#[derive(Debug, Clone, PartialEq)]
pub enum Bind {
    // wkb in the rule dataset's CRS, read in SQL as ST_GeomFromWKB($n, 0)
    PlanarGeometry(Vec<u8>),
    // wkb in the rule dataset's CRS, which the host puts in EPSG:4326
    GeodeticGeometry(Vec<u8>),
    Number(f64),
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Boolean,
    Number,
    Text,
    // wkb from ST_AsBinary, in the rule dataset's CRS
    PlanarGeometry,
    // wkb from ST_AsBinary, in EPSG:4326, put back in the rule dataset's CRS by the host
    GeodeticGeometry,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeometryQuery {
    pub select: String,
    pub binds: Vec<Bind>,
    pub output: Output,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Null,
    Boolean(bool),
    Number(f64),
    Text(String),
    Geometry(Vec<u8>),
}

pub trait Host: Send {
    fn run_geometry_query(
        &mut self,
        query: GeometryQuery,
    ) -> impl Future<Output = Result<Answer, String>> + Send;
}
