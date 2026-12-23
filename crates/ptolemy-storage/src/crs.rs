// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use projicio_core::{Coord3d, Transform};
use ptolemy_core::Crs;
use ptolemy_core::geoconvert::map_wkb_coordinates;

use crate::postgres::StoreError;

pub(crate) struct Projection {
    into_crs: Transform,
    into_storage: Transform,
}

fn convert(transform: &Transform, wkb: &[u8]) -> Result<Vec<u8>, String> {
    map_wkb_coordinates(wkb, &mut |x, y| {
        transform
            .convert(Coord3d { x, y, z: 0.0 })
            .map(|point| (point.x, point.y))
            .map_err(|e| e.to_string())
    })
    .map_err(|e| e.to_string())
}

impl Projection {
    pub fn of(crs: &Crs) -> Result<Projection, StoreError> {
        let crs = crs.user_input();
        let unreadable = |e: projicio_core::Error| StoreError::Conflict(format!("the CRS: {e}"));
        Ok(Projection {
            into_crs: Transform::new("EPSG:4326", &crs).map_err(unreadable)?,
            into_storage: Transform::new(&crs, "EPSG:4326").map_err(unreadable)?,
        })
    }

    pub fn wkb_in_crs(&self, wkb: &[u8]) -> Result<Vec<u8>, String> {
        convert(&self.into_crs, wkb)
    }

    pub fn wkb_in_storage(&self, wkb: &[u8]) -> Result<Vec<u8>, String> {
        convert(&self.into_storage, wkb)
    }

    pub fn crs_coordinate(
        &self,
        longitude: f64,
        latitude: f64,
    ) -> Result<(f64, f64), projicio_core::Error> {
        self.into_crs
            .convert(Coord3d {
                x: longitude,
                y: latitude,
                z: 0.0,
            })
            .map(|point| (point.x, point.y))
    }

    pub fn storage_coordinate(&self, x: f64, y: f64) -> Result<(f64, f64), projicio_core::Error> {
        self.into_storage
            .convert(Coord3d { x, y, z: 0.0 })
            .map(|point| (point.x, point.y))
    }

    pub fn storage_point(&self, x: f64, y: f64) -> String {
        match self.storage_coordinate(x, y) {
            Ok((x, y)) => format!("POINT({x} {y})"),
            Err(_) => format!("POINT({x} {y}) in the rule's CRS"),
        }
    }
}
