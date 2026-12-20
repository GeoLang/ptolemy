// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use projicio_core::{Coord3d, Transform};
use ptolemy_core::geoconvert::{map_wkb_coordinates, wkb_bbox};
use ptolemy_core::schema::ValidationError;
use ptolemy_core::topology::{
    Covering, GeometryFamily, RuleCrs, TopologyRule, TopologyRuleBody, TopologyRuleKind,
};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::postgres::{StoreError, branch_features_subquery, parse_geometry_type};
use crate::write_rules::stored_value_error;

const TOPOLOGY_RULE_COLUMNS: &str = "id, dataset_id, rule, subtype_code, covering_dataset_id, covering_subtype_code, tolerance, tolerance_srid, tolerance_crs_wkt";

pub(crate) fn topology_rule_from_row(row: &PgRow) -> Result<TopologyRule, StoreError> {
    let id: Uuid = row.get("id");
    let rule: String = row.get("rule");
    let body = TopologyRuleBody {
        rule: serde_json::from_value(serde_json::Value::String(rule))
            .map_err(|e| stored_value_error(format!("topology rule {id}: {e}")))?,
        subtype_code: row.get("subtype_code"),
        covering_dataset_id: row.get("covering_dataset_id"),
        covering_subtype_code: row.get("covering_subtype_code"),
        tolerance: row.get("tolerance"),
        tolerance_srid: row.get("tolerance_srid"),
        tolerance_crs_wkt: row.get("tolerance_crs_wkt"),
    };
    body.into_rule(row.get("dataset_id"))
        .map_err(|e| stored_value_error(format!("topology rule {id}: {e}")))
}

async fn rules_where(
    conn: &mut PgConnection,
    column: &str,
    dataset_id: Uuid,
) -> Result<Vec<TopologyRule>, StoreError> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TOPOLOGY_RULE_COLUMNS} FROM topology_rules WHERE {column} = $1 ORDER BY id"
    )))
    .bind(dataset_id)
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(topology_rule_from_row)
    .collect()
}

pub struct StoredTopologyRule {
    pub id: Uuid,
    pub rule: TopologyRule,
}

impl crate::postgres::PgStore {
    pub async fn topology_rules(
        &self,
        dataset_id: Uuid,
    ) -> Result<Vec<StoredTopologyRule>, StoreError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {TOPOLOGY_RULE_COLUMNS} FROM topology_rules WHERE dataset_id = $1 ORDER BY id"
        )))
        .bind(dataset_id)
        .fetch_all(self.read_pool())
        .await?
        .iter()
        .map(|row| {
            Ok(StoredTopologyRule {
                id: row.get("id"),
                rule: topology_rule_from_row(row)?,
            })
        })
        .collect()
    }
}

// ─── Rule definitions ───────────────────────────────────────────────

struct RuleProjection {
    into_rule_crs: Transform,
    into_storage_crs: Transform,
}

impl RuleProjection {
    fn of(rule: &TopologyRule) -> Result<RuleProjection, StoreError> {
        let crs = rule.crs.user_input();
        let unreadable =
            |e: projicio_core::Error| StoreError::Conflict(format!("the rule's CRS: {e}"));
        Ok(RuleProjection {
            into_rule_crs: Transform::new("EPSG:4326", &crs).map_err(unreadable)?,
            into_storage_crs: Transform::new(&crs, "EPSG:4326").map_err(unreadable)?,
        })
    }

    fn storage_point(&self, x: f64, y: f64) -> String {
        match self.into_storage_crs.convert(Coord3d { x, y, z: 0.0 }) {
            Ok(point) => format!("POINT({} {})", point.x, point.y),
            Err(_) => format!("POINT({x} {y}) in the rule's CRS"),
        }
    }
}

