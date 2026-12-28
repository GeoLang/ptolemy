// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use ptolemy_core::geoconvert::wkb_bbox;
use ptolemy_core::schema::ValidationError;
use ptolemy_core::topology::{GeometryFamily, TopologyRule, TopologyRuleBody, TopologyRuleKind};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::crs::Projection;
use crate::permission::{Check, Writer, visible_datasets_sql};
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

pub struct StagedTopologyRule {
    pub rule: TopologyRule,
    /// None checks every branch the check edits
    pub branch_id: Option<Uuid>,
}

pub struct StoredTopologyRule {
    pub id: Uuid,
    pub rule: TopologyRule,
}

fn stored_rule_from_row(row: &PgRow) -> Result<StoredTopologyRule, StoreError> {
    Ok(StoredTopologyRule {
        id: row.get("id"),
        rule: topology_rule_from_row(row)?,
    })
}

async fn rules_where(
    conn: &mut PgConnection,
    column: &str,
    dataset_id: Uuid,
) -> Result<Vec<StoredTopologyRule>, StoreError> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TOPOLOGY_RULE_COLUMNS} FROM topology_rules WHERE {column} = $1 ORDER BY id"
    )))
    .bind(dataset_id)
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(stored_rule_from_row)
    .collect()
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
        .map(stored_rule_from_row)
        .collect()
    }

    pub async fn topology_rule(&self, id: Uuid) -> Result<TopologyRule, StoreError> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {TOPOLOGY_RULE_COLUMNS} FROM topology_rules WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(self.read_pool())
        .await?
        // a rule on datasets the caller cannot read answers with these same words
        .ok_or_else(|| StoreError::NotFound("not found".into()))?;
        topology_rule_from_row(&row)
    }
}

// ─── Rule definitions ───────────────────────────────────────────────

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

async fn may_read(
    conn: &mut PgConnection,
    dataset_id: Uuid,
    writer: &Writer,
) -> Result<bool, StoreError> {
    let user_id = match writer.check() {
        Check::Skip => return Ok(true),
        Check::Deny => None,
        Check::Ladder(user_id) => Some(user_id),
    };
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM datasets d WHERE d.id = $1 AND {})",
        visible_datasets_sql("d", 2, 3)
    )))
    .bind(dataset_id)
    .bind(false)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?)
}

