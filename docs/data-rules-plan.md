# Data rules

A checked box is built and in `docs/reference.md`, an unchecked one is not.
The plan makes Ptolemy enforce what it stores today and never reads: the
dataset schema, coded-value and range domains, subtypes, geometry type
constraints, topology rules and attribute rules. Attribute rules are written
in a subset of Esri Arcade and run in a new crate, `ptolemy-arcade`. A write
that breaks any rule is refused whole, with an error naming each feature and
rule. Creating a rule over stored features that break it is refused the same
way, so a stored rule always holds for the stored data. A check-only route
runs every check over a set of edits and writes nothing. The PostGIS
Topology routes under `/api/v1/topologies` are a separate subsystem and do
not change.

Five stages, each shippable alone, in this order:

1. Schema, domains, subtypes and geometry types on every write path, and the
   check-only route.
2. Topology rules on commit and merge.
3. `ptolemy-arcade`, with calculation and constraint rules over one feature.
4. FeatureSet functions, which read other features and other datasets.
5. Validation rules and the error store.

## One write path

Every write reaches `feature_versions` through `PgStore::commit_onto`, or
`PgStore::commit_branches` for several branches, in
`crates/ptolemy-storage/src/postgres.rs`. `PgStore::commit` calls `commit_onto` with
`CommitParents { expected_head: ExpectedHead::Any, merge_parent: None }`.
`sync_push`, `qgis_push`, `apply_edits`, `resolve_and_merge`, `PgStore::merge`,
`split_parcel`, `merge_parcels` and `repair_geometries` call it with an `ExpectedHead::At` head. No other
code inserts into `feature_versions`:
`index_branch_features_h3` and `embed_branch_features` in `writes.rs` update
the `h3_index` and `embedding` columns only, and `compact_versions` deletes
old versions. The callers:

| Write | Handler | File in `crates/ptolemy-api/src` |
|---|---|---|
| `POST /api/v1/branches/{id}/commit` | `commit` | `routes.rs` |
| `POST /api/v1/branches/{id}/batch` | `batch_commit` | `routes.rs` |
| `POST /api/v1/commits` | `commit_branches`, through `PgStore::commit_branches` | `routes.rs` |
| `POST /api/v1/branches/{target_id}/merge/{source_id}` | `merge_branches`, through `PgStore::merge` | `routes.rs` |
| `POST /api/v1/reviews/{id}/merge` | `merge_review`, through `PgStore::merge` | `review.rs` |
| `POST /api/v1/branches/{target_id}/merge/{source_id}/resolve` | `resolve_and_merge` | `conflicts.rs` |
| `POST /api/v1/branches/{id}/import/geojson` and `/import/csv` | `commit_imported` | `formats.rs` |
| `POST /api/v1/sync/push` | `sync_push` | `sync.rs` |
| `POST /api/v1/qgis/branches/{branch_id}/transaction` | `wfs_transaction` | `qgis.rs` |
| `POST /api/v1/qgis/branches/{branch_id}/sync` | `qgis_push` | `qgis.rs` |
| ArcGIS `applyEdits` | `apply_edits` | `arcgis.rs` |
| `POST /api/v1/branches/{id}/repair` | `PgStore::repair_geometries` | `quality.rs` |
| `POST /api/v1/incidents` | `create_incident` | `verticals.rs` |
| `POST /api/v1/branches/{id}/parcels/split` and `/parcels/merge` | `split_parcel`, `merge_parcels`, through `PgStore` methods of the same names | `real_estate.rs` |
| CLI `commit` and `import` | `Commands::Commit`, `Commands::Import` | `crates/ptolemy-cli/src/main.rs` |

All checks run inside `commit_onto`, in its transaction, after the branch
row is locked. No handler checks anything. `PgStore::validate_commit` and its
two calls, in `commit` and `apply_edits`, are deleted. The CLI's
`Writer::Unenforced` skips the permission ladder only, so CLI writes are
checked like the rest.

`commit_onto` changes order. It inserts the changeset and moves
`branches.head` to it at the start of the transaction, where today it moves
the head last. Inside the transaction the branch then reads as the parent's
features plus every version inserted so far, through
`branch_features_subquery` run on the transaction's connection. Other
connections see the old head until the transaction commits. Each operation
goes through these steps:

1. Resolve. An update's omitted geometry, properties and valid times come
   from the branch chain, as the `previous` query in `commit_onto` fetches
   them now. The result is a `ResolvedVersion`, the row
   about to be written. Stage 3 adds the parent version beside it for
   updates and deletes, for `$originalFeature`.
2. Apply the default subtype and its default values, on insert only
   (stage 1).
3. Run calculation rules (stage 3).
4. Check schema, domains, subtype and geometry type (stage 1).
5. Run constraint rules (stage 3).
6. Insert the version.

After the last operation the topology rules run over the features the
commit touched (stage 2). These steps live in `PgStore::apply_operations`,
which takes the open transaction and returns every violation it found.
`commit_onto` calls it and, when the list is not empty, returns
`Err(StoreError::RuleViolations(..))`. The transaction rolls back and no part
of the write is stored. The check-only route calls the same function.

`StoreError::RuleViolations(Vec<ValidationError>)` is a new variant.
`ValidationError` in `crates/ptolemy-core/src/schema.rs` already has
`feature_id`, `field`, `rule` and `message`. `errors::store_error_status`
answers it with 422 and one line per violation, `feature <uuid>: <rule>:
<message>`. `EsriError::refused` answers it with Esri code 400, as
`apply_edits` answers a schema failure now. `QgisError`, `routes.rs`,
`workspace.rs` and `attachments.rs` match `StoreError` variants themselves
and each get the arm. The branch commit answers 422 where it answers 400
today.

An import still skips rows that do not parse and lists them, as
`import_response` does. A parsed row that breaks a rule refuses the whole
import.

## Rule creation over stored features

These writes check the live features of every branch of the dataset before
they store anything, and answer 409 with the same per-feature lines when one
breaks the new rule:

- `PUT /api/v1/datasets/{id}/schema`, `set_dataset_schema`, with the new
  fields and field domains (stage 1).
- `POST /api/v1/datasets/{id}/subtypes`, `create_subtype`, with its code and
  its domain assignments (stage 1).
- `POST /api/v1/datasets/{id}/topology-rules` (stage 2).
- `POST /api/v1/datasets/{id}/attribute-rules` for a constraint rule, and
  `PUT /api/v1/attribute-rules/{id}` when it sets `enabled` to true or
  changes the expression of an enabled constraint rule (stage 3).

`PgStore::check_stored_features` runs the check in one read-only
transaction and returns the violations. A domain row alone applies to
nothing, so `create_domain` checks no features. It applies once a field or a
subtype names it, and those two writes check.

## Check-only route

A check runs `apply_operations` over a set of edits, on one or more
branches, in one transaction that always rolls back, and answers every
violation. One check can span many request bodies, each inside axum's 2 MB
default, since one dataset's features can exceed one body.

- `POST /api/v1/checks` creates a check and answers its id. Stage 3 adds
  `{"skip_calculation_rules": bool}`.
- `POST /api/v1/checks/{id}/edits` with `{"branch_id": .., "operations":
  [..]}` appends operations, in the `DiffOpRequest` shape the branch commit
  takes. It can be called any number of times, for any branches.
- `POST /api/v1/checks/{id}/topology-rules` with topology rule bodies, in the
  shape `POST /api/v1/datasets/{id}/topology-rules` takes plus `dataset_id`,
  adds rules that are not stored. The run checks them beside the stored ones
  (stage 2).
- `POST /api/v1/checks/{id}/run` answers `{"violations": [{"branch_id",
  "feature_id", "rule", "field", "message"}]}`, all of them, and deletes the
  check.
- `DELETE /api/v1/checks/{id}` deletes a check that was not run.

The run opens one transaction, locks every branch the check names in id
order, and calls `apply_operations` once per branch in the order the edits
arrived. Edits to a dataset's `main` are visible to the checks on later
branches, so a delta that touches several datasets is checked as one
change. Then the transaction rolls back. Commits to the locked branches wait
for the run.

