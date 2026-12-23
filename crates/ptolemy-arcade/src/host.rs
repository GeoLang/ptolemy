// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::future::Future;
use std::sync::Arc;

use crate::value::{Feature, FeatureSetQuery, FeatureSetSource, SpatialReference};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Statistic {
    Sum,
    Min,
    Max,
    Average,
    Stdev,
    Variance,
}

const NO_FEATURE_SETS: &str = "FeatureSets cannot be read here";

pub trait Host: Send {
    // the CRS of planar binds
    fn spatial_reference(&self) -> Option<SpatialReference> {
        None
    }

    fn run_geometry_query(
        &mut self,
        query: GeometryQuery,
    ) -> impl Future<Output = Result<Answer, String>> + Send;

    fn feature_set_by_name(
        &mut self,
        title: &str,
    ) -> impl Future<Output = Result<Arc<FeatureSetSource>, String>> + Send {
        let _ = title;
        async { Err(NO_FEATURE_SETS.to_string()) }
    }

    fn related_rows(
        &mut self,
        feature: &Feature,
        relationship: &str,
    ) -> impl Future<Output = Result<Arc<FeatureSetSource>, String>> + Send {
        let _ = (feature, relationship);
        async { Err(NO_FEATURE_SETS.to_string()) }
    }

    fn features(
        &mut self,
        query: &FeatureSetQuery,
    ) -> impl Future<Output = Result<Vec<Feature>, String>> + Send {
        let _ = query;
        async { Err(NO_FEATURE_SETS.to_string()) }
    }

    fn count(
        &mut self,
        query: &FeatureSetQuery,
    ) -> impl Future<Output = Result<f64, String>> + Send {
        let _ = query;
        async { Err(NO_FEATURE_SETS.to_string()) }
    }

    fn statistic(
        &mut self,
        query: &FeatureSetQuery,
        statistic: Statistic,
        field: &str,
    ) -> impl Future<Output = Result<Option<f64>, String>> + Send {
        let _ = (query, statistic, field);
        async { Err(NO_FEATURE_SETS.to_string()) }
    }

    fn distinct(
        &mut self,
        query: &FeatureSetQuery,
        fields: &[String],
    ) -> impl Future<Output = Result<Vec<Feature>, String>> + Send {
        let _ = (query, fields);
        async { Err(NO_FEATURE_SETS.to_string()) }
    }
}