async fn main_branch(
    conn: &mut PgConnection,
    dataset_id: Uuid,
    dataset_name: &str,
) -> Result<Uuid, StoreError> {
    sqlx::query_scalar("SELECT id FROM branches WHERE dataset_id = $1 AND name = 'main'")
        .bind(dataset_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| {
            StoreError::Conflict(format!(
                "{dataset_name} covers this one and has no main branch to check against"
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
    Projection::of(&rule.crs)?;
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

#[derive(Clone, Copy)]
struct CandidateQuery {
    side: Side,
    branch_id: Uuid,
    dataset_id: Uuid,
    subtype_code: Option<i32>,
    envelope: Option<[f64; 4]>,
    writer_may_read: bool,
}

// GEOS raises on the intersection or union of a polygon that crosses itself
fn valid_geometry_sql(wkb: &str) -> String {
    let geometry = format!("ST_GeomFromWKB({wkb}, 0)");
    format!(
        "CASE WHEN ST_IsValid({geometry}) THEN {geometry}
              ELSE ST_CollectionExtract(ST_MakeValid({geometry}), ST_Dimension({geometry}) + 1) END"
    )
}

fn into_rule_crs(
    projection: &Projection,
    feature_name: &str,
    wkb: &[u8],
) -> Result<Vec<u8>, StoreError> {
    projection.wkb_in_crs(wkb).map_err(|e| {
        StoreError::Conflict(format!(
            "{feature_name} cannot be put in the rule's CRS: {e}"
        ))
    })
}

struct SubtypeFilter {
    field: String,
    code: String,
}

async fn subtype_filter(
    conn: &mut PgConnection,
    query: CandidateQuery,
) -> Result<Option<SubtypeFilter>, StoreError> {
    let Some(code) = query.subtype_code else {
        return Ok(None);
    };
    Ok(Some(SubtypeFilter {
        field: subtype_field(conn, query.dataset_id, code).await?,
        code: code.to_string(),
    }))
}

struct CandidateCount {
    total: i64,
    in_envelope: i64,
}

async fn count_candidates(
    conn: &mut PgConnection,
    query: CandidateQuery,
    [min_x, min_y, max_x, max_y]: [f64; 4],
) -> Result<CandidateCount, StoreError> {
    let subtype = subtype_filter(conn, query).await?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) AS total,
                count(*) FILTER (WHERE f.geometry && ST_MakeEnvelope($2, $3, $4, $5, 4326))
                    AS in_envelope
         FROM {} f
         WHERE f.geometry IS NOT NULL AND ($6::text IS NULL OR f.properties->>$6 = $7::text)",
        branch_features_subquery("$1")
    )))
    .bind(query.branch_id)
    .bind(min_x)
    .bind(min_y)
    .bind(max_x)
    .bind(max_y)
    .bind(subtype.as_ref().map(|subtype| &subtype.field))
    .bind(subtype.as_ref().map(|subtype| &subtype.code))
    .fetch_one(&mut *conn)
    .await?;
    Ok(CandidateCount {
        total: row.get("total"),
        in_envelope: row.get("in_envelope"),
    })
}

async fn fill_candidates(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    projection: &Projection,
    query: CandidateQuery,
) -> Result<(), StoreError> {
    let subtype = subtype_filter(conn, query).await?;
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
    .bind(subtype.as_ref().map(|subtype| &subtype.field))
    .bind(subtype.as_ref().map(|subtype| &subtype.code))
    .fetch_all(&mut *conn)
    .await?;
    let mut ids = Vec::with_capacity(rows.len());
    let mut geometries = Vec::with_capacity(rows.len());
    for row in &rows {
        let feature_id: Uuid = row.get("id");
        let native: Option<Vec<u8>> = row.get("native_geometry");
        let geometry = match native {
            Some(native)
                if rule
                    .crs
                    .names_native(row.get("native_srid"), row.get("native_crs_wkt")) =>
            {
                native
            }
            _ => {
                let feature_name = match query.writer_may_read {
                    true => format!("feature {feature_id}"),
                    false => "a feature of a dataset you cannot read".to_string(),
                };
                into_rule_crs(projection, &feature_name, row.get("geometry"))?
            }
        };
        ids.push(feature_id);
        geometries.push(geometry);
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO topology_candidates (feature_id, dataset_id, side, geometry)
         SELECT c.feature_id, $2, $3, {}
         FROM unnest($1::uuid[], $4::bytea[]) AS c(feature_id, wkb)",
        valid_geometry_sql("c.wkb")
    )))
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