Topology rules sent with a check are checked over every feature of their
dataset on the branch, the inserted ones included, as rule creation checks
stored features. A dataset with no rows yet has an empty `main`, and a check
that inserts its source features and sends its topology rules checks those
rules over the source data before anything is written.

`044_rule_checks.sql` holds the staged edits:

```sql
CREATE TABLE rule_checks (
    id UUID PRIMARY KEY,
    created_by TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE rule_check_operations (
    check_id UUID NOT NULL REFERENCES rule_checks(id) ON DELETE CASCADE,
    position BIGSERIAL,
    branch_id UUID NOT NULL REFERENCES branches(id) ON DELETE CASCADE,
    operation JSONB NOT NULL,
    PRIMARY KEY (check_id, position)
);
```

`045_topology_rules.sql` adds the staged topology rules with the stored ones:

```sql
CREATE TABLE rule_check_topology_rules (
    check_id UUID NOT NULL REFERENCES rule_checks(id) ON DELETE CASCADE,
    rule JSONB NOT NULL
);
```

`POST /api/v1/checks` deletes checks created more than a day before. Each
route needs `ptolemy:write` and a write grant on every branch it names, since
the run locks those branches.

The route is built in stage 1 with the stage 1 checks. Each later stage adds
its checks to `apply_operations`, and the route runs them with no change of
its own, except `/topology-rules`, which comes with stage 2.

## Stage 1: schema, domains, subtypes, geometry types

### The check now

`DatasetSchema::validate_properties` in `crates/ptolemy-core/src/schema.rs`
checks one properties object against `fields`: `required`, then the JSON type
for `field_type`, then `allowed_values`, then `min` and `max`.
`PgStore::validate_commit` loads `dataset_schemas` through
`get_dataset_schema` and runs it on inserts and on updates that carry
properties. It skips updates with `properties: None`, `geometry_rules`,
`datasets.geometry_type`, domains and subtypes.

### The check after

`DatasetWriteRules` in `schema.rs` holds one dataset's optional
`DatasetSchema`, its `GeometryType` from `datasets.geometry_type`, its domains
and its subtypes. `PgStore::dataset_write_rules` loads it once per commit on
the transaction, from `dataset_schemas`, `datasets`, `domains` and
`subtypes`. `DatasetWriteRules::check(&self, version: &ResolvedVersion) ->
Vec<ValidationError>` is pure, so verne can run it on source rows through a
dependency on `ptolemy-core`. It runs `validate_properties` unchanged, then:

- Domain. `FieldDef` gains `domain: Option<String>`, the name of a domain of
  the same dataset. A field's domain is the feature subtype's
  `domain_assignments` entry for that field when there is one, else the
  field's `domain`. A coded-value domain requires the value to equal a `code`
  in `coded_values`, compared as numbers for `integer` and `float` domains so
  `1` matches `1.0`. A range domain requires `range_min <= value <=
  range_max`, or `range_min_date <= value <= range_max_date` for a `date`
  domain. Null passes, since `required` covers it. Rule `domain`, and the
  message names the domain and the value.
- Subtype. When the dataset has subtypes, the value of `subtype_field` must
  be one of their codes. Rule `subtype`.
- Geometry type. The WKB type must be in the family of
  `datasets.geometry_type`, grouped as `esri_geometry_type` in `arcgis.rs`
  groups them. A non-empty `geometry_rules.allowed_types` narrows the family
  to the WKB type names it lists. Rule `geometry_type`.
- `geometry_rules.bounds` against the geometry's bounding box in EPSG:4326,
  rule `bounds`, and `geometry_rules.max_vertices`, rule `max_vertices`.

| `datasets.geometry_type` | Accepted WKB types |
|---|---|
| `point` | Point |
| `multipoint` | MultiPoint |
| `linestring`, `multilinestring` | LineString, MultiLineString |
| `polygon`, `multipolygon` | Polygon, MultiPolygon |
| `geometrycollection` | GeometryCollection |
| `geometry` | any |

WKB and EWKB are read by a `geozero` processor, `wkb_shape` in
`crates/ptolemy-core/src/geoconvert.rs`, which returns the geometry type, the
vertex count and the bounding box.

Default subtype: `datasets.default_subtype_code` names the subtype an insert
gets when it leaves `subtype_field` out or sets it to null, as ArcGIS gives a
new feature the class's default subtype. The insert then gets that subtype's
default values: each key of its `default_values` that is absent from the
properties is set to its default, and a key present with null stays null.
An insert that names its subtype gets that subtype's defaults the same way.
Updates get no defaults. A dataset with subtypes and no
`default_subtype_code` refuses an insert that leaves the subtype out, rule
`subtype`, naming the missing default.

Dates: `FieldType` gains `Date`, written `date`. A value is RFC 3339 text,
the form verne writes, and the type check parses it with `time`. `FieldDef`'s
`min` and `max` become a `FieldBound`, a number for numeric fields and RFC
3339 text for date fields, so `required`, `min` and `max` apply to dates.
Existing schemas hold numbers there and read unchanged. A `date` domain is a
range domain with `range_min_date` and `range_max_date`. `Kind::of` in
`arcgis.rs` maps `Date` to `esriFieldTypeDate`, and the facade reads and
writes its values as epoch milliseconds, the form Esri JSON uses for
dates.

`repair_geometries` writes `ST_MakeValid(geometry)`, which can return a
GeometryCollection for a polygon. It writes
`ST_CollectionExtract(ST_MakeValid(geometry), n)` instead, with `n` 3 for
polygon datasets, 2 for line datasets and 1 for point datasets, so its
commit passes the geometry type check.

### Rule edits

- `create_domain` refuses a `domain_type` other than `coded_value` or
  `range`, a `field_type` other than `string`, `integer`, `float` or `date`,
  a coded domain without `coded_values` as `[{"code": .., "name": ..}]`, a
  `date` domain that is not a range, and a range domain without both bounds
  of its type.
- `delete_domain` answers 409 for a domain that a `FieldDef.domain` or a
  subtype's `domain_assignments` names.
- `create_subtype` refuses a `subtype_field` other than the one the dataset's
  subtypes already use, a code already used, a `domain_assignments` value
  that is not a domain id of the same dataset, and a `default_values` entry
  whose JSON type does not match the field's `field_type`. It takes
  `is_default`, which sets `datasets.default_subtype_code` to its code, and
  the first subtype of a dataset must have it. It then checks the stored
  features.
- `delete_subtype` answers 409 for a subtype a topology rule names on either
  side, and for the default subtype while the dataset has others. Deleting the
  last subtype clears `default_subtype_code`.
- `set_dataset_schema` refuses a `FieldDef.domain` that names no domain of
  the dataset, or one whose `field_type` differs from the field's, and a
  `min` or `max` of the wrong kind for its field. It then checks the stored
  features.

### Data stored before this stage

Schemas, domains and subtypes stored before migration 043 were never checked
against the features, and the migration does not check them.
`quality_report` fills `QualityReport.errors`, always empty today, by running
`DatasetWriteRules::check` over the branch's live features, so those
features can be listed. A feature that breaks a rule stays until its next
edit, which must fix it.

### Migrations

`043_domain_and_subtype_constraints.sql`:

- `UNIQUE (dataset_id, name)` on `domains`, since a field names its domain by
  name.
- `CHECK (domain_type IN ('coded_value', 'range'))` and `CHECK (field_type IN
  ('string', 'integer', 'float', 'date'))` on `domains`.
- `range_min_date TIMESTAMPTZ` and `range_max_date TIMESTAMPTZ` on `domains`.
- `UNIQUE (dataset_id, code)` on `subtypes`.
- `default_subtype_code INTEGER` on `datasets`. Datasets that already have
  subtypes keep it null until a subtype is created with `is_default`.
- A `DO` block that raises, naming the dataset, when existing rows break one
  of these or when one dataset's subtypes name more than one
  `subtype_field`. The migration fails and changes no rows.

`FieldDef.domain`, `FieldType::Date` and `FieldBound` need no DDL,
`dataset_schemas.fields` is JSONB.
`044_rule_checks.sql` holds the check-only route's staged edits, as above.

### Parts

- [x] `ResolvedVersion`, `apply_operations` and the reordered
      `commit_onto`.
