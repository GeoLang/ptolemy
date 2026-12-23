// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_core::Crs;
use ptolemy_core::changeset::Changeset;
use ptolemy_core::diff::{DiffOp, NativeGeometry};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::attribute_rules::{CalculationRules, native_from_columns};
use crate::crs::Projection;
use crate::permission::Writer;
use crate::postgres::{CommitOptions, ExpectedHead, PgStore, StoreError, branch_features_subquery};

#[derive(Debug, Serialize)]
pub struct WrittenParcel {
    pub id: Uuid,
    pub apn: String,
}

#[derive(Debug, Serialize)]
pub struct ParcelEdit {
    pub changeset: Changeset,
    pub parcels: Vec<WrittenParcel>,
}

struct Parcel {
    id: Uuid,
    apn: String,
    properties: Map<String, Value>,
    boundary_wkb: Vec<u8>,
    // None for EPSG:4326
    crs: Option<Crs>,
}

struct NewParcel {
    apn: String,
    properties: Map<String, Value>,
    boundary_wkb: Vec<u8>,
}

struct ParcelReplacement<'a> {
    branch_id: Uuid,
    head: Option<Uuid>,
    sources: &'a [Parcel],
    projection: Option<Projection>,
    new_parcels: Vec<NewParcel>,
    message: &'a str,
}

fn projection_of(crs: Option<&Crs>) -> Result<Option<Projection>, StoreError> {
    crs.map(Projection::of).transpose()
}