async fn dataset_family(
    conn: &mut PgConnection,
    dataset_id: Uuid,
) -> Result<Option<GeometryFamily>, StoreError> {
    let geometry_type: String =
        sqlx::query_scalar("SELECT geometry_type FROM datasets WHERE id = $1")
            .bind(dataset_id)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("dataset {dataset_id}")))?;
    Ok(GeometryFamily::of(parse_geometry_type(geometry_type)?))
}

async fn subtype_field(
    conn: &mut PgConnection,
    dataset_id: Uuid,
    code: i32,
) -> Result<String, StoreError> {
    sqlx::query_scalar("SELECT subtype_field FROM subtypes WHERE dataset_id = $1 AND code = $2")
        .bind(dataset_id)
        .bind(code)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| {
            StoreError::Conflict(format!(
                "dataset {dataset_id} has no subtype with code {code}"
            ))
        })
}

async fn main_branch(conn: &mut PgConnection, dataset_id: Uuid) -> Result<Uuid, StoreError> {
    sqlx::query_scalar("SELECT id FROM branches WHERE dataset_id = $1 AND name = 'main'")
        .bind(dataset_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| {
            StoreError::Conflict(format!(
                "covering dataset {dataset_id} has no main branch to check against"
            ))
        })
}

pub(crate) async fn validate_topology_rule(
    conn: &mut PgConnection,
    rule: &TopologyRule,
) -> Result<(), StoreError> {
    let family_refusal = |dataset_id: Uuid, wanted: GeometryFamily| {
        StoreError::Conflict(format!(
            "{} needs dataset {dataset_id} to hold {} geometries",
            rule.kind.as_str(),
            wanted.name()
        ))
    };
    let wanted = rule.kind.checked_family();
    if dataset_family(conn, rule.dataset_id).await? != Some(wanted) {
        return Err(family_refusal(rule.dataset_id, wanted));
    }
    if let Some(code) = rule.subtype_code {
        subtype_field(conn, rule.dataset_id, code).await?;
    }
    if let (Some(covering), Some(wanted)) = (rule.covering, rule.kind.covering_family()) {
        if dataset_family(conn, covering.dataset_id).await? != Some(wanted) {
            return Err(family_refusal(covering.dataset_id, wanted));
        }
        if let Some(code) = covering.subtype_code {
            subtype_field(conn, covering.dataset_id, code).await?;
        }
    }
    RuleProjection::of(rule)?;
    Ok(())
}

// ─── Candidates in the rule's CRS ───────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Checked,
    Covering,
}

impl Side {
    fn as_str(self) -> &'static str {
        match self {
            Side::Checked => "checked",
            Side::Covering => "covering",
        }
    }
}