- [x] `DatasetWriteRules`, its load and `check`.
- [x] `StoreError::RuleViolations` and its answer in every error type.
- [x] `validate_commit` and its two calls deleted.
- [x] `FieldDef.domain`, `FieldType::Date` and `FieldBound`.
- [x] `datasets.default_subtype_code`, `is_default` on `create_subtype`, and
      the default subtype on insert.
- [x] Refusals in `create_domain`, `delete_domain`, `create_subtype`,
      `delete_subtype` and `set_dataset_schema`.
- [x] `check_stored_features`, called by `set_dataset_schema` and
      `create_subtype`.
- [x] `repair_geometries` keeps the dataset's geometry family.
- [x] `quality_report` errors.
- [x] The check-only routes but `/topology-rules`, and migration 044.
- [x] Migration 043.
- [x] `docs/reference.md`: "Dataset schema", the check-only route, and the
      "Domains, subtypes, attribute rules" and "Geometry type constraints"
      rows of "Not built".

### Tests

Unit tests of `DatasetWriteRules::check` go in
`crates/ptolemy-core/tests/core_tests.rs` beside the `validate_properties`
tests, and tests of `apply_operations` called on a store in
`crates/ptolemy-storage/tests/integration.rs`. The rest go in `crates/ptolemy-api/tests/api_integration.rs` against
PostGIS, built from `setup_app`, `create_dataset`, `create_branch`,
`commit_features`, `request_as` and, for ArcGIS, `editable_layer` and
`post_form`. Each refused write asserts the status, that the message names
the feature id and the rule, and that `history_len` did not change.

- [x] A coded-value and a range domain through branch commit, once on the
      field's own domain and once on a subtype's assigned domain.
- [x] An unknown subtype code refused. An insert without the subtype field
      gets the default subtype and its default values. No defaults on
      update. A dataset with subtypes and no default refuses that insert.
- [x] A date field: a value that is not RFC 3339 refused, `min` and `max`
      as dates, a date range domain, and the field served as
      `esriFieldTypeDate` with epoch milliseconds.
- [x] A point into a polygon dataset refused, a MultiPolygon accepted.
- [x] An update that carries only a geometry, which skips the check today.
- [x] One bad feature through batch commit, GeoJSON import, CSV import, sync
      push, QGIS transaction, QGIS push and `applyEdits`, one test per path.
- [x] A merge whose two sides pass alone and whose merged properties break a
      subtype's domain.
- [x] Repair of a self-intersecting polygon commits a polygon.
- [x] A schema with a field domain, and a subtype, each refused with 409 over
      stored features on a second branch that break them, listing each one.
- [x] The other rule edit refusals.
- [x] `quality_report` lists a feature stored before the rules existed.
- [x] A check sent in three `/edits` bodies over two datasets answers every
      violation and leaves `history_len` and the branch heads unchanged.
      The same edits committed fail with the same violations.
- [x] A custom resolution through `resolve_and_merge` that breaks a domain,
      and an incident on a polygon dataset, each refused.

## Stage 2: topology rules

### Rules

| `rule` | ArcGIS rule | Fails when |
|---|---|---|
| `polygons_must_not_overlap` | Must Not Overlap | two polygons of the dataset share area |
| `polygons_must_not_have_gaps` | Must Not Have Gaps | the union of the dataset's polygons has a hole |
| `must_be_covered_by_feature` | Must Be Covered By, `esriTRTAreaCoveredByArea` | a polygon is not inside a single polygon of the covering dataset |
| `must_be_covered_by_dataset` | Must Be Covered By Feature Class Of, `esriTRTAreaCoveredByAreaClass` | a polygon is not inside the union of the covering dataset's polygons |
| `lines_must_not_self_intersect` | Must Not Self-Intersect | a line is not simple |
| `lines_must_not_have_dangles` | Must Not Have Dangles | a line end touches no other line |
| `line_endpoints_must_be_covered_by` | Endpoint Must Be Covered By | a line end has no point of the covering dataset on it |

A hole inside one polygon is a gap, as Esri counts a void inside a single
polygon. The outer edge of the dataset's coverage is not a gap. Ptolemy
stores no topology errors and no exceptions: a commit or merge that breaks a
rule is refused, and rule creation over data that breaks it is refused.

### Storage and routes

`045_topology_rules.sql` creates `topology_rules`, a name migration 039
dropped, with a new shape:

```sql
CREATE TABLE topology_rules (
    id UUID PRIMARY KEY,
    dataset_id UUID NOT NULL REFERENCES datasets(id) ON DELETE CASCADE,
    rule TEXT NOT NULL CHECK (rule IN (
        'polygons_must_not_overlap', 'polygons_must_not_have_gaps',
        'must_be_covered_by_feature', 'must_be_covered_by_dataset',
        'lines_must_not_self_intersect', 'lines_must_not_have_dangles',
        'line_endpoints_must_be_covered_by')),
    subtype_code INTEGER,
    covering_dataset_id UUID REFERENCES datasets(id) ON DELETE CASCADE,
    covering_subtype_code INTEGER,
    tolerance DOUBLE PRECISION NOT NULL CHECK (tolerance >= 0),
    tolerance_srid INTEGER,
    tolerance_crs_wkt TEXT,
    CHECK ((tolerance_srid IS NULL) <> (tolerance_crs_wkt IS NULL)),
    CHECK ((rule IN ('must_be_covered_by_feature', 'must_be_covered_by_dataset',
                     'line_endpoints_must_be_covered_by'))
           = (covering_dataset_id IS NOT NULL)),
    CHECK (covering_subtype_code IS NULL OR covering_dataset_id IS NOT NULL),
    UNIQUE NULLS NOT DISTINCT
        (dataset_id, rule, subtype_code, covering_dataset_id, covering_subtype_code)
)
```

plus an index on `covering_dataset_id`. CI runs PostGIS on PostgreSQL 17 and
the container docs name 16, both of which have `NULLS NOT DISTINCT`.

`subtype_code` limits the rule to features of that subtype, and
`covering_subtype_code` limits the covering features, as ArcGIS's
`AllOriginSubtypes` and `AllDestinationSubtypes` set to false do. `tolerance`
is in the units of the CRS named by exactly one of `tolerance_srid` and
`tolerance_crs_wkt`, the convention of `native_srid` and `native_crs_wkt` on
a commit operation. `native_from` in `routes.rs` already refuses any other
combination for a feature, and the rule body is read the same way.

Routes in a new `crates/ptolemy-api/src/topology_rules.rs`: `GET` and `POST
/api/v1/datasets/{id}/topology-rules`, `DELETE
/api/v1/topology-rules/{id}`. The writes go in `writes.rs` behind a
`WriteGrant`, as `create_domain` does. `POST` refuses a rule whose dataset or
covering dataset has the wrong geometry family, a caller without a write grant
on the covering dataset, and a CRS that projicio cannot read, then checks the rule over every branch of the dataset, as under
"Rule creation over stored features". Every branch therefore passes every
rule, and a commit only has to check the features it touches.

### CRS and tolerance

`feature_versions.geometry` is always EPSG:4326: `commit_onto` writes it
with `ST_GeomFromWKB($4, 4326)`, and every write path reprojects before it
calls the store. A version may also carry `native_geometry`, the geometry as
the source recorded it, with its CRS as the geometry's SRID or, when no EPSG
code names it, as `native_crs_wkt` (migrations 024 and 025). The branch
commit takes both through `native_from`, and verne sends them for every
feature it loads. `datasets.srid` is not applied to stored geometries.

A rule is checked in its own CRS, so a tolerance of 0.001 m from an ArcGIS
topology means 0.001 m here. For each candidate feature the check takes the
geometry in the rule's CRS:

- `native_geometry` as stored, when its SRID equals `tolerance_srid` or its
  `native_crs_wkt` equals `tolerance_crs_wkt`. These are the source's own
  coordinates, with no transform.
- Otherwise `geometry` transformed from EPSG:4326 with projicio,
  `projicio_core::Transform::new` from `EPSG:4326` to `EPSG:<srid>` or the
  WKT, its source side normalized with `normalized_for_visualization` since
  stored coordinates are longitude first, and `convert_in_place` over every
  vertex.

