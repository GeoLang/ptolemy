// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use projicio_core::iso19111::Crs;
use projicio_core::iso19111::common::{UnitOfMeasure, UnitType};

use crate::ArcadeError;
use crate::value::{SpatialReference, Value, to_text};

struct Unit {
    name: &'static str,
    // esriSRUnitType, esriSRUnit2Type and ArcGIS Pro area unit codes
    code: u32,
    metres: f64,
}

const US_FOOT: f64 = 1200.0 / 3937.0;
const US_MILE: f64 = 5280.0 * US_FOOT;

const LINEAR_UNITS: &[Unit] = &[
    Unit {
        name: "centimeters",
        code: 1033,
        metres: 0.01,
    },
    Unit {
        name: "decimeters",
        code: 109_005,
        metres: 0.1,
    },
    Unit {
        name: "feet",
        code: 9002,
        metres: 0.3048,
    },
    Unit {
        name: "inches",
        code: 109_008,
        metres: 0.0254,
    },
    Unit {
        name: "kilometers",
        code: 9036,
        metres: 1000.0,
    },
    Unit {
        name: "meters",
        code: 9001,
        metres: 1.0,
    },
    Unit {
        name: "miles",
        code: 9093,
        metres: 1609.344,
    },
    Unit {
        name: "millimeters",
        code: 1025,
        metres: 0.001,
    },
    Unit {
        name: "nautical-miles",
        code: 9030,
        metres: 1852.0,
    },
    Unit {
        name: "us-feet",
        code: 9003,
        metres: US_FOOT,
    },
    Unit {
        name: "us-miles",
        code: 9035,
        metres: US_MILE,
    },
    Unit {
        name: "yards",
        code: 9096,
        metres: 0.9144,
    },
];

const AREA_UNITS: &[Unit] = &[
    Unit {
        name: "acres",
        code: 109_402,
        metres: 4_046.856_422_4,
    },
    Unit {
        name: "hectares",
        code: 109_401,
        metres: 10_000.0,
    },
    Unit {
        name: "square-centimeters",
        code: 109_451,
        metres: 1e-4,
    },
    Unit {
        name: "square-decimeters",
        code: 109_450,
        metres: 0.01,
    },
    Unit {
        name: "square-feet",
        code: 109_405,
        metres: 0.092_903_04,
    },
    Unit {
        name: "square-inches",
        code: 109_453,
        metres: 0.000_645_16,
    },
    Unit {
        name: "square-kilometers",
        code: 109_414,
        metres: 1e6,
    },
    Unit {
        name: "square-meters",
        code: 109_404,
        metres: 1.0,
    },
    Unit {
        name: "square-miles",
        code: 109_439,
        metres: 2_589_988.110_336,
    },
    Unit {
        name: "square-millimeters",
        code: 109_452,
        metres: 1e-6,
    },
    Unit {
        name: "square-us-feet",
        code: 109_406,
        metres: US_FOOT * US_FOOT,
    },
    Unit {
        name: "square-us-miles",
        code: 109_413,
        metres: US_MILE * US_MILE,
    },
    Unit {
        name: "square-yards",
        code: 109_442,
        metres: 0.836_127_36,
    },
];

fn unit_size(name: &str, unit: &Value, units: &[Unit]) -> Result<f64, ArcadeError> {
    let found = match unit {
        Value::Text(text) => units.iter().find(|u| u.name.eq_ignore_ascii_case(text)),
        Value::Number(code) => units.iter().find(|u| f64::from(u.code) == *code),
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

// the size of a unit in the units of the geometry's own coordinates, or their square for an area
pub fn planar_unit_size(
    name: &str,
    unit: Option<&Value>,
    measure: Measure,
    reference: Option<&SpatialReference>,
) -> Result<f64, ArcadeError> {
    let Some(unit) = unit else {
        return Ok(1.0);
    };
    let reference = reference.ok_or_else(|| {
        ArcadeError::new(format!(
            "{name} cannot convert a unit for a geometry with no spatial reference"
        ))
    })?;
    let metres = coordinate_unit_metres(name, reference)?;
    let unit_metres = unit_size(name, unit, measure.units())?;
    Ok(match measure {
        Measure::Length => unit_metres / metres,
        Measure::Area => unit_metres / (metres * metres),
    })
}

pub fn geodetic_unit_size(
    name: &str,
    unit: Option<&Value>,
    measure: Measure,
) -> Result<f64, ArcadeError> {
    unit.map_or(Ok(1.0), |unit| unit_size(name, unit, measure.units()))
}

#[derive(Clone, Copy, PartialEq)]
pub enum Measure {
    Length,
    Area,
}

impl Measure {
    fn units(self) -> &'static [Unit] {
        match self {
            Measure::Length => LINEAR_UNITS,
            Measure::Area => AREA_UNITS,
        }
    }
}

fn coordinate_unit_metres(name: &str, reference: &SpatialReference) -> Result<f64, ArcadeError> {
    let crs = match reference {
        // esri numbers its own CRSs from 37000, where EPSG has none
        SpatialReference::Wkid(wkid) => Crs::from_user_input(&format!("EPSG:{wkid}"))
            .or_else(|_| Crs::from_user_input(&format!("ESRI:{wkid}"))),
        SpatialReference::Wkt(wkt) => Crs::from_user_input(wkt),
    }
    .map_err(|e| {
        ArcadeError::new(format!(
            "{name} cannot read the spatial reference {reference:?}: {e}"
        ))
    })?;
    match horizontal_unit(&crs) {
        Some(unit) if unit.unit_type == UnitType::Linear => Ok(unit.conversion_to_si),
        Some(unit) if unit.unit_type == UnitType::Angular => Err(ArcadeError::new(format!(
            "{name} cannot give a unit for a geometry in the geographic spatial reference \
             {reference:?}, use the geodetic function"
        ))),
        _ => Err(ArcadeError::new(format!(
            "{name} finds no unit of length in the spatial reference {reference:?}"
        ))),
    }
}

fn horizontal_unit(crs: &Crs) -> Option<&UnitOfMeasure> {
    let axes = match crs {
        Crs::Projected(crs) => &crs.coordinate_system.axes,
        Crs::Geographic(crs) => &crs.coordinate_system.axes,
        Crs::DerivedGeographic(crs) => &crs.coordinate_system.axes,
        Crs::DerivedProjected(crs) => crs.coordinate_system.axes(),
        Crs::Engineering(crs) => crs.coordinate_system.axes(),
        Crs::DerivedEngineering(crs) => crs.coordinate_system.axes(),
        Crs::Geodetic(crs) => crs.coordinate_system.axes(),
        Crs::DerivedGeodetic(crs) => crs.coordinate_system.axes(),
        Crs::Bound(crs) => return horizontal_unit(&crs.source_crs),
        // a compound CRS lists its horizontal part first
        Crs::Compound(crs) => return crs.components.first().and_then(horizontal_unit),
        Crs::Vertical(_)
        | Crs::DerivedVertical(_)
        | Crs::Temporal(_)
        | Crs::DerivedTemporal(_)
        | Crs::Parametric(_)
        | Crs::DerivedParametric(_) => return None,
    };
    axes.first().map(|axis| &axis.unit)
}