fn around_both(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn union_bbox(boxes: impl IntoIterator<Item = [f64; 4]>) -> Option<[f64; 4]> {
    boxes.into_iter().reduce(around_both)
}

// a straight edge in the rule's CRS bends in EPSG:4326, so each side is sampled
const ENVELOPE_SAMPLES_PER_SIDE: usize = 16;

fn storage_envelope(projection: &Projection, rule_bbox: [f64; 4]) -> Result<[f64; 4], StoreError> {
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
                .storage_coordinate(x, y)
                .map(|(x, y)| [x, y, x, y])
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

struct Gap {
    violation: ValidationError,
    bbox: [f64; 4],
}

async fn gaps(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    projection: &Projection,
    region: &[(Uuid, Vec<u8>)],
    distance_from_region: Option<f64>,
) -> Result<Vec<Gap>, StoreError> {
    let (ids, geometries): (Vec<Uuid>, Vec<Vec<u8>>) = region.iter().cloned().unzip();
    // polygons inside a hole that do not touch its edge hide a thin gap unless the union is subtracted
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "WITH region_parts AS (
             SELECT r.feature_id, {} AS geometry
             FROM unnest($1::uuid[], $2::bytea[]) AS r(feature_id, wkb)),
         region AS (SELECT ST_Union(geometry) AS geometry FROM region_parts),
         near AS (
             SELECT c.geometry FROM topology_candidates c, region r
             WHERE c.side = 'checked'
               AND ($4::float8 IS NULL OR ST_DWithin(c.geometry, r.geometry, $4))),
         merged AS (SELECT ST_Union(geometry) AS geometry FROM near),
         holes AS (
             SELECT ST_Difference(ST_MakePolygon(ST_InteriorRingN(p.geom, n)), merged.geometry) AS gap
             FROM merged, ST_Dump(merged.geometry) AS p,
                  generate_series(1, ST_NumInteriorRings(p.geom)) AS n)
         SELECT ST_X(ST_PointOnSurface(h.gap)) AS x, ST_Y(ST_PointOnSurface(h.gap)) AS y,
                ST_XMin(h.gap) AS min_x, ST_YMin(h.gap) AS min_y,
                ST_XMax(h.gap) AS max_x, ST_YMax(h.gap) AS max_y,
                (SELECT rp.feature_id FROM region_parts rp
                  ORDER BY ST_Distance(rp.geometry, h.gap), rp.feature_id LIMIT 1) AS feature_id
         FROM holes h, region
         WHERE NOT ST_IsEmpty(h.gap) AND ST_Intersects(h.gap, region.geometry)
           AND NOT ST_IsEmpty(ST_Buffer(h.gap, -$3))
         ORDER BY x, y",
        valid_geometry_sql("r.wkb")
    )))
    .bind(&ids)
    .bind(&geometries)
    .bind(rule.tolerance)
    .bind(distance_from_region)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| Gap {
            violation: gap_violation(rule, projection, row),
            bbox: ["min_x", "min_y", "max_x", "max_y"].map(|column| row.get(column)),
        })
        .collect())
}

fn gap_violation(rule: &TopologyRule, projection: &Projection, row: &PgRow) -> ValidationError {
    let point = projection.storage_point(row.get("x"), row.get("y"));
    violation(
        row.get("feature_id"),
        rule,
        format!("leaves a gap at {point}"),
    )
}

async fn gaps_of_every_candidate(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    projection: &Projection,
) -> Result<Vec<ValidationError>, StoreError> {
    // subtracting the union of the whole branch from each hole takes minutes on 50,000 polygons
    // a corner on the side of a neighbour leaves a crack in another CRS, which opens the gap unless the union is grown
    let rows = sqlx::query(
        "WITH merged AS (
             SELECT ST_Buffer(ST_Union(geometry), $1, 'quad_segs=2') AS geometry
             FROM topology_candidates WHERE side = 'checked'),
         holes AS (
             SELECT ST_MakePolygon(ST_InteriorRingN(p.geom, n)) AS hole
             FROM merged, ST_Dump(merged.geometry) AS p,
                  generate_series(1, ST_NumInteriorRings(p.geom)) AS n),
         gaps AS (
             SELECT ST_Difference(h.hole, (
                 SELECT COALESCE(ST_Union(ST_Buffer(c.geometry, $1, 'quad_segs=2')),
                                 'POLYGON EMPTY'::geometry)
                 FROM topology_candidates c
                 WHERE c.side = 'checked' AND ST_Intersects(c.geometry, h.hole))) AS gap
             FROM holes h)
         SELECT ST_X(ST_PointOnSurface(g.gap)) AS x, ST_Y(ST_PointOnSurface(g.gap)) AS y,
                (SELECT c.feature_id FROM topology_candidates c WHERE c.side = 'checked'
                  ORDER BY c.geometry <-> g.gap, c.feature_id LIMIT 1) AS feature_id
         FROM gaps g
         WHERE NOT ST_IsEmpty(g.gap)
         ORDER BY x, y",
    )
    .bind(rule.tolerance)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| gap_violation(rule, projection, row))
        .collect())
}