`projicio-core` becomes a dependency of `ptolemy-storage`, from crates.io.
The check fetches the candidates from PostGIS by `&&` in EPSG:4326, against
the envelope of the touched region transformed into the rule's CRS, grown by
`tolerance`, and transformed back. It writes the geometries in the rule's
CRS into a temporary table, `CREATE TEMP TABLE topology_candidates
(feature_id uuid, dataset_id uuid, side text, geometry geometry) ON COMMIT
DROP`, with a GiST index and SRID 0, and runs the SQL below on it. PostGIS
does no transforming, so the result does not depend on the PROJ that
PostGIS was built with.

Tolerance in each check:

- Overlap: the intersection of two polygons counts when
  `ST_Buffer(ST_Intersection(a, b), -tolerance)` is not empty.
- Gap: a hole counts when `ST_Buffer(hole, -tolerance)` is not empty.
- Covered by one feature or by the dataset: the covering geometry is
  `ST_Buffer(c, tolerance)`.
- Dangle and endpoint: `ST_DWithin(end, other, tolerance)` connects.
- Self-intersection: exact, `ST_IsSimple`.

A tolerance of 0 makes every check exact.

### Covering datasets

A rule with a covering dataset reads that dataset's `main` branch, whatever
branch of the covered dataset is committed. A covering dataset with no
`main` refuses the commit, naming the dataset. A commit to the covering
dataset's `main` checks the covered features on every branch of the covered
dataset. A commit to any other branch of the covering dataset checks
nothing, since no rule reads it.

Both sides lock the branch rows the check reads, with `SELECT id FROM
branches WHERE id = ANY($1) ORDER BY id FOR UPDATE`, in place of the
single-row lock `commit_onto` takes now. Every write that checks stored features
or changes a subtype takes the dataset's branch rows first too, through
`lock_dataset_branches`, before it locks or references the dataset row. A commit to a covered branch locks
it and the covering `main`. A commit to the covering `main` locks it and
every branch of each covered dataset. Without the lock, a commit that shrinks
a covering polygon and a concurrent commit that adds a covered polygon can
each pass and together break the rule. Taking the rows in id order prevents a
deadlock between two such commits.

### Touched features

Inside the commit, after the last operation, `T` is the ids the commit
inserted or updated and `R` is the union of their new geometries and of the
parent geometries of updated and deleted features. Parent geometries come
from `PgStore::contents_at` at the parent changeset. The candidates in
`topology_candidates` are the features near `R` on the committed branch,
which includes the commit's own versions, and, for a covering rule, on the
covering `main`. `side` is `checked` or `covering`. Each violation names a
touched feature and, where there is one, the other feature. Below, `checked`
and `covering` stand for the candidates of each side.

Overlap:

```sql
SELECT t.feature_id, o.feature_id AS other_id
FROM checked t JOIN checked o ON o.geometry && t.geometry AND o.feature_id <> t.feature_id
WHERE t.feature_id = ANY($1)
  AND ST_Relate(t.geometry, o.geometry, '2********')
  AND NOT ST_IsEmpty(ST_Buffer(ST_Intersection(t.geometry, o.geometry), -$2))
```

The pattern `2********` matches interiors that meet in an area, so polygons
that share only an edge pass.

Gaps, over the features near `R`:

```sql
WITH region AS (SELECT ST_Union(g) AS g FROM unnest($1::geometry[]) AS g),
near AS (SELECT c.geometry FROM checked c, region r WHERE ST_DWithin(c.geometry, r.g, $2)),
merged AS (SELECT ST_Union(geometry) AS g FROM near),
holes AS (
    SELECT ST_MakePolygon(ST_InteriorRingN(p.geom, n)) AS hole
    FROM merged, ST_Dump(merged.g) AS p,
         generate_series(1, ST_NumInteriorRings(p.geom)) AS n)
SELECT ST_AsText(ST_PointOnSurface(hole)) FROM holes, region
WHERE ST_Intersects(hole, region.g) AND NOT ST_IsEmpty(ST_Buffer(hole, -$2))
```

`$1` is `R` in the rule's CRS. A point of a hole that lies in `R` and is
uncovered by `near` is uncovered by every feature, since any feature
covering it intersects `R`. The message gives the point, transformed back to
EPSG:4326.

This does not see a ring that `R` closes, since the polygons on its far side
are not near `R`. An edit closes a ring only when a connected part of the new
geometries meets the polygons around it in two or more separate places. For
each such part the same query runs over every polygon in a window that triples
in size until it has a gap, covers the branch, or the commit has loaded 20,000
polygons.

Covered by one feature:

```sql
SELECT t.feature_id FROM checked t
WHERE t.feature_id = ANY($1) AND NOT EXISTS (
    SELECT 1 FROM covering c
    WHERE ST_DWithin(c.geometry, t.geometry, $2)
      AND ST_CoveredBy(t.geometry, ST_Buffer(c.geometry, $2)))
```

Covered by the dataset:

```sql
SELECT t.feature_id FROM checked t
WHERE t.feature_id = ANY($1) AND NOT ST_CoveredBy(t.geometry, ST_Buffer(COALESCE(
    (SELECT ST_Union(c.geometry) FROM covering c WHERE ST_DWithin(c.geometry, t.geometry, $2)),
    'POLYGON EMPTY'::geometry), $2))
```

On a commit to the covering `main`, the covered features on each covered
branch that intersect the parent geometries of updated and deleted covering
features are checked with the same predicates.

Self-intersection: `NOT ST_IsSimple(t.geometry)` for each touched line.

Dangles: the ends of a feature are the points of `ST_Boundary(t.geometry)`,
so a closed part has none and an end that meets another part of the same
feature is not one. An end is a dangle when no other line is within
`tolerance` of it. The touched lines are checked, and so are lines with an
end within `tolerance` of the parent geometry of an updated or deleted line,
since a delete can leave a neighbour dangling.

Endpoints covered by points: for each part of a touched line,
`ST_StartPoint` and `ST_EndPoint` must be within `tolerance` of a covering
point. On a commit to the covering `main`, lines on each covered branch with
an end near the parent geometry of an updated or deleted point are checked.

### Merge

`PgStore::merge` and `resolve_and_merge` commit through `commit_onto` with a
merge parent and the target head they read, so the checks run over the merged operations on the target
branch. When the two sides each add a polygon and the two overlap, the
source's polygon is among the merged operations and the overlap with the
target's is found. A refused merge answers 422, the target head does not
move, and `MergeResult` is unchanged.

### Parts

- [x] Migration 045 and the topology rule routes.
- [x] Rule creation checks every branch.
- [x] `topology_candidates`, filled in the rule's CRS through projicio or
      from `native_geometry`.
- [x] The seven checks with tolerance, scoped to touched features.
- [x] Covering `main` lookup and the covered-branch checks on a commit to it.
- [x] The multi-branch lock for rules with a covering dataset.
- [x] `POST /api/v1/checks/{id}/topology-rules`.
- [x] `docs/reference.md`: the "Topology rule engine" row of "Not built".

### Tests

In `api_integration.rs`:

- [x] An overlapping polygon refused, naming both ids. Polygons sharing an
      edge accepted.
- [x] Deleting an inner polygon refused as a gap. A donut refused. The outer
      edge never reported.
- [x] A polygon spanning two covering polygons passes
      `must_be_covered_by_dataset` and is refused by
      `must_be_covered_by_feature`.
- [x] A polygon outside the covering dataset refused on a `dev` branch, read
      against the covering `main`. Shrinking a covering polygon on `main`
      from under a covered polygon on `dev` refused. A covering dataset with
      no `main` refused.
- [x] A self-intersecting line refused. A dangle refused, a closed line and a
      T junction accepted. Deleting a line that leaves a neighbour dangling
      refused.
- [x] A line end with no point refused. Deleting the point under a line end
      refused.
- [x] Tolerance in a UTM CRS: two polygons in EPSG:32632 that overlap by
      0.0005 m pass with a tolerance of 0.001 and fail with 0.0001, once
      with `native_geometry` in EPSG:32632 and once with EPSG:4326 only.