async fn reset_candidates(conn: &mut PgConnection) -> Result<(), StoreError> {
    sqlx::raw_sql(
        "CREATE TEMP TABLE IF NOT EXISTS topology_candidates (
             feature_id uuid, dataset_id uuid, side text, geometry geometry
         ) ON COMMIT DROP;
         CREATE INDEX IF NOT EXISTS topology_candidates_geometry
             ON topology_candidates USING gist (geometry);
         TRUNCATE topology_candidates;",
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

struct CandidateQuery {
    side: Side,
    branch_id: Uuid,
    dataset_id: Uuid,
    subtype_code: Option<i32>,
    envelope: Option<[f64; 4]>,
}

fn into_rule_crs(
    projection: &RuleProjection,
    feature_id: Uuid,
    wkb: &[u8],
) -> Result<Vec<u8>, StoreError> {
    map_wkb_coordinates(wkb, &mut |x, y| {
        projection
            .into_rule_crs
            .convert(Coord3d { x, y, z: 0.0 })
            .map(|point| (point.x, point.y))
            .map_err(|e| e.to_string())
    })
    .map_err(|e| {
        StoreError::Conflict(format!(
            "feature {feature_id} cannot be put in the rule's CRS: {e}"
        ))
    })
}

fn native_matches(row: &PgRow, crs: &RuleCrs) -> bool {
    let srid: Option<i32> = row.get("native_srid");
    let wkt: Option<String> = row.get("native_crs_wkt");
    match crs {
        RuleCrs::Epsg(rule_srid) => wkt.is_none() && srid == Some(*rule_srid),
        RuleCrs::Wkt(rule_wkt) => wkt.as_deref() == Some(rule_wkt.as_str()),
    }
}

async fn fill_candidates(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    projection: &RuleProjection,
    query: CandidateQuery,
) -> Result<(), StoreError> {
    let subtype = match query.subtype_code {
        Some(code) => Some((subtype_field(conn, query.dataset_id, code).await?, code)),
        None => None,
    };
    let [min_x, min_y, max_x, max_y] = match query.envelope {
        Some(envelope) => envelope.map(Some),
        None => [None; 4],
    };
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT f.id, ST_AsBinary(f.geometry) AS geometry,
                ST_AsBinary(f.native_geometry) AS native_geometry,
                ST_SRID(f.native_geometry) AS native_srid, f.native_crs_wkt
         FROM {} f
         WHERE f.geometry IS NOT NULL
           AND ($2::float8 IS NULL OR f.geometry && ST_MakeEnvelope($2, $3, $4, $5, 4326))
           AND ($6::text IS NULL OR f.properties->>$6 = $7::text)",
        branch_features_subquery("$1")
    )))
    .bind(query.branch_id)
    .bind(min_x)
    .bind(min_y)
    .bind(max_x)
    .bind(max_y)
    .bind(subtype.as_ref().map(|(field, _)| field.clone()))
    .bind(subtype.as_ref().map(|(_, code)| code.to_string()))
    .fetch_all(&mut *conn)
    .await?;
    let mut ids = Vec::with_capacity(rows.len());
    let mut geometries = Vec::with_capacity(rows.len());
    for row in &rows {
        let feature_id: Uuid = row.get("id");
        let native: Option<Vec<u8>> = row.get("native_geometry");
        let geometry = match native {
            Some(native) if native_matches(row, &rule.crs) => native,
            _ => into_rule_crs(projection, feature_id, row.get("geometry"))?,
        };
        ids.push(feature_id);
        geometries.push(geometry);
    }
    sqlx::query(
        "INSERT INTO topology_candidates (feature_id, dataset_id, side, geometry)
         SELECT c.feature_id, $2, $3, ST_GeomFromWKB(c.wkb, 0)
         FROM unnest($1::uuid[], $4::bytea[]) AS c(feature_id, wkb)",
    )
    .bind(&ids)
    .bind(query.dataset_id)
    .bind(query.side.as_str())
    .bind(&geometries)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

fn grow(bbox: [f64; 4], by: f64) -> [f64; 4] {
    [bbox[0] - by, bbox[1] - by, bbox[2] + by, bbox[3] + by]
}

fn union_bbox(boxes: impl IntoIterator<Item = [f64; 4]>) -> Option<[f64; 4]> {
    boxes.into_iter().reduce(|a, b| {
        [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]
    })
}

// a straight edge in the rule's CRS bends in EPSG:4326, so each side is sampled
const ENVELOPE_SAMPLES_PER_SIDE: usize = 16;

fn storage_envelope(
    projection: &RuleProjection,
    rule_bbox: [f64; 4],
) -> Result<[f64; 4], StoreError> {
    let [min_x, min_y, max_x, max_y] = rule_bbox;
    let mut points = Vec::with_capacity(4 * (ENVELOPE_SAMPLES_PER_SIDE + 1));
    for step in 0..=ENVELOPE_SAMPLES_PER_SIDE {
        let t = step as f64 / ENVELOPE_SAMPLES_PER_SIDE as f64;
        let x = min_x + t * (max_x - min_x);
        let y = min_y + t * (max_y - min_y);
        points.extend([(x, min_y), (x, max_y), (min_x, y), (max_x, y)]);
    }
    let converted = points
        .into_iter()
        .map(|(x, y)| {
            projection
                .into_storage_crs
                .convert(Coord3d { x, y, z: 0.0 })
                .map(|point| [point.x, point.y, point.x, point.y])
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            StoreError::Conflict(format!(
                "the edited area cannot be put back in EPSG:4326: {e}"
            ))
        })?;
    union_bbox(converted).ok_or_else(|| StoreError::Conflict("empty envelope".into()))
}