async fn areas_that_can_close_a_ring(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    touched: &[Uuid],
) -> Result<Vec<[f64; 4]>, StoreError> {
    let rows = sqlx::query(
        "WITH areas AS (
             SELECT row_number() OVER () AS id, d.geom AS geometry
             FROM (SELECT ST_Union(geometry) AS geometry FROM topology_candidates
                    WHERE side = 'checked' AND feature_id = ANY($1)) AS new_polygons,
                  ST_Dump(new_polygons.geometry) AS d),
         around AS (
             SELECT a.id, ST_Union(n.geometry) AS geometry
             FROM areas a JOIN (
                 SELECT NULL::bigint AS id, geometry FROM topology_candidates
                  WHERE side = 'checked' AND feature_id <> ALL($1)
                 UNION ALL SELECT id, geometry FROM areas) AS n
               ON n.id IS DISTINCT FROM a.id AND ST_DWithin(n.geometry, a.geometry, $2)
             GROUP BY a.id)
         SELECT ST_XMin(a.geometry) AS min_x, ST_YMin(a.geometry) AS min_y,
                ST_XMax(a.geometry) AS max_x, ST_YMax(a.geometry) AS max_y
         FROM areas a JOIN around USING (id)
         WHERE (SELECT cardinality(ST_ClusterIntersecting(contact.geom))
                FROM ST_Dump(ST_Intersection(ST_Buffer(a.geometry, $2), around.geometry)) AS contact) > 1",
    )
    .bind(touched)
    .bind(rule.tolerance)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| ["min_x", "min_y", "max_x", "max_y"].map(|column| row.get(column)))
        .collect())
}