- [x] A rule with `subtype_code` ignores features of other subtypes.
- [x] Two branches each add one polygon, the two overlap, and the merge is
      refused with the target head unchanged.
- [x] Rule creation refused over violating data on any branch, listing the
      features, and over the wrong geometry family.
- [x] A check on a new dataset with no rows: source polygons as inserts on
      `main` plus an unstored overlap rule answer the overlaps, and nothing
      is written.
- [x] `test_topology_validate` still passes.

## Stage 3: Arcade engine and single-feature rules

### Parser

No Rust crate parses Arcade. crates.io searches for "arcade", "esri" and
"arcgis" in December 2026 return games, Esri JSON and REST clients, and
GitHub has no Rust repository for it. Esri ships Arcade executors only in
ArcGIS Pro (`ArcadeScriptEngine`) and in the ArcGIS Maps SDK for JavaScript
(`esri/arcade`). `ptolemy-arcade` has a hand-written lexer and a
recursive-descent parser with precedence climbing for the operators.

### Crate

`crates/ptolemy-arcade` is a workspace member with no sqlx dependency, so
verne can take it as a git dependency. It uses `time` for dates, already a
workspace dependency. Modules: `lexer.rs`, `parser.rs` producing the tree in
`syntax.rs`, `interpreter.rs`, `value.rs`, `functions/` with one file per
family, and `rule_result.rs` for the return shapes. Public API:

- `parse(source: &str) -> Result<Program, ParseError>`, with line and column.
- `Program::unsupported_functions(&self) -> Vec<String>`, every called name
  outside the supported set.
- `Program::feature_set_names(&self) -> Vec<FeatureSetName>`, the first
  argument of each `FeatureSetByName` call, as a string literal or as a
  marker that it is not one.
- `evaluate<H: Host>(program: &Program, globals: &Globals, host: &mut H) ->
  Result<Value, ArcadeError>`, async because `Host` runs SQL.
- `Host`, implemented by `ArcadeHost` in
  `crates/ptolemy-storage/src/arcade_host.rs` on the commit's transaction.

Geometry functions run in PostGIS through `Host`, one `SELECT ST_...` per
call, so a rule and a topology check give the same answer for the same
geometries.

### Geometry CRS

Arcade geometries are in the dataset's native CRS, as ArcGIS computes in the
feature's spatial reference, so `Area`, `Length`, `Distance`, `Buffer`,
`Densify`, `Generalize` and the other planar functions give lengths and
areas in that CRS's units. `047_dataset_native_crs.sql` adds `native_srid
INTEGER` and `native_crs_wkt TEXT` to `datasets`, at most one of them set,
both null meaning EPSG:4326. `CreateDatasetRequest` takes them as a commit
operation takes `native_srid` and `native_crs_wkt`. `datasets.srid` keeps its
meaning.

`$feature`, `$originalFeature` and every feature a FeatureSet returns carry
their geometry in the rule dataset's native CRS: `native_geometry` when the
version has one in that CRS, otherwise `geometry` transformed from EPSG:4326
with `projicio_core::Transform`, as the topology checks transform. The
geodetic functions, `AreaGeodetic`, `LengthGeodetic`, `DistanceGeodetic`,
`BufferGeodetic` and `DensifyGeodetic`, compute on the ellipsoid whatever
the CRS. A geometry a calculation rule returns is stored as the version's
`native_geometry` in the dataset's native CRS, and transformed to EPSG:4326
for `geometry`. A dataset whose native CRS is EPSG:4326 computes planar
results in degrees, as ArcGIS does for a class in a geographic CRS.

### Language

From the Arcade guide:

- `var` declarations with no block scope, so a variable declared inside `if`
  or `for` is visible after it
  ([variables](https://developers.arcgis.com/arcade/guide/variables/)).
- `if` and `else`, where a condition that is not a Boolean raises
  ([logic](https://developers.arcgis.com/arcade/guide/logic/)).
- `for (init; condition; step)` over a number, `for (var k in x)` over array
  indices, dictionary keys and feature attribute names, `for (var v of x)`,
  `while`, `break` and `continue`
  ([loops](https://developers.arcgis.com/arcade/guide/loops/)).
- `function name(params) { }`, declared before use, with local scope
  ([functions](https://developers.arcgis.com/arcade/guide/functions/)).
- `return`, and the implicit return of the last executable statement
  ([return](https://developers.arcgis.com/arcade/guide/return/)).
- Text in single or double quotes, template literals in backticks with
  `${expression}`
  ([template literals](https://developers.arcgis.com/arcade/guide/template-literals/)).
- Array literals, and dictionary literals with quoted keys as Esri's rule
  examples write `{"errorMessage": "..."}`.
- Member access `a.b` and `a["b"]`, safe access `?.` and `?.[]`.
- Operators `+ - * / %`, `++ --`, `= += -= *= /=`, `== != < <= > >=`,
  `&& || !`, unary `+ -`, and bitwise `& | ^ ~ << >> >>>`
  ([operators](https://developers.arcgis.com/arcade/guide/operators/)).
- `//` and `/* */` comments.

