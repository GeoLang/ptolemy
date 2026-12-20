// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::GeometryType;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopologyRuleKind {
    PolygonsMustNotOverlap,
    PolygonsMustNotHaveGaps,
    MustBeCoveredByFeature,
    MustBeCoveredByDataset,
    LinesMustNotSelfIntersect,
    LinesMustNotHaveDangles,
    LineEndpointsMustBeCoveredBy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeometryFamily {
    Point,
    Line,
    Polygon,
}

impl GeometryFamily {
    pub fn of(geometry_type: GeometryType) -> Option<GeometryFamily> {
        match geometry_type {
            GeometryType::Point | GeometryType::MultiPoint => Some(GeometryFamily::Point),
            GeometryType::LineString | GeometryType::MultiLineString => Some(GeometryFamily::Line),
            GeometryType::Polygon | GeometryType::MultiPolygon => Some(GeometryFamily::Polygon),
            GeometryType::GeometryCollection | GeometryType::Geometry => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            GeometryFamily::Point => "point",
            GeometryFamily::Line => "line",
            GeometryFamily::Polygon => "polygon",
        }
    }
}

impl TopologyRuleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TopologyRuleKind::PolygonsMustNotOverlap => "polygons_must_not_overlap",
            TopologyRuleKind::PolygonsMustNotHaveGaps => "polygons_must_not_have_gaps",
            TopologyRuleKind::MustBeCoveredByFeature => "must_be_covered_by_feature",
            TopologyRuleKind::MustBeCoveredByDataset => "must_be_covered_by_dataset",
            TopologyRuleKind::LinesMustNotSelfIntersect => "lines_must_not_self_intersect",
            TopologyRuleKind::LinesMustNotHaveDangles => "lines_must_not_have_dangles",
            TopologyRuleKind::LineEndpointsMustBeCoveredBy => "line_endpoints_must_be_covered_by",
        }
    }

    pub fn checked_family(self) -> GeometryFamily {
        match self {
            TopologyRuleKind::PolygonsMustNotOverlap
            | TopologyRuleKind::PolygonsMustNotHaveGaps
            | TopologyRuleKind::MustBeCoveredByFeature
            | TopologyRuleKind::MustBeCoveredByDataset => GeometryFamily::Polygon,
            TopologyRuleKind::LinesMustNotSelfIntersect
            | TopologyRuleKind::LinesMustNotHaveDangles
            | TopologyRuleKind::LineEndpointsMustBeCoveredBy => GeometryFamily::Line,
        }
    }

    pub fn covering_family(self) -> Option<GeometryFamily> {
        match self {
            TopologyRuleKind::MustBeCoveredByFeature | TopologyRuleKind::MustBeCoveredByDataset => {
                Some(GeometryFamily::Polygon)
            }
            TopologyRuleKind::LineEndpointsMustBeCoveredBy => Some(GeometryFamily::Point),
            TopologyRuleKind::PolygonsMustNotOverlap
            | TopologyRuleKind::PolygonsMustNotHaveGaps
            | TopologyRuleKind::LinesMustNotSelfIntersect
            | TopologyRuleKind::LinesMustNotHaveDangles => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RuleCrs {
    Epsg(i32),
    Wkt(String),
}

impl RuleCrs {
    pub fn user_input(&self) -> String {
        match self {
            RuleCrs::Epsg(srid) => format!("EPSG:{srid}"),
            RuleCrs::Wkt(wkt) => wkt.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Covering {
    pub dataset_id: Uuid,
    pub subtype_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TopologyRule {
    pub dataset_id: Uuid,
    pub kind: TopologyRuleKind,
    pub subtype_code: Option<i32>,
    pub covering: Option<Covering>,
    pub tolerance: f64,
    pub crs: RuleCrs,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopologyRuleBody {
    pub rule: TopologyRuleKind,
    #[serde(default)]
    pub subtype_code: Option<i32>,
    #[serde(default)]
    pub covering_dataset_id: Option<Uuid>,
    #[serde(default)]
    pub covering_subtype_code: Option<i32>,
    pub tolerance: f64,
    #[serde(default)]
    pub tolerance_srid: Option<i32>,
    #[serde(default)]
    pub tolerance_crs_wkt: Option<String>,
}

impl TopologyRuleBody {
    pub fn into_rule(self, dataset_id: Uuid) -> Result<TopologyRule, String> {
        if !(self.tolerance.is_finite() && self.tolerance >= 0.0) {
            return Err(format!(
                "tolerance {} is not a number of zero or more",
                self.tolerance
            ));
        }
        let crs = match (self.tolerance_srid, self.tolerance_crs_wkt) {
            (Some(srid), None) => RuleCrs::Epsg(srid),
            (None, Some(wkt)) => RuleCrs::Wkt(wkt),
            _ => {
                return Err(
                    "a topology rule needs exactly one of tolerance_srid or tolerance_crs_wkt"
                        .into(),
                );
            }
        };
        let covering = match (self.covering_dataset_id, self.covering_subtype_code) {
            (Some(dataset_id), subtype_code) => Some(Covering {
                dataset_id,
                subtype_code,
            }),
            (None, None) => None,
            (None, Some(_)) => {
                return Err("covering_subtype_code needs covering_dataset_id".into());
            }
        };
        if covering.is_some() != self.rule.covering_family().is_some() {
            return Err(match covering {
                Some(_) => format!("{} takes no covering_dataset_id", self.rule.as_str()),
                None => format!("{} needs covering_dataset_id", self.rule.as_str()),
            });
        }
        Ok(TopologyRule {
            dataset_id,
            kind: self.rule,
            subtype_code: self.subtype_code,
            covering,
            tolerance: self.tolerance,
            crs,
        })
    }
}

impl From<&TopologyRule> for TopologyRuleBody {
    fn from(rule: &TopologyRule) -> TopologyRuleBody {
        let (tolerance_srid, tolerance_crs_wkt) = match &rule.crs {
            RuleCrs::Epsg(srid) => (Some(*srid), None),
            RuleCrs::Wkt(wkt) => (None, Some(wkt.clone())),
        };
        TopologyRuleBody {
            rule: rule.kind,
            subtype_code: rule.subtype_code,
            covering_dataset_id: rule.covering.map(|covering| covering.dataset_id),
            covering_subtype_code: rule.covering.and_then(|covering| covering.subtype_code),
            tolerance: rule.tolerance,
            tolerance_srid,
            tolerance_crs_wkt,
        }
    }
}