fn cut_line_wkt(line: &[[f64; 2]], projection: Option<&Projection>) -> Result<String, StoreError> {
    if line.len() < 2 {
        return Err(StoreError::Invalid("the cut line needs two points".into()));
    }
    let positions =
        line.iter()
            .map(|&[longitude, latitude]| {
                let (x, y) =
                    match projection {
                        None => (longitude, latitude),
                        Some(projection) => projection
                            .crs_coordinate(longitude, latitude)
                            .map_err(|e| {
                                StoreError::Invalid(format!(
                                    "the cut line cannot be put in the parcel's CRS: {e}"
                                ))
                            })?,
                    };
                Ok(format!("{x} {y}"))
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(format!("LINESTRING({})", positions.join(",")))
}

// 1e-10 of a coordinate is 0.5 mm at a northing of 5,000,000 m and 0.9 mm at 80 degrees
const SHARED_CORNER_TOLERANCE: f64 = 1e-10;

// ViewTopia sets this on a survey parcel, whose course lines are features of another dataset
const COURSE_COUNT_PROPERTY: &str = "course_count";

const SPLIT_FROM_PROPERTY: &str = "split_from";
const MERGED_FROM_PROPERTY: &str = "merged_from";

const SQUARE_METRES_PER_AREA_PROPERTY: [(&str, f64); 4] = [
    ("area_sqm", 1.0),
    ("sqft", 0.092_903_04),
    ("area_sqft", 0.092_903_04),
    ("acres", 4_046.856_422_4),
];

impl PgStore {
    async fn parcel(&self, branch_id: Uuid, parcel_id: Uuid) -> Result<Parcel, StoreError> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT f.properties, ST_AsBinary(f.geometry) AS geometry,
                    ST_AsBinary(f.native_geometry) AS native_geometry,
                    ST_SRID(f.native_geometry) AS native_srid, f.native_crs_wkt,
                    ST_GeometryType(boundary) IN ('ST_Polygon', 'ST_MultiPolygon')
                        AND ST_NumGeometries(boundary) = 1 AS is_one_polygon,
                    ST_IsValidReason(boundary) AS validity
             FROM {} f
             CROSS JOIN LATERAL (
                 SELECT COALESCE(f.native_geometry, f.geometry) AS boundary
             ) AS surveyed
             WHERE f.id = $2",
            branch_features_subquery("$1")
        )))
        .bind(branch_id)
        .bind(parcel_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| {
            StoreError::NotFound(format!("feature {parcel_id} on branch {branch_id}"))
        })?;

        let properties: Map<String, Value> = match row.get("properties") {
            Value::Object(properties) => properties,
            _ => Map::new(),
        };
        let Some(apn) = properties.get("apn").and_then(Value::as_str) else {
            return Err(StoreError::Invalid(format!(
                "feature {parcel_id} has no apn, so it is not a parcel"
            )));
        };
        let apn = apn.to_string();
        if properties.contains_key(COURSE_COUNT_PROPERTY) {
            return Err(StoreError::Invalid(format!(
                "parcel {apn} has saved course lines, which a split or merge leaves behind"
            )));
        }
        if row.get::<Option<bool>, _>("is_one_polygon") != Some(true) {
            return Err(StoreError::Invalid(format!(
                "parcel {apn} is not a single polygon"
            )));
        }
        let validity: String = row.get("validity");
        if validity != "Valid Geometry" {
            return Err(StoreError::Invalid(format!(
                "the boundary of parcel {apn} is not valid: {validity}"
            )));
        }
        let native = native_from_columns(
            row.get("native_geometry"),
            row.get("native_srid"),
            row.get("native_crs_wkt"),
        );
        let (boundary_wkb, crs) = match native {
            None => (row.get("geometry"), None),
            Some(native) => {
                let crs = match (native.srid(), native.crs_wkt()) {
                    (Some(srid), _) => Some(Crs::Epsg(srid)),
                    (None, wkt) => wkt.map(|wkt| Crs::Wkt(wkt.to_string())),
                };
                (native.wkb().to_vec(), crs)
            }
        };
        Ok(Parcel {
            id: parcel_id,
            apn,
            properties,
            boundary_wkb,
            crs,
        })
    }

    async fn replace_parcels(
        &self,
        ParcelReplacement {
            branch_id,
            head,
            sources,
            projection,
            new_parcels,
            message,
        }: ParcelReplacement<'_>,
        author: &str,
        writer: &Writer,
    ) -> Result<ParcelEdit, StoreError> {
        let source_ids: Vec<Uuid> = sources.iter().map(|parcel| parcel.id).collect();
        let mut operations = Vec::with_capacity(new_parcels.len() + sources.len());
        let mut parcels = Vec::with_capacity(new_parcels.len());
        for NewParcel {
            apn,
            mut properties,
            boundary_wkb,
        } in new_parcels
        {
            let geometry_wkb = match &projection {
                None => boundary_wkb.clone(),
                Some(projection) => projection.wkb_in_storage(&boundary_wkb).map_err(|e| {
                    StoreError::Invalid(format!("parcel {apn} cannot be put on the map: {e}"))
                })?,
            };
            self.measure_parcel(&geometry_wkb, &mut properties).await?;
            properties.insert("apn".into(), json!(apn));
            properties.insert("source_parcel_ids".into(), json!(source_ids));
            let id = Uuid::now_v7();
            operations.push(DiffOp::Insert {
                feature_id: id,
                geometry_wkb,
                properties: Value::Object(properties),
                native: sources[0].crs.as_ref().and_then(|crs| match crs {
                    Crs::Epsg(srid) => NativeGeometry::epsg(boundary_wkb, *srid),
                    Crs::Wkt(wkt) => NativeGeometry::wkt(boundary_wkb, wkt.clone()),
                }),
                valid_from: None,
                valid_to: None,
            });
            parcels.push(WrittenParcel { id, apn });
        }
        operations.extend(
            source_ids
                .into_iter()
                .map(|feature_id| DiffOp::Delete { feature_id }),
        );
        let options = CommitOptions {
            expected_head: ExpectedHead::At(head),
            merge_parent: None,
            calculation_rules: CalculationRules::Run,
        };
        let changeset = self
            .commit_onto(branch_id, message, author, &operations, options, writer)
            .await?;
        Ok(ParcelEdit { changeset, parcels })
    }

    async fn measure_parcel(
        &self,
        geometry_wkb: &[u8],
        properties: &mut Map<String, Value>,
    ) -> Result<(), StoreError> {
        let row = sqlx::query(
            "SELECT ST_Area(parcel::geography) AS square_metres,
                    ST_X(ST_Centroid(parcel)) AS longitude, ST_Y(ST_Centroid(parcel)) AS latitude
             FROM ST_GeomFromWKB($1, 4326) AS parcel",
        )
        .bind(geometry_wkb)
        .fetch_one(&self.pool)
        .await?;
        let square_metres: f64 = row.get("square_metres");
        for (name, square_metres_per_unit) in SQUARE_METRES_PER_AREA_PROPERTY {
            if let Some(area) = properties.get_mut(name) {
                *area = json!(square_metres / square_metres_per_unit);
            }
        }
        if properties.contains_key("lng") && properties.contains_key("lat") {
            properties.insert("lng".into(), json!(row.get::<f64, _>("longitude")));
            properties.insert("lat".into(), json!(row.get::<f64, _>("latitude")));
        }
        Ok(())
    }

    pub async fn split_parcel(
        &self,
        branch_id: Uuid,
        parcel_id: Uuid,
        cut_line: &[[f64; 2]],
        author: &str,
        writer: &Writer,
    ) -> Result<ParcelEdit, StoreError> {
        let head = self.get_branch(branch_id).await?.head;
        let parcel = self.parcel(branch_id, parcel_id).await?;
        let projection = projection_of(parcel.crs.as_ref())?;
        let pieces: Vec<Vec<u8>> = sqlx::query_scalar(
            "SELECT ST_AsBinary(CASE WHEN ST_GeometryType(boundary) = 'ST_MultiPolygon'
                                     THEN ST_Multi(piece.geom) ELSE piece.geom END)
             FROM (SELECT ST_GeomFromWKB($1) AS boundary) AS parcel
             CROSS JOIN LATERAL ST_Dump(ST_Split(boundary, ST_GeomFromText($2))) AS piece
             ORDER BY piece.path",
        )
        .bind(&parcel.boundary_wkb)
        .bind(cut_line_wkt(cut_line, projection.as_ref())?)
        .fetch_all(&self.pool)
        .await?;
        if pieces.len() < 2 {
            return Err(StoreError::Invalid(format!(
                "the cut line does not cross parcel {} from side to side",
                parcel.apn
            )));
        }
        let new_parcels = pieces
            .into_iter()
            .enumerate()
            .map(|(index, boundary_wkb)| {
                let mut properties = parcel.properties.clone();
                properties.remove(MERGED_FROM_PROPERTY);
                properties.insert(SPLIT_FROM_PROPERTY.into(), json!(parcel.apn));
                NewParcel {
                    apn: format!("{}-{}", parcel.apn, index + 1),
                    properties,
                    boundary_wkb,
                }
            })
            .collect();
        let message = format!("split parcel {}", parcel.apn);
        self.replace_parcels(
            ParcelReplacement {
                branch_id,
                head,
                sources: &[parcel],
                projection,
                new_parcels,
                message: &message,
            },
            author,
            writer,
        )
        .await
    }

    pub async fn merge_parcels(
        &self,
        branch_id: Uuid,
        parcel_ids: &[Uuid],
        author: &str,
        writer: &Writer,
    ) -> Result<ParcelEdit, StoreError> {
        if parcel_ids.len() < 2 {
            return Err(StoreError::Invalid("a merge needs two parcels".into()));
        }
        let head = self.get_branch(branch_id).await?.head;
        let mut parcels: Vec<Parcel> = Vec::with_capacity(parcel_ids.len());
        for &parcel_id in parcel_ids {
            if parcels.iter().any(|parcel| parcel.id == parcel_id) {
                return Err(StoreError::Invalid(format!(
                    "parcel {parcel_id} is listed twice"
                )));
            }
            parcels.push(self.parcel(branch_id, parcel_id).await?);
        }
        if parcels.iter().any(|parcel| parcel.crs != parcels[0].crs) {
            return Err(StoreError::Invalid(
                "the parcels have coordinates in different CRSs".into(),
            ));
        }
        let boundaries: Vec<&[u8]> = parcels
            .iter()
            .map(|parcel| parcel.boundary_wkb.as_slice())
            .collect();
        // ST_Split rounds a new corner, which can put it off the straight side of the next parcel
        let merged = sqlx::query(
            "WITH RECURSIVE parcel AS (
                 SELECT position, ST_GeomFromWKB(wkb) AS boundary
                 FROM unnest($1::bytea[]) WITH ORDINALITY AS listed(wkb, position)
             ),
             tolerance AS (
                 SELECT $2 * max(GREATEST(abs(ST_XMin(boundary)), abs(ST_XMax(boundary)),
                                          abs(ST_YMin(boundary)), abs(ST_YMax(boundary)))) AS width
                 FROM parcel
             ),
             merged AS (
                 SELECT position, boundary FROM parcel WHERE position = 1
               UNION ALL
                 SELECT parcel.position,
                        ST_Union(ST_Snap(merged.boundary, snapped.boundary, width),
                                 snapped.boundary)
                 FROM merged
                 JOIN parcel ON parcel.position = merged.position + 1
                 CROSS JOIN tolerance
                 CROSS JOIN LATERAL (
                     SELECT ST_Snap(parcel.boundary, merged.boundary, width) AS boundary
                 ) AS snapped
             )
             SELECT ST_NumGeometries(boundary) AS parts,
                    ST_AsBinary(CASE WHEN (SELECT ST_GeometryType(boundary) FROM parcel
                                           WHERE position = 1) = 'ST_MultiPolygon'
                                     THEN ST_Multi(boundary) ELSE boundary END) AS boundary
             FROM merged ORDER BY position DESC LIMIT 1",
        )
        .bind(&boundaries)
        .bind(SHARED_CORNER_TOLERANCE)
        .fetch_one(&self.pool)
        .await?;
        if merged.get::<i32, _>("parts") != 1 {
            return Err(StoreError::Invalid(
                "the parcels do not all share a boundary".into(),
            ));
        }

        let apns: Vec<&str> = parcels.iter().map(|parcel| parcel.apn.as_str()).collect();
        // where parcels differ, the first one listed wins
        let mut properties: Map<String, Value> = parcels
            .iter()
            .rev()
            .flat_map(|parcel| parcel.properties.clone())
            .collect();
        properties.remove(SPLIT_FROM_PROPERTY);
        properties.insert(MERGED_FROM_PROPERTY.into(), json!(apns));
        let new_parcel = NewParcel {
            apn: format!("{}-M", parcels[0].apn),
            properties,
            boundary_wkb: merged.get("boundary"),
        };
        let message = format!("merge parcels {}", apns.join(", "));
        self.replace_parcels(
            ParcelReplacement {
                branch_id,
                head,
                projection: projection_of(parcels[0].crs.as_ref())?,
                sources: &parcels,
                new_parcels: vec![new_parcel],
                message: &message,
            },
            author,
            writer,
        )
        .await
    }
}