Semantics the tests pin down: identifiers and function names are not
case-sensitive, dictionary keys are not case-sensitive
([types](https://developers.arcgis.com/arcade/guide/types/)), `==` and `!=`
never coerce so `10 == "10"` is false, the ordering comparisons turn text
into a number when the other side is a number, and arrays, dictionaries and
geometries compare by reference.

Types: Null, Boolean, Number, Text, Date, DateOnly, Time, Array, Dictionary,
Feature, Geometry (Point, Multipoint, Polyline, Polygon, Extent), and
FeatureSet from stage 4. Attachment, Portal, KnowledgeGraph, Pixel and Voxel
are left out.

### Functions

Names are from the
[function reference](https://developers.arcgis.com/arcade/function-reference/).

| Family | Supported | Left out |
|---|---|---|
| Logical | Boolean, Decode, DefaultValue, Equals, IIf, IsEmpty, IsNan, TypeOf, When | none |
| Math | Abs, Acos, Asin, Atan, Atan2, Average, Ceil, Constrain, Cos, Exp, Floor, Log, Max, Mean, Min, Number, Pow, Product, Random, Round, Sign, Sin, Sqrt, Stdev, Sum, Tan, Variance | Hash |
| Text | Concatenate, Count, Find, FromCharCode, FromCodePoint, Guid, Left, Lower, Mid, Proper, Replace, Right, Split, StandardizeGuid, Text with Esri's number and date patterns, ToCharCode, ToCodePoint, ToHex, Trim, Upper, UrlEncode | StandardizeFilename |
| Date | Date, DateAdd, DateDiff, DateOnly, Day, Hour, ISOMonth, ISOWeek, ISOWeekday, ISOYear, Millisecond, Minute, Month, Now, Second, Time, Timestamp, Today, ToUTC, Week, Weekday, Year | ChangeTimeZone, TimeZone, TimeZoneOffset, ToLocal |
| Array | All, Any, Array, Back, Count, DefaultValue, Distinct, Erase, Filter, First, Front, HasValue, Includes, IndexOf, Insert, Map, None, Pop, Push, Reduce, Resize, Reverse, Slice, Sort, Splice, Top | none |
| Dictionary | Count, DefaultValue, Dictionary, Erase, FromJSON, GetKeys, GetValues, HasKey, HasValue, Insert | none |
| Feature | DefaultValue, Domain, DomainCode, DomainName, Expects, Feature, HasKey, HasValue, Schema, SubtypeCode, SubtypeName, Subtypes | FeatureInFilter, GdbVersion, TimeReceived |
| Geometry | Angle, Area, AreaGeodetic, Bearing, Buffer, BufferGeodetic, Centroid, Clip, Contains, ConvexHull, Crosses, Cut, Densify, DensifyGeodetic, Difference, Disjoint, Distance, DistanceGeodetic, EnvelopeIntersects, Equals, Extent, Generalize, Geometry, Intersection, Intersects, IsSelfIntersecting, IsSimple, Length, LengthGeodetic, MultiPartToSinglePart, Multipoint, Overlaps, Point, Polygon, Polyline, Relate, Simplify, SymmetricDifference, Touches, Union, Within | ConvertDirection, DistanceToCoordinate, Length3D, MeasureToCoordinate, NearestCoordinate, NearestVertex, Offset, PointToCoordinate, RingIsClockwise, Rotate, SetGeometry |

The Debugging, Enterprise, AI, Portal, Track, Knowledge graph, Pixel and
Voxel families are left out, as is the Database bundle that the calculation
profile adds, `NextSequenceValue` included. `Now` and `Today` read the
new changeset's `created_at`, which `commit_onto` sets from
`clock_timestamp()`, so every rule in one commit reads one time.

### Profiles

From the profile pages for
[calculation](https://developers.arcgis.com/arcade/profiles/attribute-rule-calculation/),
[constraint](https://developers.arcgis.com/arcade/profiles/attribute-rule-constraint/)
and
[validation](https://developers.arcgis.com/arcade/profiles/attribute-rule-validation/)
rules, and Esri's
[dictionary keywords](https://doc.esri.com/en/arcgis-pro/latest/help/data/geodatabases/overview/attribute-rule-dictionary-keywords.html):

| Global | Calculation, constraint | Validation | Value in Ptolemy |
|---|---|---|---|
| `$feature` | yes | yes | the `ResolvedVersion` after defaults and earlier calculation rules, or the parent version on delete |
| `$originalFeature` | yes | no | the parent version on update and delete, null on insert |
| `$editcontext.editType` | yes | no | `INSERT`, `UPDATE` or `DELETE` from the operation |
| `$editcontext.editTag` | yes | no | `""` |
| `$datastore`, `$featureSet` | yes | yes | stage 4 |

The profile pages define `$originalFeature` as "the previous state of the
feature" and say nothing about inserts, and Esri's
[script expression examples](https://doc.esri.com/en/arcgis-pro/latest/help/data/geodatabases/overview/attribute-rule-script-expression.html)
use it only to compare an update with what it replaced. An insert has no
previous version, so it is null there. A rule that reads it on insert uses
`?.` or checks `$editcontext.editType`, as rules written for ArcGIS already
do.

Feature attributes are the feature's properties, read without regard to
case. Two keys that differ only in case make the read raise. `GlobalID` is
the feature id as `{UPPERCASE-UUID}`, the form `attachments::global_id`
serves on the ArcGIS facade. That function moves to `ptolemy-core` so both
use it.

Return shapes:

- Calculation: a Number, Text, Date, DateOnly or Time is written to the
  rule's `field_name`, and so is `{"result": value}`. `{"result":
  {"attributes": {..}, "geometry": g}}` writes the named attributes and the
  geometry, and needs no `field_name`. `{"errorMessage": "..."}` refuses the
  write with that text. A dictionary with `edit`, `calculationRequired` or
  `validationRequired` refuses the write, naming the rule and the key: ArcGIS
  allows those keys only on rules excluded from application evaluation, and
  they are outside the subset.
- Constraint: `true` passes. `false` refuses the write with the rule's
  `error_message`. `{"errorMessage": "..."}` refuses it with that text.
- Validation (stage 5): `true` passes. `false` records an error with the
  rule's `error_message`, and `{"errorMessage": "..."}` records one with that
  text.

A Number written to an `integer` field is stored as a JSON integer when it
has no fractional part, and otherwise the schema check refuses it. A Date is
stored as RFC 3339 text in UTC, the form verne writes.

### Which rules run

On a write, for each operation, the enabled calculation and constraint rules
of its dataset that are not batch rules (stage 5), whose `trigger_event` includes the operation, whose
`subtype_codes` is null or includes the feature's subtype code, and, on
update, whose `triggering_fields` is null or names a property that changed
from the parent version. They run by `execution_order`, then `id`. A
calculation rule with `is_editable = false` refuses an update whose input
sets its `field_name` to a value other than the parent's, or, in a merge, the
source head's. Merges run the same rules on the merged operations, since they go
through `commit_onto`. A merge also writes the target's own changes again, since
`PgStore::diff` orders versions by time, and `apply_operations` runs no subtype
defaults and no attribute rules on an operation whose content the target
already has.
Validation rules have an empty `trigger_event` and never run on a write, only
through the stage 5 route.

Checking stored features for a new or re-enabled constraint rule evaluates
each live feature on every branch with `$editcontext.editType` `UPDATE` and
`$originalFeature` equal to `$feature`, for a rule whose `trigger_event`
includes `update`, and as `INSERT` with no `$originalFeature` for an
insert-only rule. A delete-only rule checks no stored features.

### Skipping calculation rules for ArcGIS deltas

`POST /api/v1/branches/{id}/commit` and `POST /api/v1/checks` take
`"skip_calculation_rules": true`, which verne's delta loader sends so that
values ArcGIS already calculated are kept. Step 3 is skipped. Defaults, the
schema check, constraint rules and topology rules still run. `commit` passes
`CalculationRules::Skip` or `CalculationRules::Run` into `commit_onto`, beside
its `CommitParents`, and
every other caller passes `Run`.

The flag is accepted only from a tool token, `token_use: "tool"`, whose
`scope` array includes `ptolemy:arcgis-delta`, a scope beside `ptolemy:read`
and `ptolemy:write` in `crates/ptolemy-api/src/auth.rs`. The token still
needs `ptolemy:write` and a write grant on the branch. Any other caller that
sets the flag, an admin role token or an API key included, is refused with
403. With auth off there is no verified caller, so the flag is refused
there too.

### Rule routes

`create_rule` and `update_rule` in `crates/ptolemy-api/src/domains.rs` take
`field_name`, `enabled` and `execution_order`, columns that exist and that no
route sets today, and the new columns. Both parse `expression` with
`ptolemy_arcade::parse` and answer 400 for a parse error, with line and
column, or for a name from `unsupported_functions`. `update_rule` parses
again when it sets `enabled` to true. Until stage 4, `$datastore` and
`$featureSet` count as unsupported. Constraint and validation rules require
`error_message`, as ArcGIS's Add Attribute Rule tool does. A validation rule
requires an empty `trigger_event`, and a calculation or constraint rule a
non-empty one. An enabled constraint rule then checks the stored features,
as under "Rule creation over stored features".

### Migration

`046_attribute_rule_options.sql`:

- Adds `subtype_codes INTEGER[]`, `triggering_fields TEXT[]`, `is_editable
  BOOLEAN NOT NULL DEFAULT TRUE`, `error_number INTEGER`, `severity INTEGER
  CHECK (severity BETWEEN 1 AND 5)` and `description TEXT` to
  `attribute_rules`, the properties ArcGIS's Add Attribute Rule tool sets.
- `UPDATE attribute_rules SET trigger_event = '' WHERE rule_type =
  'validation'`.
- `CHECK (rule_type IN ('calculation', 'constraint', 'validation'))`, and
  `CHECK ((rule_type = 'validation') = (trigger_event = ''))`.
- A check that `string_to_array(trigger_event, ',')` is contained in
  `ARRAY['insert', 'update', 'delete']` when `trigger_event` is not empty.
- `UNIQUE (dataset_id, name)`.
- `UPDATE attribute_rules SET enabled = FALSE`. No stored rule was ever
  evaluated, and their expressions were written for a different expression
  language, so each is enabled again through `PUT
  /api/v1/attribute-rules/{id}`, which parses it and checks the stored
  features.

### Parts

- [x] Lexer, parser, `Program::unsupported_functions` and
      `Program::feature_set_names`.
- [x] Interpreter and values.
- [x] Logical, Math, Text, Date, Array and Dictionary functions.
- [x] Feature functions over `domains` and `subtypes`.
- [x] Geometry functions through `Host`, in the dataset's native CRS.
- [x] Migration 047, and `native_srid` and `native_crs_wkt` on the dataset
      routes.
- [x] Return shapes in `rule_result.rs`.
- [x] `ArcadeHost` and steps 3 and 5 in `apply_operations`.
- [x] Constraint rules in `check_stored_features`.
- [x] `skip_calculation_rules` on commits and checks, and the
      `ptolemy:arcgis-delta` scope.
- [x] Rule route changes and migration 046, which also adds
      `rule_checks.skip_calculation_rules BOOLEAN NOT NULL DEFAULT FALSE`.
- [x] `docs/reference.md`: attribute rules, the subset and its left-out
      names, and the new scope under "Tool tokens and API keys".

### Tests

- [x] Parser and interpreter tests in `crates/ptolemy-arcade/tests/`, one
      file per family, with the semantic points above.
- [x] `proofs/arcade-parity/` runs one corpus of expressions through
      `ptolemy-arcade` and through `@arcgis/core`'s `esri/arcade` executor
      under Node, installed with pnpm, and compares the results. It covers
      the language and the non-data functions.
- [x] In `api_integration.rs`: a calculation rule sets a field on insert
      through branch commit and through `applyEdits`.
- [x] A calculation rule that writes `Area(Geometry($feature))` reruns on an
      update that carries only a geometry, and gives square metres for a
      dataset whose native CRS is EPSG:32632, once from `native_geometry`
      and once from a version stored in EPSG:4326 only.
- [x] `$originalFeature` is null on insert, and `$originalFeature?.name`
      reads null.
- [x] A constraint rule refuses with its `error_message` and with an
      `errorMessage` dictionary, on insert, update and delete triggers.
- [x] `is_editable`, `triggering_fields` and `subtype_codes`.
- [x] A calculation result that breaks a domain is refused by step 4.
- [x] Rule creation refuses a parse error and an unsupported function.
- [x] A constraint rule created or re-enabled over stored features that
      break it is refused, listing them.
- [x] `skip_calculation_rules` from a tool token with `ptolemy:arcgis-delta`
      keeps the sent value and still runs a constraint rule, on a commit and
      on a check. The same body from an admin token, from an API key and
      from a tool token without the scope answers 403.
- [x] A merge runs constraint rules on the merged operations.

## Stage 4: FeatureSet queries

### Datasets and branches

`$featureSet` is the feature's own dataset on the branch being committed.
`$datastore` is the datasets in the same project as the rule's dataset,
`datasets.project_id`, or the rule's dataset alone when it has no project.

`FeatureSetByName($datastore, title, fields, includeGeometry)` finds the
dataset by `datasets.source_catalog_id` when the title is a braced UUID,
and by `datasets.name` otherwise. ArcGIS writes the target class's
`GDB_Items` `UUID` there, as in `FeatureSetByName($datastore,
"{6B616E1A-1F14-44C6-A17D-0E8D88FF52F3}", ['*'])`. "Where the rules are" in
`verne/docs/rules-transfer-plan.md` documents where ArcGIS stores it, in a
file geodatabase and in a feature service. Rule text is stored as ArcGIS
stores it and is never rewritten to Ptolemy ids.

A query on the rule's own dataset reads the branch being committed plus the
commit's pending edits. A query on another dataset reads that dataset's
`main`, whatever branch the rule's dataset is committed on. Another dataset
with no `main` refuses the write, naming the dataset. An external dataset,
one with `datasets.external_table`, is read through
`ExternalSource::features_subquery` on the external pool, outside the
commit's transaction.

### Pending edits

FeatureSet SQL runs on the commit's transaction. `commit_onto` has already
moved `branches.head` to the new changeset and inserted the versions of the
earlier operations, so `branch_features_subquery` for the committed branch
returns the branch plus the commit's pending edits. The feature under
evaluation shows in its parent state, or not at all on insert, since its
version is inserted after its rules run. Reads of another dataset's `main`
see what is committed at the time of each statement and take no lock. In a
check-only run, they also see the run's own edits to that `main`, which sit
in the same transaction.

### From FeatureSet to SQL

A FeatureSet value is a `FeatureSetQuery`: dataset id, branch id, where
predicates, spatial filters, order terms, a limit, the field list and the
geometry flag. `Filter`, `FilterBySubtypeCode`, `OrderBy`, `Top` and the
spatial functions return a new query and run no SQL. SQL runs when the set
is read: `First`, `Count`, the statistics, `Distinct`, `for ... in` and
`for ... of`.

```sql
SELECT f.id, f.properties, ST_AsBinary(f.geometry) AS geometry
FROM <branch_features_subquery("$1")> f
WHERE <where predicates> AND ST_Intersects(f.geometry, ST_GeomFromWKB($2, 4326))
ORDER BY <order terms>
LIMIT $3
```

An Arcade geometry in a spatial filter is in the rule dataset's native CRS,
and is transformed to EPSG:4326 with projicio before it is bound as `$2`.
`Count` selects `count(*)`, and `Sum(fs, "field")` and the other statistics
select the aggregate over the field's column expression. `Filter` takes
SQL-92 and `OrderBy` takes an order clause, the grammars
`crates/ptolemy-api/src/arcgis/where_clause.rs` and `arcgis/order_by.rs`
already parse for the ArcGIS `where` and `orderByFields` parameters, binding
every value and field name as a parameter. Those two files, `arcgis/column.rs`
and the `Bind`, `Field` and `Kind` types they use move to
`crates/ptolemy-storage/src/esri_sql/`, so the facade and `ArcadeHost` use
one translator. The where parser gains `@name`, bound from the Arcade
variable of that name, as `Filter` documents with `'POPULATION >
@averageValue'`
([FeatureSet functions](https://developers.arcgis.com/arcade/function-reference/featureset_functions/)).
The statistics take a field name. An SQL expression in their place is
refused by name.

| Function | SQL |
|---|---|
| `Intersects(fs, g)` | `ST_Intersects(f.geometry, g)` |
| `Contains(g, fs)` | `ST_Contains(g, f.geometry)` |
| `Within(g, fs)` | `ST_Within(g, f.geometry)` |
| `Touches(fs, g)`, `Crosses(fs, g)`, `Overlaps(fs, g)` | `ST_Touches`, `ST_Crosses`, `ST_Overlaps` of `f.geometry` and `g` |
| `EnvelopeIntersects(fs, g)` | `f.geometry && g` |
| `FilterBySubtypeCode(fs, c)` | the subtype field equal to `c` |
| `Top(fs, n)` | `LIMIT n` |

`Intersects` and the other relations dispatch on their argument types, since
the same names also take two geometries and return a Boolean.

`FeatureSetByRelationshipName($feature, name, fields, includeGeometry)` finds
the `relationship_classes` row by `name` with the feature's dataset on either
side, and reads the other side's rows with the same key through
`KeyPath::related_keys` and `related_features_subquery` in `relationships.rs`,
which `GET /api/v1/features/{id}/related` uses too. The other side and the
mapping dataset are read like any other dataset, from their `main`.

Supported in this stage: FeatureSetByName, FeatureSetByRelationshipName,
Filter, FilterBySubtypeCode, OrderBy, Top, First, Count, Distinct, Sum, Min,
Max, Average, Mean, Stdev, Variance, Intersects, Contains, Within, Touches,
Crosses, Overlaps, EnvelopeIntersects, Expects, and the FeatureSet forms of
Schema, Domain, DomainName, DomainCode and Subtypes. Left out:
FeatureSetById, FeatureSetByAssociation, FeatureSetByRelationshipClass,
FeatureSetByPortalItem, FeatureSet, GetFeatureSet, GetFeatureSetInfo,
GroupBy, GdbVersion, GetUser and Attachments.

### Migration

`048_dataset_source_catalog_id.sql` adds `source_catalog_id UUID` to
`datasets`, with a unique index where it is not null. `CreateDatasetRequest`
in `routes.rs`, behind `POST /api/v1/datasets`, takes it as
`source_catalog_id`, the field verne's `NewDataset::source_catalog_id`
sends: the `GDB_Items` UUID of a geodatabase class, or the `catalogID` of a
service layer. `GET /api/v1/datasets/{id}` returns it.

### Parts

- [x] `esri_sql` moved out of the ArcGIS facade, with `@name` binding.
- [x] `FeatureSetQuery` and its SQL.
- [x] `$featureSet`, `$datastore`, lookup by catalogue id or name, and the
      other dataset's `main`.
- [x] Relationship reads.
- [x] Migration 048 and `source_catalog_id` on the dataset routes.
- [x] `docs/reference.md`: FeatureSet functions, which branch each reads,
      and `source_catalog_id`.

### Tests

In `api_integration.rs`:

- [x] A constraint rule `Count(Filter($featureSet, "asset_id = @id")) == 0`
      refuses a duplicate, and a value with a quote in it reads as one
      string.
- [x] A calculation rule reads a feature inserted earlier in the same commit.
- [x] A rule committed on `dev` of one dataset reads `main` of another, and
      does not see a feature that exists only on the other dataset's `dev`.
      Another dataset with no `main` refuses the write.
- [x] `FeatureSetByName` finds a dataset by `source_catalog_id` and by name.
- [x] A check over two datasets: a rule on the first reads an insert the same
      check makes to the second's `main`.
- [x] `Intersects(FeatureSetByName($datastore, "lines"), Geometry($feature))`
      gates a point insert.
- [x] A dataset outside the project is not found through `$datastore`.
- [x] An external dataset is read.
- [x] `FeatureSetByRelationshipName` reads related rows.
- [x] The existing ArcGIS `where` and `orderByFields` tests pass after the
      move.

## Stage 5: validation rules, batch calculation rules and the error store

Validation rule errors are the only error rows Ptolemy stores. Topology rules
and constraint rules refuse the write instead.

### Batch rules

`attribute_rules` gains `batch BOOLEAN NOT NULL DEFAULT FALSE`, ArcGIS's
`Batch` property, which verne sends on every rule it creates. The create and
update routes take it. A batch rule runs only on demand, through the
`validate` and `calculate` routes, never on an edit or a check, and has an
empty `trigger_event`. Validation rules are always batch rules and
constraint rules never are, as ArcGIS's Add Attribute Rule tool requires. A
calculation rule may be either.

`POST /api/v1/branches/{id}/calculate` with `{"rule_ids": [..],
"feature_ids": [..]}`, both optional, runs the enabled batch calculation
rules of the branch's dataset over the head's live features, or the listed
ones, with `$editcontext.editType` `NA`. Each feature whose computed values
differ from its stored ones becomes an update, and all of them go in one
commit through `commit_onto`, so every write check runs on it and a
violation refuses the whole commit. A rule that returns `errorMessage` for a
feature records an error row for it, as ArcGIS's batch calculation rules
create error features when the expression fails
([evaluate attribute rules](https://doc.esri.com/en/arcgis-pro/latest/help/data/geodatabases/overview/evaluate-attribute-rules.html)),
and that feature keeps its values. The route answers the changeset id, or
none when no value changed, and the counts. Write access on the branch.

### Error table

`049_attribute_rule_errors.sql` adds `batch` to `attribute_rules`, sets it
to true for validation rules, and replaces stage 3's `(rule_type =
'validation') = (trigger_event = '')` with `batch = (trigger_event = '')`,
`rule_type <> 'validation' OR batch` and `rule_type <> 'constraint' OR NOT
batch`. It creates the error table:

```sql
CREATE TABLE attribute_rule_errors (
    id UUID PRIMARY KEY,
    rule_id UUID NOT NULL REFERENCES attribute_rules(id) ON DELETE CASCADE,
    branch_id UUID NOT NULL REFERENCES branches(id) ON DELETE CASCADE,
    feature_id UUID NOT NULL,
    feature_version_id BIGINT NOT NULL REFERENCES feature_versions(id) ON DELETE CASCADE,
    message TEXT NOT NULL,
    error_number INTEGER,
    severity INTEGER,
    geometry geometry,
    is_exception BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (rule_id, branch_id, feature_id)
)
```

plus an index on `branch_id` and a GiST index on `geometry`. `geometry` is
the feature's geometry when the error was found, as Esri's error datasets
hold error features by shape. `error_number` and `severity` are copied from
the rule.

### Routes

In `crates/ptolemy-api/src/domains.rs`, beside the attribute rule routes:

- `POST /api/v1/branches/{id}/validate` with `{"rule_ids": [..],
  "feature_ids": [..]}`, both optional. It runs the enabled validation rules
  of the branch's dataset over the head's live features, or the listed ones,
  in one transaction, with `$editcontext.editType` `NA`. A feature that passes
  a rule has its row for that rule deleted. A failing one gets its row
  written with the live `feature_version_id`, keeping `is_exception`. It
  answers the counts of rules, features and errors. Write access on the
  branch.
- `GET /api/v1/branches/{id}/rule-errors?rule_id=&feature_id=&exceptions=`
  lists rows. Each has `current`, true when the feature's live version is
  still `feature_version_id`. Read access on the branch.
- `PATCH /api/v1/rule-errors/{id}` with `{"is_exception": bool}`, as ArcGIS's
  Mark as Exception sets `isException`.
- `DELETE /api/v1/rule-errors/{id}` and `DELETE
  /api/v1/branches/{id}/rule-errors?rule_id=` delete rows.

### Clearing

A validation run deletes the rows of features that now pass, exceptions
included. Validation and calculation runs delete their rules' rows for features
that were deleted from the branch. Commits leave rows alone, so an error on a
feature edited since reads `current: false` until the next run. Deleting a rule, a branch or a
compacted version deletes its rows by cascade. A merge does not carry rows
between branches. The two `DELETE` routes clear rows by hand.

### Parts

- [x] Migration 049.
- [x] The validate run and its upsert.
- [x] The `batch` column, and the calculate run and its commit.
- [x] The list, exception and delete routes.
- [x] `docs/reference.md`: validation and the error routes.

### Tests

In `api_integration.rs`:

- [x] A run records rows for failing features and none for passing ones.
- [x] A validation rule and a batch calculation rule never run on a commit
      or a check.
- [x] A batch calculation run writes changed values in one commit, commits
      nothing when no value changed, records an error row for a feature
      whose rule returns `errorMessage`, and is refused whole when a
      computed value breaks a domain.
- [x] A batch constraint rule and a non-batch validation rule are refused
      at creation.
- [x] A run after a fix deletes the row.
- [x] A commit leaves the row with `current: false`.
- [x] An exception survives a run where the feature still fails.
- [x] Both delete routes, and a rule delete cascading.
- [x] A reader lists errors and is refused `validate`.

`route_sweep.rs` reads the new routes off the router with no change.

## Verne

`verne/docs/rules-transfer-plan.md` carries ArcGIS attribute rules and
topology rules into Ptolemy. It relies on these parts of this plan:

- `attribute_rules.expression` holds the Arcade text as ArcGIS stores it,
  unchanged. Names in it resolve as ArcGIS writes them: fields through
  `$feature.<field>` without regard to case, `$feature.GlobalID`, and dataset
  references in `FeatureSetByName` through `datasets.source_catalog_id` or
  the dataset name.
- The create route takes `name`, `rule_type`, `trigger_event`, `field_name`,
  `expression`, `error_message`, `enabled`, `execution_order` and
  `subtype_codes`, and from stage 5 `batch`. Validation rules and batch
  calculation rules come with an empty `trigger_event`.
- Subtypes are created with `is_default` from the class's default subtype,
  and date columns map to the `date` field type.
- Datasets are created with `native_srid` or `native_crs_wkt` from the
  source class's spatial reference.
- `ptolemy-arcade` is a git dependency of `verne-core`, which runs
  `unsupported_functions` and `feature_set_names` at `verne inspect` and
  evaluates constraint rules over source rows. `DatasetWriteRules::check` in
  `ptolemy-core` runs the domain and subtype checks on the same rows, so
  verne's result matches a commit's.
- Topology rule bodies carry the rule, the covering dataset, the two subtype
  codes, the topology's `ClusterTolerance` as `tolerance`, and
  `tolerance_srid` or `tolerance_crs_wkt`.
- The full load sends each dataset's source features and its topology rules
  through the check-only route before any feature is written. A delta goes
  through the check-only route whole, with `skip_calculation_rules`, before
  its first batch is committed.
- Delta commits send `skip_calculation_rules` with a tool token that carries
  `ptolemy:arcgis-delta`. The full load does not, and creates attribute rules
  after every feature, so no calculation rule runs over loaded rows.
- Verne's loader creates domains before the schema, since
  `set_dataset_schema` refuses a domain name with no domain row. It sends
  subtype defaults as JSON of the field's type, where it sends the definition
  XML's text today.