fn rule_crs_bbox(geometries: &[Vec<u8>]) -> Result<Option<[f64; 4]>, StoreError> {
    let boxes = geometries
        .iter()
        .map(|wkb| wkb_bbox(wkb))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| stored_value_error(e.to_string()))?;
    Ok(union_bbox(boxes))
}

// ─── The checks ─────────────────────────────────────────────────────

fn violation(feature_id: Uuid, rule: &TopologyRule, message: String) -> ValidationError {
    ValidationError {
        feature_id,
        field: None,
        rule: rule.kind.as_str().to_string(),
        message,
    }
}

async fn overlaps(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    touched: &[Uuid],
) -> Result<Vec<ValidationError>, StoreError> {
    let rows = sqlx::query(
        "SELECT t.feature_id, o.feature_id AS other_id
         FROM topology_candidates t JOIN topology_candidates o
           ON o.side = 'checked' AND o.geometry && t.geometry AND o.feature_id <> t.feature_id
         WHERE t.side = 'checked' AND t.feature_id = ANY($1)
           AND ST_Relate(t.geometry, o.geometry, '2********')
           AND NOT ST_IsEmpty(ST_Buffer(
               ST_CollectionExtract(ST_Intersection(t.geometry, o.geometry), 3), -$2))
         ORDER BY t.feature_id, o.feature_id",
    )
    .bind(touched)
    .bind(rule.tolerance)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let other: Uuid = row.get("other_id");
            violation(
                row.get("feature_id"),
                rule,
                format!("overlaps feature {other}"),
            )
        })
        .collect())
}

async fn gaps(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    projection: &RuleProjection,
    region: &[(Uuid, Vec<u8>)],
) -> Result<Vec<ValidationError>, StoreError> {
    let (ids, geometries): (Vec<Uuid>, Vec<Vec<u8>>) = region.iter().cloned().unzip();
    // polygons inside a hole that do not touch its edge hide a thin gap unless the union is subtracted
    let rows = sqlx::query(
        "WITH region_parts AS (
             SELECT r.feature_id, ST_GeomFromWKB(r.wkb, 0) AS geometry
             FROM unnest($1::uuid[], $2::bytea[]) AS r(feature_id, wkb)),
         region AS (SELECT ST_Union(geometry) AS geometry FROM region_parts),
         near AS (
             SELECT c.geometry FROM topology_candidates c, region r
             WHERE c.side = 'checked' AND ST_DWithin(c.geometry, r.geometry, $3)),
         merged AS (SELECT ST_Union(geometry) AS geometry FROM near),
         holes AS (
             SELECT ST_Difference(ST_MakePolygon(ST_InteriorRingN(p.geom, n)), merged.geometry) AS gap
             FROM merged, ST_Dump(merged.geometry) AS p,
                  generate_series(1, ST_NumInteriorRings(p.geom)) AS n)
         SELECT ST_X(ST_PointOnSurface(h.gap)) AS x, ST_Y(ST_PointOnSurface(h.gap)) AS y,
                (SELECT rp.feature_id FROM region_parts rp
                  ORDER BY ST_Distance(rp.geometry, h.gap), rp.feature_id LIMIT 1) AS feature_id
         FROM holes h, region
         WHERE NOT ST_IsEmpty(h.gap) AND ST_Intersects(h.gap, region.geometry)
           AND NOT ST_IsEmpty(ST_Buffer(h.gap, -$3))
         ORDER BY x, y",
    )
    .bind(&ids)
    .bind(&geometries)
    .bind(rule.tolerance)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let point = projection.storage_point(row.get("x"), row.get("y"));
            violation(
                row.get("feature_id"),
                rule,
                format!("leaves a gap at {point}"),
            )
        })
        .collect())
}