fn contains(outer: [f64; 4], inner: [f64; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

fn intersects(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

fn grown_windows(windows: Vec<[f64; 4]>) -> Vec<[f64; 4]> {
    let mut merged: Vec<[f64; 4]> = Vec::new();
    for window in windows {
        let size = (window[2] - window[0]).max(window[3] - window[1]);
        let mut window = grow(window, size);
        merged.retain(|other| {
            let overlaps = intersects(*other, window);
            if overlaps {
                window = around_both(window, *other);
            }
            !overlaps
        });
        merged.push(window);
    }
    merged
}

// each window reads the whole branch once to count, and the polygons are unioned inside the commit
const MAX_RING_WINDOWS: usize = 20;
const MAX_RING_POLYGONS: i64 = 20_000;

async fn ring_gaps(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    projection: &Projection,
    query: CandidateQuery,
    checked: &Checked,
) -> Result<Vec<Gap>, StoreError> {
    // a new area that meets the polygons around it in one place cannot close a ring
    let mut windows = areas_that_can_close_a_ring(conn, rule, &checked.touched)
        .await?
        .into_iter()
        .map(|area| storage_envelope(projection, area))
        .collect::<Result<Vec<_>, _>>()?;
    let mut polygons_left = MAX_RING_POLYGONS;
    let mut found = Vec::new();
    while !windows.is_empty() {
        windows = grown_windows(windows);
        if windows.len() > MAX_RING_WINDOWS {
            continue;
        }
        let mut open = Vec::new();
        for window in windows {
            let count = count_candidates(conn, query, window).await?;
            polygons_left -= count.in_envelope;
            if polygons_left < 0 {
                return Ok(found);
            }
            let gaps =
                gaps_in_window(conn, rule, projection, query, &checked.region, window).await?;
            if gaps.is_empty() && count.in_envelope < count.total {
                open.push(window);
            }
            found.extend(gaps);
        }
        windows = open;
    }
    Ok(found)
}

async fn gaps_in_window(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    projection: &Projection,
    query: CandidateQuery,
    region: &[(Uuid, Vec<u8>)],
    mut window: [f64; 4],
) -> Result<Vec<Gap>, StoreError> {
    loop {
        reset_candidates(conn).await?;
        let envelope = Some(window);
        fill_candidates(conn, rule, projection, CandidateQuery { envelope, ..query }).await?;
        let found = gaps(conn, rule, projection, region, None).await?;
        let Some(holes) = union_bbox(found.iter().map(|gap| gap.bbox)) else {
            return Ok(found);
        };
        let holes = storage_envelope(projection, holes)?;
        if contains(window, holes) {
            return Ok(found);
        }
        // polygons outside the window can fill a hole that extends past it
        window = around_both(window, holes);
    }
}

async fn uncovered(
    conn: &mut PgConnection,
    rule: &TopologyRule,
    covering_name: &str,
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
            format!("is not inside a single feature of {covering_name}"),
        ),
        _ => (
            "SELECT t.feature_id FROM topology_candidates t
             WHERE t.side = 'checked' AND t.feature_id = ANY($1)
               AND NOT ST_CoveredBy(t.geometry, ST_Buffer(COALESCE(
                   (SELECT ST_Union(c.geometry) FROM topology_candidates c
                     WHERE c.side = 'covering' AND ST_DWithin(c.geometry, t.geometry, $2)),
                   'POLYGON EMPTY'::geometry), $2))
             ORDER BY t.feature_id",
            format!("is not inside {covering_name}"),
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
    projection: &Projection,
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
    projection: &Projection,
    covering_name: &str,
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
                format!("has an end at {point} with no point of {covering_name}"),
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
    projection: &Projection,
    geometries: &[(Uuid, Vec<u8>)],
) -> Result<Vec<(Uuid, Vec<u8>)>, StoreError> {
    geometries
        .iter()
        .map(|(id, wkb)| {
            Ok((
                *id,
                into_rule_crs(projection, &format!("feature {id}"), wkb)?,
            ))
        })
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
    projection: &Projection,
    checked: CandidateQuery,
    scope: &Scope<'_>,
) -> Result<Checked, StoreError> {
    let query = |envelope| CandidateQuery {
        envelope,
        ..checked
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
    writer: &Writer,
) -> Result<Vec<ValidationError>, StoreError> {
    let projection = Projection::of(&rule.crs)?;
    reset_candidates(conn).await?;
    let query = CandidateQuery {
        side: Side::Checked,
        branch_id,
        dataset_id: rule.dataset_id,
        subtype_code: rule.subtype_code,
        envelope: None,
        writer_may_read: may_read(conn, rule.dataset_id, writer).await?,
    };
    let checked = fill_checked(conn, rule, &projection, query, &scope).await?;
    if checked.touched.is_empty() && checked.parents.is_empty() {
        return Ok(Vec::new());
    }
    let covering_is_readable = match rule.covering {
        Some(covering) => may_read(conn, covering.dataset_id, writer).await?,
        None => false,
    };
    let covering_name = rule.covering.map(|covering| match covering_is_readable {
        true => format!("dataset {}", covering.dataset_id),
        false => "a dataset you cannot read".to_string(),
    });
    if let (Some(covering), Some(covering_name)) = (rule.covering, &covering_name)
        && (checked.covering_envelope.is_some() || matches!(scope, Scope::Branch))
    {
        let covering_main = main_branch(conn, covering.dataset_id, covering_name).await?;
        let query = CandidateQuery {
            side: Side::Covering,
            branch_id: covering_main,
            dataset_id: covering.dataset_id,
            subtype_code: covering.subtype_code,
            envelope: checked.covering_envelope,
            writer_may_read: covering_is_readable,
        };
        fill_candidates(conn, rule, &projection, query).await?;
    }
    match (rule.kind, &covering_name) {
        (TopologyRuleKind::PolygonsMustNotOverlap, _) => {
            overlaps(conn, rule, &checked.touched).await
        }
        (TopologyRuleKind::PolygonsMustNotHaveGaps, _) if matches!(scope, Scope::Branch) => {
            gaps_of_every_candidate(conn, rule, &projection).await
        }
        (TopologyRuleKind::PolygonsMustNotHaveGaps, _) => {
            let near = Some(rule.tolerance);
            let mut found = gaps(conn, rule, &projection, &checked.region, near).await?;
            if matches!(scope, Scope::Touched(_)) {
                found.extend(ring_gaps(conn, rule, &projection, query, &checked).await?);
            }
            let mut violations: Vec<ValidationError> = Vec::new();
            for gap in found {
                if !violations
                    .iter()
                    .any(|v| v.message == gap.violation.message)
                {
                    violations.push(gap.violation);
                }
            }
            Ok(violations)
        }
        (
            TopologyRuleKind::MustBeCoveredByFeature | TopologyRuleKind::MustBeCoveredByDataset,
            Some(covering_name),
        ) => uncovered(conn, rule, covering_name, &checked.touched).await,
        (TopologyRuleKind::LinesMustNotSelfIntersect, _) => {
            self_intersections(conn, rule, &checked.touched).await
        }
        (TopologyRuleKind::LinesMustNotHaveDangles, _) => {
            dangles(conn, rule, &projection, &checked.touched, &checked.parents).await
        }
        (TopologyRuleKind::LineEndpointsMustBeCoveredBy, Some(covering_name)) => {
            uncovered_endpoints(conn, rule, &projection, covering_name, &checked.touched).await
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
    writer: &Writer,
) -> Result<Vec<ValidationError>, StoreError> {
    let mut violations = Vec::new();
    for StoredTopologyRule { rule, .. } in
        rules_where(conn, "dataset_id", committed.dataset_id).await?
    {
        let scope = Scope::Touched(touched);
        violations.extend(check_rule(conn, &rule, committed.branch_id, scope, writer).await?);
    }
    let Some((first_changed, _)) = touched.parent_geometries.first() else {
        return Ok(violations);
    };
    let committed_to_main: bool =
        sqlx::query_scalar("SELECT name = 'main' FROM branches WHERE id = $1")
            .bind(committed.branch_id)
            .fetch_one(&mut *conn)
            .await?;
    if !committed_to_main {
        return Ok(violations);
    }
    for StoredTopologyRule { id, rule } in
        rules_where(conn, "covering_dataset_id", committed.dataset_id).await?
    {
        let covered_is_readable = may_read(conn, rule.dataset_id, writer).await?;
        let covered_branches: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM branches WHERE dataset_id = $1 ORDER BY id")
                .bind(rule.dataset_id)
                .fetch_all(&mut *conn)
                .await?;
        for branch_id in covered_branches {
            let scope = Scope::CoveringChanged(&touched.parent_geometries);
            let found = check_rule(conn, &rule, branch_id, scope, writer).await?;
            if !found.is_empty() && !covered_is_readable {
                violations.push(violation(
                    *first_changed,
                    &rule,
                    format!(
                        "this commit uncovers features of a dataset you cannot read, against \
                         topology rule {id}, which a writer of this dataset can delete"
                    ),
                ));
                break;
            }
            for found in found {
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
    committed: &[Uuid],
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
    committed: &[Uuid],
) -> Result<Vec<Uuid>, StoreError> {
    let mut branches: Vec<Uuid> = sqlx::query_scalar(
        "SELECT b.id FROM branches c
         JOIN topology_rules r ON r.dataset_id = c.dataset_id
         JOIN branches b ON b.dataset_id = r.covering_dataset_id AND b.name = 'main'
         WHERE c.id = ANY($1)
         UNION
         SELECT b.id FROM branches c
         JOIN topology_rules r ON r.covering_dataset_id = c.dataset_id
         JOIN branches b ON b.dataset_id = r.dataset_id
         WHERE c.id = ANY($1) AND c.name = 'main'",
    )
    .bind(committed)
    .fetch_all(&mut *conn)
    .await?;
    branches.extend(committed);
    branches.sort_unstable();
    branches.dedup();
    Ok(branches)
}