async fn uncovered(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    covering: Covering,
    touched: &[Uuid],
) -> Result<Vec<ValidationError>, StoreError> {
    let (sql, message) = match rule.kind {
        TopologyRuleKind::MustBeCoveredByFeature => (
            "SELECT t.feature_id FROM topology_candidates t
             WHERE t.side = 'checked' AND t.feature_id = ANY($1) AND NOT EXISTS (
                 SELECT 1 FROM topology_candidates c
                 WHERE c.side = 'covering' AND ST_DWithin(c.geometry, t.geometry, $2)
                   AND ST_CoveredBy(t.geometry, ST_Buffer(c.geometry, $2)))
             ORDER BY t.feature_id",
            format!(
                "is not inside a single feature of dataset {}",
                covering.dataset_id
            ),
        ),
        _ => (
            "SELECT t.feature_id FROM topology_candidates t
             WHERE t.side = 'checked' AND t.feature_id = ANY($1)
               AND NOT ST_CoveredBy(t.geometry, ST_Buffer(COALESCE(
                   (SELECT ST_Union(c.geometry) FROM topology_candidates c
                     WHERE c.side = 'covering' AND ST_DWithin(c.geometry, t.geometry, $2)),
                   'POLYGON EMPTY'::geometry), $2))
             ORDER BY t.feature_id",
            format!("is not inside dataset {}", covering.dataset_id),
        ),
    };
    let ids: Vec<Uuid> = sqlx::query_scalar(sql)
        .bind(touched)
        .bind(rule.tolerance)
        .fetch_all(&mut *conn)
        .await?;
    Ok(ids
        .into_iter()
        .map(|feature_id| violation(feature_id, rule, message.clone()))
        .collect())
}

async fn self_intersections(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    touched: &[Uuid],
) -> Result<Vec<ValidationError>, StoreError> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT feature_id FROM topology_candidates
         WHERE side = 'checked' AND feature_id = ANY($1) AND NOT ST_IsSimple(geometry)
         ORDER BY feature_id",
    )
    .bind(touched)
    .fetch_all(&mut *conn)
    .await?;
    Ok(ids
        .into_iter()
        .map(|feature_id| violation(feature_id, rule, "crosses itself".into()))
        .collect())
}

async fn dangles(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    projection: &RuleProjection,
    touched: &[Uuid],
    parents: &[Vec<u8>],
) -> Result<Vec<ValidationError>, StoreError> {
    // far ends of untouched lines can reach lines outside the candidates
    let rows = sqlx::query(
        "WITH parents AS (SELECT ST_GeomFromWKB(wkb, 0) AS geometry FROM unnest($3::bytea[]) AS wkb),
         ends AS (
             SELECT c.feature_id, e.geom AS point
             FROM topology_candidates c, ST_Dump(ST_Boundary(c.geometry)) AS e
             WHERE c.side = 'checked' AND (c.feature_id = ANY($1) OR EXISTS (
                 SELECT 1 FROM parents p WHERE ST_DWithin(e.geom, p.geometry, $2))))
         SELECT e.feature_id, ST_X(e.point) AS x, ST_Y(e.point) AS y FROM ends e
         WHERE NOT EXISTS (
             SELECT 1 FROM topology_candidates o
             WHERE o.side = 'checked' AND o.feature_id <> e.feature_id
               AND ST_DWithin(o.geometry, e.point, $2))
         ORDER BY e.feature_id, x, y",
    )
    .bind(touched)
    .bind(rule.tolerance)
    .bind(parents)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let point = projection.storage_point(row.get("x"), row.get("y"));
            violation(
                row.get("feature_id"),
                rule,
                format!("has a dangling end at {point}"),
            )
        })
        .collect())
}

async fn uncovered_endpoints(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    projection: &RuleProjection,
    covering: Covering,
    touched: &[Uuid],
) -> Result<Vec<ValidationError>, StoreError> {
    let rows = sqlx::query(
        "WITH parts AS (
             SELECT c.feature_id, d.geom FROM topology_candidates c, ST_Dump(c.geometry) AS d
             WHERE c.side = 'checked' AND c.feature_id = ANY($1)),
         ends AS (
             SELECT feature_id, ST_StartPoint(geom) AS point FROM parts
             UNION SELECT feature_id, ST_EndPoint(geom) FROM parts)
         SELECT e.feature_id, ST_X(e.point) AS x, ST_Y(e.point) AS y FROM ends e
         WHERE NOT EXISTS (
             SELECT 1 FROM topology_candidates p
             WHERE p.side = 'covering' AND ST_DWithin(p.geometry, e.point, $2))
         ORDER BY e.feature_id, x, y",
    )
    .bind(touched)
    .bind(rule.tolerance)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let point = projection.storage_point(row.get("x"), row.get("y"));
            violation(
                row.get("feature_id"),
                rule,
                format!(
                    "has an end at {point} with no point of dataset {}",
                    covering.dataset_id
                ),
            )
        })
        .collect())
}

// ─── Running a rule ─────────────────────────────────────────────────

pub(crate) struct Touched {
    pub ids: Vec<Uuid>,
    pub new_geometries: Vec<(Uuid, Vec<u8>)>,
    pub parent_geometries: Vec<(Uuid, Vec<u8>)>,
}

pub(crate) enum Scope<'a> {
    Branch,
    Touched(&'a Touched),
    CoveringChanged(&'a [(Uuid, Vec<u8>)]),
}

struct Checked {
    touched: Vec<Uuid>,
    region: Vec<(Uuid, Vec<u8>)>,
    parents: Vec<Vec<u8>>,
    covering_envelope: Option<[f64; 4]>,
}

fn rule_crs_geometries(
    projection: &RuleProjection,
    geometries: &[(Uuid, Vec<u8>)],
) -> Result<Vec<(Uuid, Vec<u8>)>, StoreError> {
    geometries
        .iter()
        .map(|(id, wkb)| Ok((*id, into_rule_crs(projection, *id, wkb)?)))
        .collect()
}

async fn checked_rows(conn: &mut PgConnection) -> Result<Vec<(Uuid, Vec<u8>)>, StoreError> {
    Ok(sqlx::query(
        "SELECT feature_id, ST_AsBinary(geometry) AS geometry FROM topology_candidates
         WHERE side = 'checked' ORDER BY feature_id",
    )
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(|row| (row.get("feature_id"), row.get("geometry")))
    .collect())
}

async fn fill_checked(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    projection: &RuleProjection,
    branch_id: Uuid,
    scope: &Scope<'_>,
) -> Result<Checked, StoreError> {
    let query = |envelope| CandidateQuery {
        side: Side::Checked,
        branch_id,
        dataset_id: rule.dataset_id,
        subtype_code: rule.subtype_code,
        envelope,
    };
    match scope {
        Scope::Branch => {
            fill_candidates(conn, rule, projection, query(None)).await?;
            let region = checked_rows(conn).await?;
            Ok(Checked {
                touched: region.iter().map(|(id, _)| *id).collect(),
                region,
                parents: Vec::new(),
                covering_envelope: None,
            })
        }
        Scope::Touched(touched) => {
            let new = rule_crs_geometries(projection, &touched.new_geometries)?;
            let parents = rule_crs_geometries(projection, &touched.parent_geometries)?;
            let region: Vec<(Uuid, Vec<u8>)> = new.into_iter().chain(parents.clone()).collect();
            let wkbs: Vec<Vec<u8>> = region.iter().map(|(_, wkb)| wkb.clone()).collect();
            let Some(bbox) = rule_crs_bbox(&wkbs)? else {
                return Ok(Checked {
                    touched: Vec::new(),
                    region,
                    parents: Vec::new(),
                    covering_envelope: None,
                });
            };
            let envelope = storage_envelope(projection, grow(bbox, rule.tolerance))?;
            fill_candidates(conn, rule, projection, query(Some(envelope))).await?;
            Ok(Checked {
                touched: touched.ids.clone(),
                region,
                parents: parents.into_iter().map(|(_, wkb)| wkb).collect(),
                covering_envelope: Some(envelope),
            })
        }
        Scope::CoveringChanged(changed) => {
            let parents = rule_crs_geometries(projection, changed)?;
            let wkbs: Vec<Vec<u8>> = parents.iter().map(|(_, wkb)| wkb.clone()).collect();
            let Some(bbox) = rule_crs_bbox(&wkbs)? else {
                return Ok(Checked {
                    touched: Vec::new(),
                    region: Vec::new(),
                    parents: Vec::new(),
                    covering_envelope: None,
                });
            };
            let envelope = storage_envelope(projection, grow(bbox, rule.tolerance))?;
            fill_candidates(conn, rule, projection, query(Some(envelope))).await?;
            let touched: Vec<Uuid> = sqlx::query_scalar(
                "SELECT DISTINCT c.feature_id FROM topology_candidates c,
                        unnest($1::bytea[]) AS p(wkb)
                 WHERE c.side = 'checked'
                   AND ST_DWithin(c.geometry, ST_GeomFromWKB(p.wkb, 0), $2)
                 ORDER BY c.feature_id",
            )
            .bind(&wkbs)
            .bind(rule.tolerance)
            .fetch_all(&mut *conn)
            .await?;
            let touched_rows: Vec<Vec<u8>> = checked_rows(conn)
                .await?
                .into_iter()
                .filter(|(id, _)| touched.contains(id))
                .map(|(_, wkb)| wkb)
                .collect();
            let covering_envelope = match rule_crs_bbox(&touched_rows)? {
                Some(bbox) => Some(storage_envelope(projection, grow(bbox, rule.tolerance))?),
                None => None,
            };
            Ok(Checked {
                touched,
                region: Vec::new(),
                parents: Vec::new(),
                covering_envelope,
            })
        }
    }
}

pub(crate) async fn check_rule(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    branch_id: Uuid,
    scope: Scope<'_>,
) -> Result<Vec<ValidationError>, StoreError> {
    let projection = RuleProjection::of(rule)?;
    reset_candidates(conn).await?;
    let checked = fill_checked(conn, rule, &projection, branch_id, &scope).await?;
    if checked.touched.is_empty() && checked.parents.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(covering) = rule.covering
        && (checked.covering_envelope.is_some() || matches!(scope, Scope::Branch))
    {
        let covering_main = main_branch(conn, covering.dataset_id).await?;
        let query = CandidateQuery {
            side: Side::Covering,
            branch_id: covering_main,
            dataset_id: covering.dataset_id,
            subtype_code: covering.subtype_code,
            envelope: checked.covering_envelope,
        };
        fill_candidates(conn, rule, &projection, query).await?;
    }
    match (rule.kind, rule.covering) {
        (TopologyRuleKind::PolygonsMustNotOverlap, _) => {
            overlaps(conn, rule, &checked.touched).await
        }
        (TopologyRuleKind::PolygonsMustNotHaveGaps, _) => {
            gaps(conn, rule, &projection, &checked.region).await
        }
        (
            TopologyRuleKind::MustBeCoveredByFeature | TopologyRuleKind::MustBeCoveredByDataset,
            Some(covering),
        ) => uncovered(conn, rule, covering, &checked.touched).await,
        (TopologyRuleKind::LinesMustNotSelfIntersect, _) => {
            self_intersections(conn, rule, &checked.touched).await
        }
        (TopologyRuleKind::LinesMustNotHaveDangles, _) => {
            dangles(conn, rule, &projection, &checked.touched, &checked.parents).await
        }
        (TopologyRuleKind::LineEndpointsMustBeCoveredBy, Some(covering)) => {
            uncovered_endpoints(conn, rule, &projection, covering, &checked.touched).await
        }
        (
            TopologyRuleKind::MustBeCoveredByFeature
            | TopologyRuleKind::MustBeCoveredByDataset
            | TopologyRuleKind::LineEndpointsMustBeCoveredBy,
            None,
        ) => Err(stored_value_error(format!(
            "{} has no covering dataset",
            rule.kind.as_str()
        ))),
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CommittedBranch {
    pub branch_id: Uuid,
    pub dataset_id: Uuid,
}

pub(crate) async fn check_commit(
    conn: &mut PgConnection,
    committed: CommittedBranch,
    touched: &Touched,
) -> Result<Vec<ValidationError>, StoreError> {
    let mut violations = Vec::new();
    for rule in rules_where(conn, "dataset_id", committed.dataset_id).await? {
        violations
            .extend(check_rule(conn, &rule, committed.branch_id, Scope::Touched(touched)).await?);
    }
    if touched.parent_geometries.is_empty() {
        return Ok(violations);
    }
    let committed_to_main: bool =
        sqlx::query_scalar("SELECT name = 'main' FROM branches WHERE id = $1")
            .bind(committed.branch_id)
            .fetch_one(&mut *conn)
            .await?;
    if !committed_to_main {
        return Ok(violations);
    }
    for rule in rules_where(conn, "covering_dataset_id", committed.dataset_id).await? {
        let covered_branches: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM branches WHERE dataset_id = $1 ORDER BY id")
                .bind(rule.dataset_id)
                .fetch_all(&mut *conn)
                .await?;
        for branch_id in covered_branches {
            for found in check_rule(
                conn,
                &rule,
                branch_id,
                Scope::CoveringChanged(&touched.parent_geometries),
            )
            .await?
            {
                violations.push(ValidationError {
                    message: format!("{} on branch {branch_id}", found.message),
                    ..found
                });
            }
        }
    }
    Ok(violations)
}

pub(crate) async fn lock_commit_branches(
    conn: &mut PgConnection,
    committed: CommittedBranch,
) -> Result<(), StoreError> {
    let mut locked: Vec<Uuid> = Vec::new();
    loop {
        let missing: Vec<Uuid> = branches_to_lock(conn, committed)
            .await?
            .into_iter()
            .filter(|id| !locked.contains(id))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        sqlx::query("SELECT id FROM branches WHERE id = ANY($1) ORDER BY id FOR UPDATE")
            .bind(&missing)
            .fetch_all(&mut *conn)
            .await?;
        locked.extend(missing);
    }
}

async fn branches_to_lock(
    conn: &mut PgConnection,
    committed: CommittedBranch,
) -> Result<Vec<Uuid>, StoreError> {
    let mut branches: Vec<Uuid> = sqlx::query_scalar(
        "SELECT b.id FROM topology_rules r
         JOIN branches b ON b.dataset_id = r.covering_dataset_id AND b.name = 'main'
         WHERE r.dataset_id = $1
         UNION
         SELECT b.id FROM topology_rules r
         JOIN branches b ON b.dataset_id = r.dataset_id
         WHERE r.covering_dataset_id = $1
           AND (SELECT name = 'main' FROM branches WHERE id = $2)",
    )
    .bind(committed.dataset_id)
    .bind(committed.branch_id)
    .fetch_all(&mut *conn)
    .await?;
    branches.push(committed.branch_id);
    branches.sort_unstable();
    branches.dedup();
    Ok(branches)
}
