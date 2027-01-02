# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

## [0.7.0] - 2027-01-02

### Added

- 2027-01-02: a public page can start with the viewer's `outdoor` basemap.
- 2026-12-31: a project owner publishes the project's catalogue as a public page
  with `PUT /api/v1/projects/{id}/twin-page`. `GET /api/v1/twin-pages/{address}`
  answers without an account and leaves out datasets that are private or deleted.
  `ptolemy twin-page remove <address>` takes a page down. Migration 057 adds the
  table.
- 2026-12-31: `GET /api/v1/datasets/{id}/contents` counts the branches, versions,
  attachments and columns of a dataset, for its administrators.
- 2026-12-31: public pages accept entries of the kind `portal`, with the address
  rules of services.
- 2026-12-31: publishing a public page deletes the project's attachments with
  `"twin_page": true` in their metadata that the page does not name. Those uploaded
  less than ten minutes before the draft was saved are kept until the next publishing.
- 2026-12-31: public pages accept entries of the kind `file`, a GeoJSON, CSV or PDF
  attachment of the project. Everyone downloads it from
  `GET /api/v1/twin-pages/{address}/files/{file_id}` while the published page names it.
- 2026-12-31: public pages accept `stories`. Each step has a title, a text, a view and the
  catalogue entries that are on. Speaker notes of the draft are left out of the published copy.
- 2027-01-02: a WMTS entry of a public page can have `capabilities`, the address of the service's
  description and the name of the layer in it, with the address rules of services.
- 2027-01-02: an entry of a public page can have `click_text`, the Markdown text shown after a click
  on its layer.

## [0.6.0] - 2026-12-30

### Added

- 2026-12-28: a topology rule sent with a check takes `branch_id` and checks
  that stored branch without an edit or a lock, up to 100,000 features. Two
  checks run at once.

- 2026-12-28: `POST /api/v1/datasets/network` and `/datasets/roads` save a new
  private dataset with its network or roads in one request, all or nothing, up
  to 50,000 lines or 500 roads and 60 MB.
- 2026-12-28: `DELETE /api/v1/datasets/{id}` deletes a dataset with everything
  in it, up to 2,000,000 stored rows, for whoever administers it. A tool token
  is refused.

### Fixed

- 2026-12-28: a gap check of 50,000 areas takes 1.6 s, where it ran into the
  30 s limit. It also finds a gap beside a corner that lies on the side of its
  neighbour, when a whole branch is checked.
- 2026-12-28: a branch with a polygon that crosses itself can be checked, where
  the overlap check answered 500.
- 2026-12-28: only its creator can run or delete a check.
- 2026-12-28: `base_geometry` in the merge preview is the shape both sides
  started from, where it was the oldest version of the feature.
- 2026-12-28: finding rule errors on 100,000 features holds back commits for
  0.7 s in place of 4.5.

### Removed

- 2026-12-29: the routes under `/geoprocessing`, `/3d`, `/h3`, `/similarity`,
  `/topologies`, `/trajectories`, `/pointclouds`, `/rasters` and `/stac`, and all
  of `/analytics` but `coverage`. No client called them. Migration 056 drops the
  raster, point cloud and trajectory tables with their rows, and the `embedding`
  and `h3_index` columns.
- 2026-12-28: `/trace`, `/shortest-path`, `/astar`, `/isochrone`, `/tsp` and
  `/connectivity` under `/api/v1/networks/{id}`. ViewTopia and the chat compute
  these from the listed junctions and edges, and no route needs pgRouting.
- 2026-12-28: the single `POST` requests for a network, a junction and an edge.
  `POST /api/v1/datasets/network` saves them together.
- 2026-12-28: the unused table `conflicts`, by migration 055.
- 2026-12-27: `POST /api/v1/surveys/compare` is gone. Its cut and fill were both
  the difference of two mean elevations. tiletopia computes them from two
  surfaces, at `/v1/assets/{id}/earthworks`.

## [0.5.0] - 2026-12-24

### Added

- 2026-12-23: `POST /api/v1/commits` commits to several branches in one
  transaction, all or none. Each branch has an `expected_head`, and a branch with
  a newer commit answers 409.
- 2026-12-23: `POST /api/v1/branches/{id}/parcels/split` and `/parcels/merge`
  cut or join parcels in their native CRS and commit the result in one
  changeset, with `source_parcel_ids` recording the old parcels.

### Changed

- 2026-12-23: creating or changing an attribute rule needs read access to every
  dataset its expression can read with `FeatureSetByName` or
  `FeatureSetByRelationshipName`, else it answers 403.
- 2026-12-23: `/features/{id}/related` finds related features by comparing key
  fields, on the branch in `branch_id`, which is now required. Arcade uses the
  same code.
- 2026-12-23: a relationship class takes `origin_primary_key`, and a `mapping`
  dataset for many-to-many. Migration 054 drops `relationship_records` and its
  routes, and indexes feature properties.
- 2026-12-23: a relationship class with a dataset the caller cannot read is left
  out of the class list, and creating or deleting one needs write on all its
  datasets.
- 2026-12-23: a covering topology rule needs a write grant on both datasets,
  and a writer of either can delete it.
- 2026-12-23: a merge runs no attribute rules or subtype defaults on features
  the target already has.
- 2026-12-23: any edit of a calculated field that is not editable is refused,
  whichever fields trigger its rule. A merge accepts such a field from either
  side, and a conflict resolution cannot set it by hand.
- 2026-12-23: a subtype that a topology rule names cannot be deleted.
- 2026-12-23: a feature attachment upload takes a 32 MiB body, where the limit
  was 2 MB.

### Removed

- 2026-12-23: single sign-on, with `/auth/oidc/*` and the `PTOLEMY_OIDC_*`
  variables. The login had no `state` check and gave every user the editor role.
  Single sign-on is in tiletopia from v0.7.0.

### Fixed

- 2026-12-23: a geometry with collections nested more than 32 deep is refused.
  It aborted the process.
- 2026-12-23: an attribute rule can no longer stop the server. An expression
  that keeps more than 64 MiB of values, nests calls and expressions deeper
  than 1000 levels, or is written deeper than 100 levels is refused with an
  error that names the limit.
- 2026-12-23: planar Arcade functions given a unit convert from the unit of
  the CRS. `Area($feature, "acres")` in EPSG:2263 divided square feet by
  square metres per acre. Geographic CRSs are recognised from their
  definition, not their code.
- 2026-12-23: Arcade `Filter`, `OrderBy` and the spatial functions after `Top`
  read only the rows `Top` keeps.
- 2026-12-23: Arcade `Sort` no longer panics on NaN or mixed values,
  `Centroid` of an Array is the mean of its points, `DateAdd` rounds the days
  of a DateOnly down, area unit code 109402 is the acre, and `NaN` is a
  constant.
- 2026-12-23: a refusal no longer shows ids of a dataset the caller cannot
  read.
- 2026-12-23: CSV, GeoPackage and Shapefile imports keep whole numbers as
  integers.
- 2026-12-23: the gap left by a polygon that closes a ring is reported.
- 2026-12-23: a deadlock between schema changes and commits.

## [0.4.0] - 2026-12-22

### Added

- 2026-12-22: `ptolemy api-key create` and `ptolemy api-key list` print the
  key's user id, `apikey:<row id>`, which is the `user_id` a grant takes.
- 2026-12-22: **datasets can be published**. `POST /api/v1/datasets/{id}/listing`
  stores a version, the coverage in EPSG:4326 and the feature count of `main`,
  and `DELETE` removes them. Metadata takes a `license_url`. Migration 050 adds
  the columns.

### Changed

- 2026-12-22: **dataset names and `source_catalog_id` are unique per creator**, not
  across the instance. The 409 for a used one showed that someone else's private
  dataset exists. The ArcGIS service name goes to the oldest dataset with it, and
  `FeatureSetByName` refuses a name that two datasets of the project share.
  Migration 052 changes the constraints.
- 2026-12-22: **a new dataset is private** unless the request sends
  `"visibility": "public"`. It was public. `ptolemy dataset create` makes a
  private dataset too, grants `admin` on it to the user id in `--created-by`, and
  takes `--public`. Migration 051 changes the column default. Existing datasets
  keep their visibility.
- 2026-12-22: **vector tiles are sent as `private` with `Vary: Authorization`**, so
  a shared cache or a signed-out browser does not serve a private dataset's tile.
- 2026-12-22: **`/api/v1/catalog/search` returns published datasets only**, with
  licence, version, coverage and feature count in place of tags. Every word of
  `q` must match, where the whole phrase had to. It takes a `bbox`, sorts by
  name and returns 200 rows at most.

### Removed

- 2026-12-22: `POST /api/v1/parcels/split` and `/parcels/merge`. They answered the
  input geometry with a `split_queued` or `merge_queued` status and changed
  nothing. `/branches/{id}/geoprocessing/split` and `/merge` compute the geometry.

### Fixed

- 2026-12-22: a uuid in a query string answered 404 only when it was the id of
  private content, so the answer showed that the id exists. Only `dataset_id`,
  `branch_id`, `branch` and `since_changeset` are checked now, and each answers 404
  for an unknown id too.
- 2026-12-22: an id in a path answers the same 404 when it is unknown and when it is
  private. An unknown one answered 200 with an empty list on many routes, and other
  404s had their own message. A delete of an unknown id is a 404, it was a 204.
  Migration 053 indexes relationship records by feature id.
- 2026-12-22: `/branches/{id}/analytics/union` of a branch with no features answers a
  null geometry. The request crashed.
- 2026-12-22: publishing sorts a bounding box per feature version instead of the
  whole geometry. 2 million polygons took 0.9 s, down from 3 s or more.
- 2026-12-22: `scripts/re-setup.sh` sends requests the API accepts and takes a token
  in `PTOLEMY_TOKEN`.
- 2026-12-22: the metadata and tag routes answer 404 for an unknown dataset id,
  as they do for a private one. Reads answered 200.

## [0.3.0] - 2026-12-22

### Added

- 2026-12-20: **calculation and constraint attribute rules run on every write**.
  Rule expressions are Arcade, run by the new `ptolemy-arcade` crate, with
  geometry functions in PostGIS. A calculation rule writes a field or the
  geometry, and a constraint rule refuses the write with 422. Rules take
  `subtype_codes`, `triggering_fields`, `is_editable`, `error_number`,
  `severity` and `description`. Creating a rule refuses an expression that does
  not parse or uses a name outside the subset with 400, and an enabled
  constraint rule that stored features break with 409. Datasets take a native
  CRS, `native_srid` or `native_crs_wkt`, which rules compute in. A tool token
  with the `ptolemy:arcgis-delta` scope can send `skip_calculation_rules` on a
  commit or a check. Migration 046 disables every stored rule, so each has to
  be enabled again, and refuses to run over duplicate rule names or an unknown
  `rule_type` or `trigger_event`. Migration 047 adds the native CRS columns.
- 2026-12-20: **topology rules**. `/api/v1/datasets/{id}/topology-rules` stores
  seven rules: polygons must not overlap or have gaps, polygons must be covered
  by one feature or by the union of another dataset, lines must not cross
  themselves or dangle, and line ends must be covered by points of another
  dataset. Each rule has a tolerance in its own CRS. Every write is checked
  against them and refused with 422, and creating a rule over features that
  break it answers 409. `/api/v1/checks/{id}/topology-rules` checks unstored
  rules. Migration 045 creates `topology_rules`.
- 2026-12-20: **every write is checked against the dataset's rules**. Branch
  commit, batch commit, merge, conflict resolution, imports, sync push, the QGIS
  writes, ArcGIS `applyEdits`, repair, incidents and the CLI check the schema,
  `geometry_rules`, the dataset's `geometry_type`, coded-value and range domains,
  and subtypes. One broken rule refuses the whole write with 422. Domains take a
  `date` range, fields take a `date` type, and a dataset's default subtype fills
  in an insert that leaves the subtype out. Setting a schema or creating a
  subtype that stored features break answers 409. `/api/v1/checks` runs edits
  through every check without writing them. The quality report lists features
  that break the rules. Migration 043 refuses to run over domains and subtypes
  that break the new constraints, and names the dataset.

### Changed

- 2026-12-22: **jsonwebtoken is 12** everywhere, so the binary has one version.
- 2026-12-22: **the aarch64 cross build no longer installs `libssl-dev`**, and
  the Dockerfile no longer lists `libssl3`. The `ptolemy` binary has no OpenSSL
  dependency. `curl` still brings `libssl3` into the image.
- 2026-12-22: **serde_with is 3.21.0**, which fixes GHSA-7gcf-g7xr-8hxj.
- 2026-12-22: **reqwest is 0.13**. Webhooks and OIDC calls use rustls with the
  system root certificates, where they used OpenSSL.
- 2026-12-20: **creating a dataset needs a `geometry_type`**. A missing one
  answers 422 and an unknown one answers 400, where both used to make a `point`
  dataset. The CLI's `dataset create --geometry-type` is required too. Datasets
  that were created as `point` and hold other geometries refuse edits with 422.

### Removed

- 2026-12-17: **routes that did nothing**. The replication feed was always empty.
  A schema migration was logged and never applied. The contour route always
  answered 501. QGIS `lock` and `unlock` answered `success: true` and locked
  nothing, and the QGIS conflict routes always answered an empty list. Migration 042
  drops `change_feed`, `replication_peers` and `dataset_schema_migrations`.

### Fixed

- 2026-12-22: the server refuses to start when `PLATFORM_JWT_SECRET` is only
  whitespace. 32 or more spaces were accepted, and then every token got 401.
- 2026-12-22: **the error rows of a deleted feature are deleted by the next
  run**. Validate and calculate runs left them on the branch for good.
- 2026-12-22: **the standalone Compose files start the server**. Their `command`
  repeated the image's `ptolemy` entrypoint and put `--database-url` after
  `serve`, where it is not accepted. Both now use the image's default command
  and `DATABASE_URL`.
- 2026-12-22: **pages of an external dataset are fast again**. `features/filter`,
  OGC items and the exports read every row of the table and converted each
  geometry to JSON for nothing. They now go in the order of the id column and
  stop when the page is full. An id column of a type Postgres cannot sort, such
  as `json`, is refused at registration. `serve` turns off Postgres JIT
  compilation, which added about 200 ms to every OGC items request with a `bbox`.
- 2026-12-17: **analysis of an external dataset no longer answers zero**.
  Analytics, geoprocessing, the quality report and the QGIS pull read the
  external table. `features/at`, repair and the similarity routes answer 409.
- 2026-12-17: **a QGIS pull returns every feature**. It stopped at 5,000 and the
  next pull said the client was up to date. The `limit` parameter is gone.
- 2026-12-17: **circles are round away from the equator**. The evacuation zone and
  the tower coverage circle were half as wide as they should be at 60 degrees
  north.
- 2026-12-17: **`/comps/search` returns the nearest sales in the radius**. It
  missed sales to the east and west, took an unordered sample, and measured from
  the `lng` and `lat` properties, or from 0,0 when they were missing.
- 2026-12-17: **`/surveys/compare` reports a volume**. `net_volume_m3` was the
  elevation difference times the number of points. It is now times the area the
  two polygons share. A survey without `mean_elevation` counted as 0 m, and that
  and surveys with no area in common now answer 400.
- 2026-12-17: **nearest neighbours are ordered by metres**. They were ordered by
  degrees, so a feature to the north came before a closer one to the east.
- 2026-12-17: **linear reference measures follow metres**. They were spaced by
  degrees, so events on a route with a corner were placed at the wrong spot.
  A route that is not a LineString longer than 0 m answers 409.
- 2026-12-17: **anomaly detection flags only outliers**. It compared a distance with
  three standard deviations and left out the mean, so two features were always
  both flagged.
- 2026-12-17: **`auto_merge` keeps the edits of both sides**. It kept the target's old
  value of a property only the source had changed, and undid a geometry change made
  on the target. A property both sides changed keeps the target's value. An unknown
  strategy was taken as `ours` and a custom geometry that is not hex was dropped.
  Both are now refused.
- 2026-12-17: **ArcGIS attachment writes check the branch permission**. A user with
  write on the dataset but not on `main` could add, replace and delete attachments
  there. A user with write on `main` alone now can, as on the native route.
- 2026-12-17: **CSV import reads quoted fields**. A comma inside quotes shifted
  the row, so `1,"1,234",-79,43` was stored at longitude 234. `NaN` became 0
  and `00123` became 123. Text that does not print back the same as a number
  stays text, and a row with more columns than the header is skipped and
  reported.
- 2026-12-17: **an exported CSV imports back**. The import stored the
  `properties` JSON cut at its first comma. The export has a new last column,
  `geometry_wkb_hex`, filled where longitude and latitude are only the centroid,
  so lines and polygons return whole. A feature with no geometry has blank
  coordinates instead of `0,0`. The import skips and reports such a row.
- 2026-12-17: **`/ogc/collections/{id}/items` pages in feature id order**. Pages
  had no order, so a client could miss a feature or get it twice. `bbox` now
  keeps features that intersect the box, where it kept any feature whose
  envelope overlapped it.
- 2026-12-17: **lettre 0.11.26, which sends invitations, fixes
  SMTP command and header injection through line breaks**.
- 2026-12-17: **the CLI no longer writes geometries as `POINT(0 0)`**.
  `import`, `commit --geojson`, `export` and `features` did that to every
  multi-part geometry and geometry collection, and a shapefile line kept only
  its first part. All types now go through. Shapefile polygons with several
  parts become a MultiPolygon, where the other parts used to become holes.
  Features with no geometry are skipped and counted. A GeoPackage layer that
  is not in EPSG:4326 is refused, since its coordinates were stored as degrees.
- 2026-12-17: **a merge no longer overwrites a commit that lands while it
  runs**. Merge, conflict resolve, QGIS push, sync push with a
  `base_changeset`, ArcGIS `applyEdits` with updates and geometry repair now
  answer `409` when the branch got a newer commit after they read it.
- 2026-12-17: **compacting a branch keeps the versions its forks read**. It
  deleted every version past the kept count, so features disappeared from
  branches forked earlier. Versions a fork or a merge reads now stay.
- 2026-12-17: **a feature inserted and then edited on a branch can be merged**.
  The diff listed it as an update and the merge answered `500`. The diff now
  lists an insert. Updating a feature the branch does not have answers `404`
  instead of `500`.
- 2026-12-17: **`fork_from_branch` must be a branch of the same dataset**. It
  took any branch id, so a caller could copy a dataset they cannot read.
  Another dataset's branch now answers `404`.
- 2026-12-17: **dataset tiles draw `main` only**. `/datasets/{id}/tiles` drew every
  branch, so a fork doubled each feature and showed unmerged edits. `WorldCRS84Quad`
  was advertised and returned Web Mercator tiles. It now answers 400.
- 2026-12-17: **OGC items report how many features match**. `numberMatched` was the
  page size, so a client stopped after one page. Each page has a `next` link.
  `datetime` was ignored and now filters on valid time. A `bbox` that crosses the
  antimeridian returned the features outside it, and one with a bad number was
  accepted. The conformance page no longer claims OpenAPI.
- 2026-12-17: **`features/filter` pages in feature id order**. Pages had no order, so
  a feature could be missed or repeated.
- 2026-12-17: **a commit is always newer than its parent**. Two commits at the same
  moment could leave the older value of a feature showing after a 201.
- 2026-12-17: **`features/at` on a fork includes what it inherited**. It returned
  nothing for a time before the fork's first commit.
- 2026-12-17: **a feature id belongs to one dataset**. Reusing the id of a public
  feature in a private dataset made the public feature answer 404. Inserting or
  deleting an id that another dataset has now answers 409.
- 2026-12-17: **network traces follow `direction`**. `upstream` also returned
  downstream, and so did a typo, which is now refused. A network with loops ran
  into the statement timeout, and an edge with no junction at one end crashed
  the request.
- 2026-12-17: **sensor, survey, milestone, tower and incident lists filter before the
  limit**. They read the first rows of the branch and filtered those, so matches
  were missing. `/fields/ndvi` and `/surveys/compare` find a feature past the
  first 10,000, and `/surveys/compare` answers 400 for one that is not there.
- 2026-12-17: **GeoJSON import refuses another `crs`**. A file in EPSG:3857 was stored
  with its metres as degrees, by the API and by `ptolemy import`.
- 2026-12-17: **`/metrics` labels a request with its route**. Every tile address and
  unknown path added a counter that was never removed, so memory kept growing.
- 2026-12-17: **`ptolemy restore` loads a plain SQL backup**. It sent the file to the
  server as one query, which fails on the data blocks `pg_dump` writes. It now
  runs `psql`. `--clean` with a plain SQL backup was ignored and is refused.
- 2026-11-04: **webhooks refuse private addresses**. A subscription could name
  any http or https url, so the delivery worker posted to loopback, private and
  cloud metadata addresses and followed redirects. `POST
  /api/v1/datasets/{id}/webhooks` now answers `400` for a host that resolves to
  a non-public address, and each delivery attempt resolves the host again and
  connects to a public address it found. A subscription stored earlier with a
  private address fails its attempts and sends nothing. A receiver on a local
  network needs `PTOLEMY_WEBHOOK_ALLOW_PRIVATE_HOSTS=true`. Delivery no longer
  follows redirects or uses `HTTP_PROXY`. A non-url subscription's refusal text
  is now `webhook url is not a url`.
- 2026-11-04: **tokens are checked by `platform-auth`**. A token carrying
  `geolang_use` or `agora_use`, a token whose `name` is not a string, a token
  with a non-string `aud`, a token whose `token_use` is null, which used to be a
  platform token, or a platform token with an empty `sub`, is no longer accepted
  as a caller. With no `token_use` claim, a public route treats it as anonymous,
  and a `token_use` set to null counts as having the claim. Any other request
  answers `401`, or HTTP `200` with `error.code` `498` in the body under
  `/arcgis/rest/services`.
- 2026-11-04: **the docs said project roles do not reach Agora documents**.
  Agora applies them to a document linked to a project.
- 2026-10-19: **dataset, branch and changeset timestamps are RFC 3339
  strings**. `Dataset`, `Branch` and `Changeset` serialized `created_at` as a
  number array, so a client calling `new Date()` on it got Invalid Date. The
  dataset, branch, commit and history responses now carry an RFC 3339 string.
- 2026-10-04: **registering an external dataset needs role `admin`, and
  external datasets never run on the primary pool**. Any editor could register
  a relation, and with `PTOLEMY_EXTERNAL_DATABASE_URL` unset the probe and
  every read ran on the primary pool, so Ptolemy's own tables and other
  tenants' rows were readable through the features API. An editor now gets
  `403`. With the variable unset, registration answers `400` and an external
  read `409`, both naming the variable. The H3 hexagon routes and the 3D
  routes read an external dataset on the primary pool even with the variable
  set, and now use the external one.
- 2026-10-01: **creating a dataset under a taken name answers `409`, and
  review timestamps are RFC 3339 strings**. A duplicate name answered `500`
  from `POST /api/v1/datasets`, ordinary or external, and failed the CLI with
  a raw database error. It is now `409` with the name in the message. Merge
  requests and review comments serialized `created_at` and `updated_at` as
  number arrays, so the `/review` page showed "Created Invalid Date".
- 2026-09-24: **geoprocessing routes bind request values instead of splicing
  them into SQL**. A voronoi `envelope` holding a single quote ended the SQL
  literal it was pasted into. Voronoi, dissolve, contour and convex hull now
  pass their request values as parameters, and a convex hull with an empty
  `feature_ids` answers a null geometry instead of a 500.
- 2026-09-24: **`serve` applies `PTOLEMY_STATEMENT_TIMEOUT_SECONDS` to the
  `PTOLEMY_EXTERNAL_DATABASE_URL` pool too**, so an external dataset export
  cannot hold that connection past it either.
- 2026-09-24: **exports and OGC items return at most 10,000 features, and
  `serve` cancels a statement after 30 s**. The GeoJSON, CSV and FlatGeobuf
  exports and `/ogc/collections/{id}/items` took any `limit` and loaded every
  row into memory, and nothing bounded how long a query held one of the ten
  pool connections. The four routes clamp `limit` to 1 to 10,000 like
  `/branches/{id}/features`. `serve` sets `statement_timeout` on its pool
  connections from `PTOLEMY_STATEMENT_TIMEOUT_SECONDS`, default 30, `0` for
  none. Startup migrations and the other CLI commands run without it.
- 2026-09-24: **the `/ws/rooms` relay refuses a message over 64 KiB**. It
  took messages up to tungstenite's 64 MiB default and relayed each one to
  every peer in the room. A larger message now reaches nobody and closes the
  sender's socket.
- 2026-09-24: **a project attachment upload checks the project role before it
  reads the body**. A caller who was not a project editor had the JSON body,
  up to 32 MiB, parsed before the refusal. The refusal, `404` for a
  non-member and `403` for a viewer, now comes first.
- 2026-09-24: **a percent-encoded id no longer skips the private dataset
  check**. The read and write gates looked for ids in the raw path and query,
  while the handlers decode them, so writing a private branch or dataset id as
  `%30%31...` served its content to anyone. Both gates now decode path segments
  and query values the same way axum's `Path` and `Query` extractors do.
- 2026-09-23: **the `/review` and `/conflicts` pages show API strings as
  text**. Dataset and branch names, feature property keys and values, and the
  other API fields they put into `innerHTML` went in unescaped, so a value like
  `<img src=x onerror=alert(1)>` ran script on a page holding the bearer token.
  Each page escapes them through one `escapeHtml` helper, and the review list
  passes its id through a `data-review-id` attribute instead of inline script.
- 2026-09-23: **the `/review` map panel draws the diff**. The page decodes the
  WKB the review diff already returns and draws inserts in green and updates in
  blue, then fits the map to them. Deletes carry no geometry and stay in the
  text list only.
- 2026-09-23: **the `/review` and `/conflicts` pages work with auth on**. Each
  has a token field in its header, kept in `sessionStorage` for the tab, and
  every request the page makes sends it as `Authorization: Bearer`. The review
  page's approve and close buttons called `fetch` directly and never reported a
  failure. They go through the same helper now, and a failed request shows its
  error.
- 2026-09-23: **`POST /branches/{id}/repair` reports how many features it
  fixed**. `features_fixed` was 1 whenever any geometry was repaired.
- 2026-09-23: **`/branches/{id}/analytics/buffer` buffers the feature as it
  stands on that branch**. It ignored the branch and took the newest version
  of the feature from any branch, deleted or not. A feature deleted on the
  branch, or with no geometry, is now a 404.
- 2026-09-23: **the Helm chart starts a working pod**. It pulls
  `ghcr.io/geolang/ptolemy:v0.2.1` and reads `DATABASE_URL` and
  `PLATFORM_JWT_SECRET` from Secrets named by `externalDatabase.existingSecret`
  and `auth.existingSecret`, both required. The `postgresql` values that
  pointed at a database nothing created are gone.
- 2026-09-22: **a database created by v0.1.0 upgrades in place**. v0.1.0
  replayed the migration files on every start and wrote no `_sqlx_migrations`
  ledger, so a later image started at migration 1 and failed on
  `relation "datasets" already exists` before it could serve. `migrate` now
  stamps migrations 1 to 18 as applied when the tables exist and the ledger
  does not, then runs the rest. Covered by a storage integration test that
  applies the v0.1.0 files raw and upgrades.
- 2026-09-20: **a bulk GeoJSON or CSV import is no longer cut off at 2 MB**.
  The two import routes took axum's default body limit, so a request near the
  documented 50,000-feature cap was refused as too large before it was read.
  They now take a 64 MiB body.
- 2026-09-16: **the public docs say what the code does**. `docs/comparison.html`
  claimed pessimistic feature locking, shapefile export, evaluated symbology
  filter expressions, a full CQL2 parser, OIDC against Auth0, sub-millisecond
  startup, pg_partman among the extensions it leverages, and 48 rows in a table
  that holds 55. Every capability that needs pgRouting, SFCGAL, h3-pg,
  pointcloud or MobilityDB was marked full support with no mention that those
  routes answer `501` until the extension is installed, which no image here
  does; those rows now say so, in `docs/index.html` as well. Also gone:
  "Dijkstra shortest path via recursive CTE", which calls `pgr_dijkstra` (the
  recursive CTE walks a trace), a batch reprojection route that does not exist,
  raster zoom-level pyramids nothing builds, and relationship cardinality
  presented as enforced when it is a stored column. The README's merge
  description said "same feature different attributes" merges, without saying a
  geometry or validity change on either side makes it a conflict.
  `docs/kart-rust-plan.md` now opens by saying none of it is built and that it
  designs a separate tool.

- 2026-09-16: **the aarch64 release binary builds again**. `cross build
  --release -p ptolemy-cli --target aarch64-unknown-linux-gnu` stopped in
  `openssl-sys` with "Could not find directory of OpenSSL installation", because
  the stock cross image carries libssl for the host only. A `Cross.toml`
  pre-build hook now adds the arm64 dpkg architecture and installs
  `libssl-dev:arm64` into the image before the build. The image already points
  pkg-config at `/usr/lib/aarch64-linux-gnu/pkgconfig/` and sets
  `PKG_CONFIG_ALLOW_CROSS=1`, so nothing else changes.

### Added

- 2026-12-17: **project state writes can name the version they replace**. `PUT
  /api/v1/projects/{id}/state/{key}?expected_updated_at=` answers `409` when the
  key has changed since that `updated_at`, and `none` expects a key nobody has
  set. Without it the last write still wins.
- 2026-09-23: **per-user quotas, each off when unset**. Attachment megabytes
  and attachment count per user, workspaces and projects per user,
  invitations per user, members per workspace and per project, and state keys
  per project, through the `PTOLEMY_MAX_*` variables in the README. Before
  this a signed-in viewer could create workspaces and projects without end and
  upload 32 MiB project attachments without end. Each check runs in the insert's
  own transaction under a per-user advisory lock, and a refusal is a `403`
  naming the limit. Migration 041 indexes the creator columns the checks count
  on.
- 2026-08-30: **dataset attach and detach close six review findings**. Detaching
  now takes either half of what attaching took, an `admin` grant on the dataset
  or `editor` on the project it is leaving, so a dataset admin outside the
  project can revoke the access their own attach handed out. Attaching takes an
  optional `expected_project_id` and answers `409` when the dataset moved since
  the caller read it. The store refuses an external dataset outright, which holds
  with `PTOLEMY_AUTH_DISABLED=true` where both role checks pass by definition.
  Re-attaching to the project a dataset is already in keeps its visibility
  instead of re-hiding a published dataset. `PUT` and `DELETE
  /api/v1/datasets/{id}/project` refuse a tool token, the refusal every
  `/api/v1/projects` route already gave one. Moving a dataset between projects
  still asks nothing of the project it leaves, now written down in the README
  and on the handler.
- 2026-08-30: **an undeclared request key is refused**. 136 request structs
  across `ptolemy-api` carry `#[serde(deny_unknown_fields)]`, so a body or query
  string naming a field the route does not have answers `422` (JSON body) or
  `400` (query string) with the key named, instead of parsing and silently
  dropping the value. That covers the operations nested inside a commit, a sync
  push and a WFS transaction, each an internally tagged enum where the variant's
  own fields are checked too. Four surfaces are left as they were, because a
  caller outside this codebase decides what they send: the OIDC callback,
  `/api/v1/ogc/collections/{id}/items`, `/api/v1/stac/search`, and the
  replication feed and peer routes.
- 2026-08-25: **coverage analytics**. `GET
  /api/v1/branches/{id}/analytics/coverage?distance=<meters>` buffers every live
  feature on the branch by `distance` in geography, unions the buffers and
  reports the union's geometry and its area in square meters, so ground two
  features both reach is counted once. It is the number a scenario comparison
  shows per side. `distance` is required, over 0 and at most 100000 meters, and
  anything else is a 400 naming the bound. A branch with no live features
  answers a count of 0, a null geometry and an area of 0.
- 2026-08-24: **the delivery worker retires what it is finished with**. Every
  commit writes an event row and one delivery row per subscription, and event
  pruning went with the job scheduler, so both tables grew for as long as an
  instance ran. Once an hour the worker deletes settled deliveries older than
  `PTOLEMY_EVENTS_RETENTION_DAYS` (default 30, `0` keeps everything) and then the
  events no undelivered delivery still refers to. Settled means delivered, or a
  dead letter out of attempts, dated by the last attempt that gave up; a delivery
  still in the retry ladder is never touched and neither is its event, which the
  cascade on `webhook_deliveries.event_id` would otherwise take with it.
  Deliveries are swept before events so a dead letter stops pinning one in the
  same pass. Each delete is `LIMIT`-batched, 1000 rows a statement and at most 50
  statements a table per sweep, so no sweep holds a long transaction and a
  backlog drains over successive hours rather than in one run.

### Removed

- 2026-10-19: **ptolemy serves no websocket any more**. The relay at
  `/ws/rooms/{room_id}` is gone (`crates/ptolemy-api/src/room_relay.rs`, last
  sha `d9be941`), and nothing in the platform connected to it. It was the last
  route under `/ws/`, so the `Sec-WebSocket-Protocol: bearer, <jwt>` credential
  and the `/ws/` rules in the access checks went with it, along with axum's
  `ws` feature and the `tokio-tungstenite` dev dependency.
- 2026-09-23: **`POST /api/v1/attribute-rules/{id}/validate` is gone**
  (`crates/ptolemy-api/src/domains.rs`, last sha `a613eb6`). It answered
  `valid: true` for any non-empty expression. The rule types are named only in a
  schema comment and there is no expression language to check against.
- 2026-09-23: **`POST /api/v1/topologies/{name}/simplify` is gone**
  (`crates/ptolemy-api/src/topology.rs`, last sha `a613eb6`). It built a
  TopoGeometry from the first edge of face 1 on a hard-coded layer id 1, ran
  `topology.ST_Simplify` on it, discarded the result and answered
  `{"status": "simplified"}`. Nothing in the topology changed.
- 2026-09-02: **the OpenTelemetry setup helper is gone**. `ptolemy_api::telemetry`
  offered `init_telemetry`, `TelemetryConfig` and `OtlpProtocol`, and nothing
  called any of them: the CLI sets up logging with
  `tracing_subscriber::fmt::init()` itself, and the helper never exported a span
  either, it only logged that an endpoint was configured. The four
  `opentelemetry` workspace dependency entries went with it, no crate had
  declared them.
- 2026-08-24: **the Esri-style topology rule engine is gone** (migration 039
  drops `topology_rules`). 31 rule variants nothing matched on, stored rules
  nothing read back, and a validator that queried `branch_id` and
  `is_deleted` on `feature_versions`, which has neither, so it errored on
  every call. The topology-aware merge route went with it as the validator's
  only caller. PostGIS Topology under `/api/v1/topologies` is untouched.
  Commit-time topology rules are recorded under Wait for demand in the
  platform backlog.
- 2026-08-24: **five subsystems that were advertised and had no callers are
  gone**. The SSE stream `GET /api/v1/events/stream`, the branch event socket
  `GET /ws/branches/{id}` with its event bus, the background job scheduler, the
  rate-limit middleware, and feature locking (`GET`/`POST
  /api/v1/branches/{id}/locks` and `DELETE
  /api/v1/branches/{bid}/locks/{fid}`, with `check_locks`). None of them was
  reachable from anything: nothing published to either socket, the scheduler was
  never started, the middleware was never layered onto the router, and commit
  never queried a lock, so a lock stopped nobody. Use branches and the merge
  conflict flow for concurrent editing, and a proxy for rate limiting. The
  collaboration relay at `/ws/rooms/{room_id}` is untouched.

  The rate limiter would not have worked as written: it keyed a fixed window on
  `X-Forwarded-For` and fell back to `127.0.0.1`, so every direct caller shared
  one bucket and any caller could pick their own by setting the header.

  Migration `006_locks.sql` is shipped and cannot be un-run, so `feature_locks`
  is left behind as an orphaned table. Nothing reads or writes it. Drop it by
  hand if you want the space. The other four subsystems had no tables of their
  own: the job scheduler pruned `events` and `feature_locks`, and the delivery
  worker's retention sweep above took over pruning `events`.

### Changed

- 2026-12-01: **building ptolemy needs Rust 1.94**, up from 1.88, the version
  sqlx 0.9 requires. GeoPackage files are read and written with SQLite 3.54,
  which fixes RUSTSEC-2026-0459.
- 2026-11-04: **the release workflow calls `rust-release.yml` in
  `GeoLang/.github`**. The `ptolemy-<target>.tar.gz` archives are unchanged.
- 2026-11-03: **the webhook delivery worker backs off when the queue is
  quiet**. After 10 minutes with nothing to send it polls every 30 minutes
  instead of every 5 seconds, and any delivery returns it to 5 seconds. The
  pool now keeps no idle connection: `PTOLEMY_DB_MIN_CONNECTIONS` defaults to 0
  and an idle connection closes after 60 seconds, so Aurora can pause.
- 2026-09-22: **the JWT secret is `PLATFORM_JWT_SECRET`**, the name agora,
  sibyl, geodukt and the geolang API already read. `PTOLEMY_JWT_SECRET` is no
  longer read. The platform compose and the hosted task definition pass the
  new name.
- 2026-09-22: **`schema_migrations` is now `dataset_schema_migrations`**
  (migration 040). The table holds the schema changes applied to one dataset
  and shared its name with the conventional migration ledger, which is
  `_sqlx_migrations` here.
- 2026-08-31: **dataset listings skip the project-role subquery on datasets
  with no project**, halving listing time at 5000 datasets (150 ms to 73 ms
  median). `idx_datasets_project` stays: no listing uses it, but the
  `ON DELETE SET NULL` action on `datasets.project_id` scans it on project
  delete.
- 2026-08-25: **jsonwebtoken 9 to 11 on the `aws_lc_rs` backend**, a crate the
  lockfile already resolved. Only HS256 `encode`, `decode`, `from_secret` and
  `Validation::default()` are used, and 11 keeps `validate_aud` on by default,
  so a token carrying `aud` is still refused.
- 2026-08-23: **an invitation can be mailed**. With `SMTP_URL`, `SMTP_FROM` and
  `PUBLIC_BASE_URL` set, the create-invitation body takes an optional `email`
  and the link goes to that address over SMTP, on the request path so a mistyped
  relay fails the request that used it. The reply carries
  `email: {"status": "sent"}` or `{"status": "failed", "error": ...}` beside the
  token, and a refused message still leaves a link to copy. With any of the
  three unset an `email` in the body answers 400 rather than dropping it, and
  the new `GET /api/v1/capabilities` answers `{"email_configured": false}` so a
  client hides the field.

- 2026-08-23: **a project carries the state its members share**. New
  `project_state(project_id, key, value jsonb, updated_at, updated_by)` behind
  `GET` and `PUT /api/v1/projects/{id}/state/{key}`: a viewer reads, an editor
  writes, an unset key answers 404, and a value over 5 MB answers 413. The reply
  is `{value, updated_at, updated_by}`, so a client can tell whose write it is
  looking at. The value is opaque to the server. ViewTopia keeps its map
  snapshot under `map` and its dashboards under `dashboards`.

- 2026-08-23: **an attachment may belong to a project**. The
  `attachments_one_owner` CHECK takes `project_id` as a third owner beside a
  feature on a branch and a dataset, reached through
  `GET`/`POST /api/v1/projects/{id}/attachments` and
  `GET`/`DELETE /api/v1/projects/{id}/attachments/{attachment_id}`, an editor
  for the writes and a viewer for the reads. These carry the overlay bitmaps a
  project's map names. A project attachment has no dataset for the per-dataset
  visibility layer or the write ladder to weigh, so `/attachments/{id}` refuses
  one: the project routes and their role check are the only way to it.

- 2026-08-23: **`GET /branches/{id}/features/{feature_id}`** returns one live
  feature, geometry as hex WKB beside its properties, and 404 for a feature that
  is not live on the branch. A client merging an edit before it commits needs
  both halves of the branch head for one feature; `/branches/{id}/features` is a
  paginated list and `/features/{feature_id}/native` carries only the
  pre-reprojection geometry.

- 2026-08-23: **vector tiles simplify to the zoom they are drawn at**. Both MVT
  paths, `/branches/{id}/tiles/{z}/{x}/{y}` and the OGC
  `/datasets/{id}/tiles/{tms}/{z}/{x}/{y}`, now run `ST_Simplify` at half a tile
  unit before `ST_AsMVTGeom`, which transforms and clips but never drops a
  vertex. A kilometre of line zigzagging fifty metres either side went from 1101
  bytes to the size of the straight line it reads as at zoom 5, and keeps every
  vertex at zoom 14. Features whose geometry falls outside the tile no longer
  ride along with a null geometry.

- 2026-08-21: `docs/index.html` and `docs/comparison.html` drop
  multi-tenancy (gone in migration 028), the 32 topology-rule Esri set,
  lock-on-commit, webhook delivery, audit writes, rate limiting, and the
  42/48 full-parity score.
- 2026-08-15: docs drop "∞ features" and the gRPC feature-API claim.
  Telemetry can still export OTLP over gRPC. The public API is REST,
  WebSocket and SSE.
- 2026-08-15: disjoint attribute edits on the same feature auto-merge. Two
  edits of the same key, or both sides moving geometry, still conflict. OGC
  API Features is described as Part 1 only. The v0.7 "QGIS plugin" line is
  HTTP endpoints.

### Added

- 2026-08-24: **the audit log records who did what to what**. Every mutation
  that answered 2xx writes one row: the token subject, the method and matched
  route template, the dataset or branch the write ladder checked it against, the
  request path, and the time. The path is there because not every target is a
  uuid: the ArcGIS facade names its layer by service name. The query string is
  not, because on that facade it carries the caller's token and this table is
  served over HTTP. `GET /api/v1/audit` already read this table and now has something to
  read. The writer is one layer, `audit::audit_middleware`, sitting inside the
  write gate, so it cannot be forgotten by a handler and the id it records is
  the id the ladder checked. Reads are not recorded, and neither are refused
  mutations: a row per refusal would let an unauthenticated caller fill the
  table by being refused in a loop. The row is written after the response is
  built, so a database that refuses it logs and moves on rather than failing a
  write that already happened. `ip_address` is left empty on purpose: the only
  source would be a caller-settable header, and a spoofable value in an audit
  column is worse than none.

- 2026-08-24: **webhooks deliver**. `POST /api/v1/datasets/{id}/webhooks`
  subscribes a url, filtered by event type, empty for all of them, instance
  admin like the rest of the webhook routes because a subscription takes dataset
  content to a url of the subscriber's choosing. The url must be http or https.
  The event set is `commit`, `merge`, `branch_created` and `schema_changed`, each
  with a real emission point, and `POST /api/v1/datasets/{id}/events` still
  emits a custom type, delivered the same way. That route now refuses those four
  names with 400, so a `commit` on the wire always came from a real commit
  rather than from an editor who typed the word.

  The queue is a new `webhook_deliveries` table, one row per (subscription,
  event), written in the same transaction as the change that raised the event, so
  a subscriber is told about exactly what committed and a restart loses nothing.
  A worker started with the server drains it: `POST` with `X-Ptolemy-Event`,
  `X-Ptolemy-Delivery` and, where the subscription has a `secret`,
  `X-Ptolemy-Signature: sha256=<hmac>` over the bytes as sent. A failed attempt
  is retried with a doubling backoff to a five-minute cap, five attempts in all,
  after which the row keeps its last error for an admin to read. Claiming a row
  is what schedules its retry, so two workers cannot take the same one and a
  worker that dies mid-delivery costs one attempt.

  The three webhook writes now take a `WriteGrant`, so a subscription can only
  be aimed at a dataset the ladder checked, not at whatever the body named.
  `EventType` lost `BranchDeleted` and `QualityAlert`, which had no producer:
  `test_every_advertised_event_type_is_emitted` now holds the advertised set to
  what a live server writes.

- 2026-08-23: a dataset reports its `project_id`, `null` when it belongs to no
  project. `GET /api/v1/datasets/{id}` and `GET /api/v1/datasets` both carry it,
  to anyone who may read the dataset. It is read-only: `POST /api/v1/datasets`
  ignores it, so a dataset can only be attached through
  `PUT /api/v1/datasets/{id}/project` and the project-role check it makes.

- 2026-08-23: project roles reach dataset grants. `datasets.project_id`
  (migration `036`, nullable, `ON DELETE SET NULL`) attaches a dataset to one
  project, and every member of that project then reaches it without a grant of
  their own: `viewer` reads, `editor` writes, `owner` administers. Where a caller
  also holds an explicit grant the stronger of the two stands, in both
  directions. The effective project role is the higher of the caller's project
  membership and the workspace membership they inherit. `PUT` and `DELETE` on
  `/api/v1/datasets/{id}/project` attach and detach, each needing an `admin`
  grant on the dataset *and* `editor` or `owner` on the project. Attaching sets
  `visibility` to `private` in the same transaction and detaching leaves it
  private, so neither one can publish a project's data. Branch grants are
  unchanged: a project role joins the dataset scope, never the branch scope. A
  dataset attached to no project decides on its rows alone, as before.

- 2026-08-21: OGC API Features Part 2, CRS by reference. The items and single
  feature routes take `crs`, the items route also takes `bbox-crs`, and both
  answer with a `Content-Crs` header naming the CRS they returned. A collection
  now carries `crs` and `storageCrs`. Every collection offers CRS84, EPSG:4326
  and EPSG:3857, plus the dataset's declared srid where it is none of those.
  CRS84 is served longitude first and a geographic EPSG code latitude first, and
  a `bbox-crs` bbox is read the same way. A `crs` or `bbox-crs` value outside
  that list answers 400, as does a malformed `bbox`, which used to answer 404.

- 2026-08-13: the Helm chart takes an external database.
  `externalDatabase.existingSecret` names a secret holding the whole
  `DATABASE_URL`, and setting it points the deployment there instead of at the
  in-cluster postgres. The URL was previously built from chart values alone,
  with no field for `sslmode`, so a chart deployed against a managed database
  connected under whatever the default `prefer` negotiated. Keeping the URL in a
  secret keeps the password out of `values.yaml` as well. Leaving the value
  empty renders exactly the in-cluster URL it rendered before.

- 2026-08-13: sqlx is built with the `tls-rustls-ring` backend, so Ptolemy can
  connect to a PostgreSQL server that refuses plaintext, such as an RDS instance
  with `rds.force_ssl`. Without it sqlx has no TLS at all: under the default
  `sslmode=prefer` it hands back a plaintext socket and the server closes the
  connection, and under `require` it fails outright. rustls, webpki-roots and ring
  were already in the dependency graph through mongodb, reqwest,
  metrics-exporter-prometheus and jsonwebtoken, so no second TLS stack is
  introduced. Local and CI databases are unaffected, since `prefer` still falls
  back to plaintext. A hosted URL needs `sslmode=verify-full`, not `require`:
  under `require` sqlx accepts any certificate and ignores `sslrootcert`
  entirely, which is encryption with nothing authenticating the far end. The
  image now carries the Amazon RDS root bundle at
  `/etc/ssl/rds-global-bundle.pem` for `sslrootcert` to name.

- 2026-08-11: Every push to master publishes `ghcr.io/geolang/ptolemy`, tagged
  `master` and `sha-<short-sha>`, and a `v*` tag publishes that version plus
  `latest`. The workflow builds the image, starts it against a PostGIS container
  and waits on `/api/v1/readyz` before pushing anything, so a commit that breaks
  startup or migrations fails here rather than in a consumer's CI. Downstream
  repos that need a real ptolemy can now pull one instead of gating their tests
  on a hand-run server.

### Changed

- 2026-08-12: sha2 on 0.11 and hmac on 0.13, which digest 0.11 requires. The API
  key digest is hex encoded by the `hex` crate instead of `{:x}`, which digest
  0.11 no longer implements. Both strings that outlive the process are pinned by
  golden tests first: `api_keys.key_hash`, or no stored key matches again, and
  the `X-Ptolemy-Signature` webhook header, which receivers verify.

- 2026-08-12: Relationship classes carry `is_composite`. `POST
  /datasets/{id}/relationships` accepts it and both `GET
  /relationship-classes/{id}` and `GET /datasets/{id}/relationships` return it.
  The column has been there since migration 013 with no route setting it, so an
  Esri geodatabase migration lost the composite flag on the way in. A body that
  omits the field creates a simple class, which is what every existing row
  already is.

- 2026-08-09: Four more routes tell a bad request apart from a server fault.
  `POST /branches/{id}/geoprocessing/split` answers 400 when PostGIS refuses the
  geometry or the splitter, `POST /branches/{id}/3d/minkowski-sum` answers 400
  when the buffer geometry is not the polygon SFCGAL needs, and
  `POST /topologies/{name}/add-face` answers 400 when the face is not a polygon
  or the topology's edges do not bound it, all three carrying the refusal. A
  topology whose edges contradict each other stays a 500, since no change to the
  request fixes it. `POST /branches/{id}/geoprocessing/contour` answers 501
  naming `ST_ContourLines` on a PostGIS build without it, which includes the 3.4
  image CI runs. The route sweep now reports no 500s.

- 2026-08-09: `POST /rasters/{id}/tiles` answers 400 for raster bytes PostGIS
  cannot decode, where it used to answer 500. The decoder's complaint is
  reported to the client instead of being logged as a server fault.

- 2026-08-08: Linear referencing route creation now derives an M dimension
  from cumulative geodesic length, so ordinary LineString WKB can be stored in
  the `LineStringM` route column and used by route events. Raster tile upload
  now decodes PostGIS raster WKB with `ST_RastFromWKB` instead of attempting a
  `bytea` to `raster` cast. Integration tests exercise both write paths.

- 2026-08-04: The routing routes work where pgRouting is installed: junction
  and edge uuids are ranked to the bigints `pgr_*` functions want with
  `row_number()` inside each statement, and the results rank back to uuids, so
  shortest-path, astar, isochrone, tsp and connectivity return real paths
  (validated end to end against pgRouting 3.8, with an integration test that
  runs wherever the extension exists). An unknown junction answers an empty
  path, not an error. The isochrone and tsp responses carry junction uuids now
  (`node`/`edge` uuid fields, `ordered_junctions`) instead of fabricated
  bigints. Migration 029 drops the unused `pgr_network_edges` view, whose
  text-to-bigint cast failed on any real row. `POST
  /branches/{id}/reproject` is removed rather than rewritten: it updated the
  read-only `features` view, so it never worked against the current schema.

- 2026-08-04: The fixable class of the route sweep's standing 500s is fixed,
  taking the sweep's report from 24 to 7, and the 7 left are fixture artifacts
  or decision-shaped (tracked in the platform DESIGN_TODO). The h3, sfcgal,
  pgRouting and pointcloud route groups answer 501 naming the missing extension
  instead of 500 (checks run after auth and validation so they never mask a 403
  or 400, and the pointcloud catalog routes stay ungated since migration 015
  only types `pa` as `pcpatch` where the extension exists). `analytics/union`
  and `geoprocessing/convex-hull` aggregate on geometry and cast the result to
  geography, which is the form PostGIS has, so both answer areas in square
  meters instead of failing every request. `analytics/anomalies` computes its
  centroid in its own CTE so the aggregate nesting is legal. `POST /incidents`
  on a missing branch is 404, fixed at the storage-layer branch lookup
  (`fetch_optional` mapped to `NotFound`). Integration tests cover each, with
  the 501 assertions flipping when the extension is installed.

- 2026-08-02: The unused org tenancy layer is gone: the `/api/v1/orgs*` routes,
  the `org_members` fallback in the permission `/check` paths, and migration
  `028` dropping `organizations`, `org_members` and `datasets.org_id`. The
  fallback could report a permission the write ladder would refuse, since the
  ladder never read orgs. Tenancy is per-user dataset grants and visibility.

- 2026-08-01: Every mounted route is called against a migrated database on every
  CI run, and a query naming a column or a table the schema does not have fails
  the build. Four feature families had shipped with one, three of them found by
  accident: nothing could catch them, because every query in `ptolemy-api` is a
  runtime `sqlx::query` and not one is a compile-time `query!`, so sqlx's offline
  checking does not apply without rewriting every call site. The new sweep,
  `crates/ptolemy-api/tests/route_sweep.rs`, reads the route list off the router
  rather than from a list someone maintains, so a route added tomorrow is covered
  without anyone remembering to add it, calls each one with fixture data, and
  fails on SQLSTATE 42703 and 42P01. It reads them off the log, since a handler
  flattens a database error to `internal error` with a 500 and the ArcGIS facade
  answers 200 with the failure in the body: `errors::log_db_error` is now the one
  place a database error is logged, and it records the SQLSTATE. A route the
  sweep cannot build a fixture for is listed in the test with a reason, and a
  route whose extractor refuses the request fails the sweep, because then the
  handler never ran and the sweep proved nothing about it.
  Three things it found are fixed with it. `/geoprocessing/voronoi` took its
  envelope from a `geometry` column that the subquery it selects from does not
  have, so the route was a 500 for every request that left `envelope` out.
  `/topologies/{name}/simplify` read `edge_id` from `ST_GetFaceEdges`, which
  returns `(sequence, edge)`, and cast a record to `topology.TopoElement`, which
  is an array: it never parsed, for any input. And the RBAC error path echoed the
  raw database message to the client, which every other module logs instead.
  The five MobilityDB analytics routes (`/trajectories/{id}/at`, `/speed`,
  `/distance`, `/simplify` and the nearest-approach route) and the four pgvector
  `similarity` routes now answer `501` naming the extension they need. All nine
  called functions or columns that only exist with the extension installed, so on
  the stock PostGIS that CI and the compose stack run they were a 500 over a name
  nothing defines. Their behaviour where the extension is present is unchanged.

- 2026-08-01: A write needs a grant. A dataset with no permission rows anywhere
  used to accept writes from any editor the role gate let through, which was a
  compatibility rule for datasets that predate enforcement, and it meant one
  forgotten grant left a dataset open to every account on the instance. The
  ladder now fails closed: with neither the branch nor the dataset holding rows,
  an enforced caller is denied. An `admin` role token still bypasses the ladder,
  and auth-off mode is unchanged, so an instance admin is who makes the first
  grant on such a dataset. Migration `027` backfills one instead, giving every
  dataset with no rows an admin grant for its `created_by`. A `created_by` that
  is blank or a machine label (`unknown`, `system`, `cli`, a connector name) is
  skipped: with auth off that column is free text from the request rather than a
  verified subject, and `unknown` in particular is the subject the OIDC callback
  used to mint tokens under, so granting to it would hand one owner to several
  people.
  Those datasets stay writable by instance admins only until one of them grants.
  Revoking a dataset's last `admin` row is still refused. Revoking its last row
  of any other kind is now allowed, because it closes the dataset instead of
  reopening it. Two things the review of that ladder turned up are fixed with it.
  The OIDC callback no longer falls back to `sub: "unknown"` when the userinfo
  lookup fails, returns a non-2xx or names no subject: it answers `502` and mints
  nothing, because a fallback subject logs every failed lookup in as one shared
  user. And a grant with a blank `user_id` is now `400` on both scopes, since it
  only ever laid down a row waiting for a token whose `sub` is empty.

- 2026-08-01: A layer's ArcGIS generation is a point on its own event clock, the
  epoch milliseconds of the latest change on `main`, instead of the depth of the
  changeset chain. Depth could not see an attachment, because uploading one commits
  no changeset: a client that loaded features in one commit and then uploaded the
  attachments recorded a generation whose changeset predated all of them, so the
  next delta reported every attachment as an add and duplicated them, while one
  deleted later was created and deleted inside that same window and was reported in
  neither list, staying forever. The clock is the newest of the head changeset's
  time and the times attachments on the branch were created and deleted at, so an
  upload moves the cursor past itself. A window is now half open, `(G, the clock at
  the submit]`, with the feature diff running from the deepest changeset at or
  before `G` and both ends fixed at the submit, so nothing is reported twice and
  nothing falls between two windows. Every comparison is on that one clock, which
  makes the boundary exact rather than approximate: `PgStore::commit` now takes a
  changeset's `created_at` from the database, as every other timestamp a commit
  writes already did, and reads it back so the answer says what was stored. A
  generation below the layer's first commit is refused naming the floor, which is
  what a cursor recorded under the old depth numbering hits: as a clock reading it
  is 1970, and answering it would report the whole layer as an add. Generation 0
  still means a full extraction. The protocol shape is unchanged, and a job id from
  before this release is refused as one this service did not issue.

- 2026-08-01: `/api/v1/datasets/{id}/style` answers the `images` a picture marker
  or fill translates into, between `layers` and `losses`. Keyed by the name the
  emitted layers reference the bitmap under, each holding the `data_uri` the symbol
  inlined and the `width` and `height` in CSS pixels the consumer registers it at.
  Always present, empty for a style with no pictures, so a consumer needs no test
  for the key. Passed through as jung-esri built it: nothing here decodes the
  base64 or looks at the bytes.

- 2026-08-01: Change files from the ArcGIS facade report attachment changes, so a
  delta no longer keeps stale attachments. Three pieces. Attachments are soft
  deleted: a delete stamps `deleted_at` and the row stays, every read on every
  route filters tombstones out, and a second delete is refused as not found the
  way it was when the row went. A layer with a real `objectid` publishes a virtual
  `globalid` field of type `esriFieldTypeGlobalID`, whose value is the feature's
  uuid as a guid in braces and upper case: `/query` serves it, `outFields` may name
  it, and `where globalid = '{...}'` and `globalid IN (...)` filter by it with or
  without braces and in any case, which is the query a consumer resolves an
  attachment's parent feature through. `applyEdits` drops a client-supplied
  `globalid` attribute as it drops a client-supplied object id on an add, and a
  row-number layer publishes no `globalIdField` at all. The change file's
  attachment sections are a time window rather than a generation diff, because an
  attachment commits no changeset: adds are what arrived after the requested
  generation's changeset and is still live, `deleteIds` are the attachment global
  ids of what was there when the window opened and went inside it, one created and
  deleted inside the window is in neither, and `updates` is always empty because a
  replacement here is a delete and an upload. An add carries `attachmentId`,
  `globalId`, `parentGlobalId`, `contentType`, `name`, `size` and an absolute
  facade download URL. The boundary is approximate: the changeset timestamp comes
  from the API process's clock and an attachment's from the database's, and the
  window has no upper bound, so an attachment arriving between the submit and the
  fetch is in the answer rather than left out with every attachment uploaded since
  the last commit.

- 2026-07-31: The ArcGIS facade accepts `X-Esri-Authorization: Bearer <jwt>`,
  the header an Esri-ecosystem client puts its token in. verne sends exactly that
  and no `Authorization` header at all, so it could reach public datasets only.
  Read on `/arcgis/rest/services` paths and nowhere else, exactly as the `token`
  request parameter is: the precedence is `Authorization`, then this header, then
  the parameter, so a client that can send the standard header is never downgraded
  and the parameter is never preferred to a header. It is a credential and not a
  promotion: the token still has to carry the role and the grant for what it is
  asking, so a viewer's token opens a private layer's metadata and is refused for
  a write. A value in any other shape than `Bearer <token>`, or an empty one,
  carries no credential.

- 2026-07-31: `having` on the ArcGIS facade's query, over the grouped answer
  `outStatistics` and `groupByFieldsForStatistics` produce. Accepted under both of
  the parameter's names, `having` and `havingClause`, because Esri's REST reference
  uses the second and the ArcGIS JS API's own property is the first; one clause
  under both names is answered and two different ones are refused. The grammar is
  the where clause's, through the same parser, and the primary form is the one the
  REST reference documents: an aggregate function over a field of the layer,
  `COUNT(houses) > 1000` or `AVG(pop) >= 20 AND MIN(score) >= 5`. The docs are
  explicit that those aggregates need not appear in `outStatistics`, so one that
  does not is computed to filter the groups and is never projected into the
  response. `COUNT(*)` and `COUNT(1)` count the rows in a group and `COUNT(field)`
  counts the values that are there, which is both what SQL does and what Esri
  documents. Naming a column the answer projects, by its grouped field name or its
  `outStatisticFieldName`, also works: the REST reference says the parameter does
  not take an `outStatisticFieldName`, so that form is an extension rather than
  the contract. The seven aggregates are the same closed set `outStatistics` has,
  a field resolves through the layer, and a numeric aggregate over a field the
  layer declares as text is refused in the same words `outStatistics` refuses it
  in. The predicate filters whole groups after the aggregation, and ordering and
  paging compose after it. Nothing a client sends reaches the SQL: every column of
  the subquery is renamed to this crate's own `c1`..`cN` and the predicate is
  rendered over those, so neither an alias nor a function a client wrote becomes
  an identifier, and every literal and every property key is bound. The where
  clause's type rules apply, from the SQL type each aggregated column already
  holds: a count compares as a whole number, `sum`, `avg`, `stddev` and `var` as
  doubles, and a `min`, a `max` or a grouped field by the kind of the field it
  read. One clause may add at most 32 aggregates the answer does not already
  carry, the same cap `outStatistics` has. It needs both parameters to have
  something to filter, and the missing one is named: an ungrouped statistics query
  is one row, which a predicate could only keep or drop whole. A bare field of the
  layer names no column of a grouped answer and is refused by name, with the
  aggregate to write instead. A layer's `advancedQueryCapabilities` now declares
  `supportsHavingClause`, and `having` is no longer refused by name.

- 2026-07-31: The ArcGIS facade tracks changes, so a client that read a service
  once can ask what moved since. A layer's generation is the depth of `main`'s
  head, the number of changesets from the root to it: the service root states
  `ChangeTracking` among its capabilities and publishes
  `changeTrackingInfo.layerServerGens`, and `POST extractChanges` takes that
  number back as `layerServerGens`, answers a `statusUrl`, whose status answers
  `Completed` with a `resultUrl` on the first ask, whose change file holds the
  object ids of the rows added, updated and deleted between that generation's
  changeset and the head, out of the store's own diff. The job carries the whole
  request in an opaque id and nothing is stored server side, and the window is
  pinned to the head the submit saw, so a commit that lands before the fetch
  belongs to the next window rather than smearing this one. A job id is untrusted
  data: the changeset it names has to be on the resolved layer's own `main` chain,
  so one edited to name another dataset's history is refused rather than answered
  with it. Only a layer with a real integer `objectid` publishes any of this, for
  the reason only such a layer takes edits, and neither does a dataset reading a
  table ptolemy does not own, whose rows change outside ptolemy's history: both
  refuse `extractChanges` by name. A change file's features carry the object id
  and no geometry, because a client fetches the rows themselves through `/query`,
  and a changed row with no object id to name it by refuses the whole window
  rather than being left out of a list that would report it unchanged. The
  attachment arrays are always empty, because the attachments table keeps no
  tombstone and a deleted attachment leaves nothing to diff. All three routes are
  reads: `extractChanges` is public like the query POST, dataset visibility
  applies to each of them, and `dataFormat=sqlite`, the positional `serverGens`
  form and a `returnInserts`/`returnUpdates`/`returnDeletes` of `false` are
  refused by name.

- 2026-07-31: The ArcGIS facade's query answers statistics, distinct values and
  any order a client asks for. `orderByFields` takes a comma list of
  `field [ASC|DESC]` over the layer's fields instead of the object id alone, with
  nulls last in both directions and the object id appended as the tiebreaker so
  paging stays deterministic. `returnDistinctValues=true` answers the distinct
  values of the fields `outFields` names, paged and orderable like rows.
  `outStatistics` answers `count`, `sum`, `min`, `max`, `avg`, `stddev` and `var`,
  grouped by `groupByFieldsForStatistics` or over everything the filters selected,
  with `count` typed as an integer, the numeric aggregates as doubles and a min or
  max keeping the type of the field it read. `where`, `objectIds` and the envelope
  compose with all three, and a layer's `advancedQueryCapabilities` now declares
  `supportsStatistics`, `supportsDistinct` and
  `supportsPaginationOnAggregatedQueries`. Nothing a client sends reaches the SQL:
  a field name is resolved through the layer and bound, a statistic type is
  matched against a closed set and rendered as this crate's own function name, and
  an `outStatisticFieldName` is a JSON key only, because the columns are read by
  position. It is still held to `^[A-Za-z_][A-Za-z0-9_]{0,63}$` and refused by
  name when it fails that, rather than escaped into place. Numeric statistics read
  the same guarded cast the where clause compares with, so a field declaring a
  type its values disagree with sums the numbers it has instead of failing the
  query. Two divergences from Esri: `returnDistinctValues` needs `outFields` to
  name its fields, because Esri's answer for `*` is the whole table back under a
  different name, and a distinct or grouped row carries an object id only when the
  client asked for that field, because no one feature is behind it.

- 2026-07-31: A migrated dataset's Esri symbology is served two ways. The ArcGIS
  facade's layer metadata carries `drawingInfo` when the dataset has a symbology
  rule whose symbol is tagged `{"format": "esri-drawing-info"}`, which is what
  verne writes when it migrates a hosted feature layer. The stored document goes
  back verbatim, so QGIS's ArcGIS REST provider and the ArcGIS JS API draw the
  data the way the original service did. A dataset with no such rule has no
  `drawingInfo` key, exactly as before. Rules are found by that format tag and
  never by the rule name, because the name a writer picks is a convention and the
  tag is what the document promises to be. `GET /api/v1/datasets/{id}/style`
  translates the same document into Mapbox GL layers for everything that is not
  an Esri client, through `jung-esri` from the sibling jung repo, and answers
  `{source, sourceLayer, layers, losses}`. `source` defaults to `ptolemy` and
  `sourceLayer` to the dataset name, both overridable by query parameter, and
  the geometry the translator draws for comes from the dataset's
  `geometry_type`. `losses` is part of the answer rather than a log line: a
  client showing a migrated layer needs to know the renderer had a size ramp
  nobody drew. A dataset with no stored Esri style answers 404, and one whose
  stored document is missing its `drawingInfo` key, holds something other than an
  object, or whose geometry has no single symbol kind to draw, answers 422 naming
  what is wrong rather than 500. Both are reads and apply dataset visibility the
  way the other read routes do.
- 2026-07-31: Attachments on the ArcGIS FeatureServer facade, reads and writes:
  `GET 0/{oid}/attachments`, `GET 0/{oid}/attachments/{attachmentId}`,
  `GET POST 0/queryAttachments`, and `POST 0/{oid}/addAttachment`,
  `0/{oid}/updateAttachment` and `0/{oid}/deleteAttachments`. They serve the same
  rows the native `/api/v1` attachment routes do, through the same store methods,
  so a file an Esri client uploads is the one the native API downloads by uuid.
  Esri's `attachmentId` is a JSON number and ptolemy's key is a uuid, so the
  number is 48 bits of SHA-256 over the uuid: the same answer in every process
  and after any number of deletes, inside the integer range a double holds
  exactly, and never positional, so no renumbering can misdirect a delete. Every
  lookup by that id lists the feature's attachments and matches on it. An id that
  names none is refused by name and an id that names two is refused as a
  collision naming the native API, rather than resolved to whichever row was
  listed first. `globalId` carries the uuid in braces and upper case, which is
  the key the native API takes. An upload is `multipart/form-data` with an
  `attachment` file part, capped at 32 MiB with the cap named in the refusal, and
  a download is always served as an attachment with `nosniff`, because the stored
  content type is whatever the uploading client said it was. The store has no
  update for an attachment, so `updateAttachment` writes the new row and then
  deletes the old one, and the result carries the new derived id.
  `deleteAttachments` is all or nothing like `applyEdits`: one unknown id refuses
  the batch before anything is deleted. `queryAttachments` groups by
  `parentObjectId`, leaves out a feature that carries none, refuses
  `definitionExpression` and `keywords` by name, and refuses an object id no
  feature carries rather than answering it as a feature with no attachments.
  Reads are anonymous like the facade's other reads. The three writes take the
  gate `applyEdits` takes: a token with write access, the same per-dataset
  ladder, the `token` request parameter, Geoservices-shaped refusals, and no
  writes at all on a layer whose object ids are row numbers, because such an id
  names a different feature after any delete. A layer's metadata now declares
  `hasAttachments` and `supportsQueryAttachments` true, whether or not it holds an
  attachment yet.

- 2026-07-31: `where` on the ArcGIS FeatureServer `/query` route, so an Esri
  client's own attribute filter runs instead of being refused. The SQL-92 subset
  those clients send: comparisons (`=`, `<>`, `!=`, `<`, `>`, `<=`, `>=`) with
  the field on either side, `IN` and `NOT IN`, `LIKE` and `NOT LIKE` with `%` and
  `_`, `BETWEEN`, `IS NULL`, `IS NOT NULL`, `AND`, `OR`, `NOT` and parentheses
  with SQL precedence, integer and decimal numbers, single-quoted strings with
  `''` for a quote, `NULL`, and `DATE` or `TIMESTAMP 'yyyy-mm-dd hh:mm:ss'`
  literals. The clause applies to rows, `returnCountOnly` and `returnIdsOnly`,
  and combines with `objectIds` and the envelope filter by AND. It is a
  recursive-descent parser in the crate rather than a SQL-parsing dependency: a
  clause parses to a tree over the layer's declared fields and then renders SQL
  with every literal bound, so no request text reaches the SQL and
  `where=name='x''; DROP TABLE datasets;--'` is one string literal that matches
  nothing. Field names are matched without regard to case against the layer's
  fields and an unknown one is refused by name. The object id compares against
  the layer's own id, a field declared integer or float compares as a number,
  everything else compares as text, and a number against a text field compares as
  the spelling the client sent. A `DATE` or `TIMESTAMP` literal is normalised to
  RFC 3339 UTC text and compared as text, which assumes stored dates are written
  that way, as verne writes them. Everything else, functions, arithmetic,
  subqueries, `CASE`, `EXTRACT`, `LIKE ... ESCAPE`, quoted identifiers, a
  comment, a `;`, is refused by name as an Esri-shaped error rather than
  silently dropped, and so is a clause longer than 32768 characters or nested
  deeper than 32.

- 2026-07-31: `POST /arcgis/rest/services/{service}/FeatureServer/0/applyEdits`,
  so an Esri client edits ptolemy rather than only reading it. Form-encoded
  `adds`, `updates` and `deletes`, esriJSON geometry in EPSG:4326 or Web Mercator
  (3857/102100, converted in-process), and every edit in one request becomes one
  commit on the dataset's `main` branch through the same store path `/api/v1`
  commits take. Deliberate divergence from Esri: because the batch is one commit,
  any failure refuses the whole batch as an `error` object naming the cause
  instead of reporting per-row results. Object ids on an add are assigned by the
  service as max + 1 and a client-supplied one is ignored. An update merges the
  attributes it carries over the ones the feature holds and keeps its geometry
  when it sends none. A layer whose ids are row numbers rather than a real
  `objectid` column refuses every edit, because a delete renumbers the rest. An
  editable layer's metadata now says `Query,Create,Update,Delete` with
  `allowGeometryUpdates` and per-field `editable` true, and a row-number layer
  still says `Query`. Writes need a token with write access and the same
  per-dataset ladder as `/api/v1`, and reads stay anonymous. Esri clients have no
  header for a credential, so a `token` request parameter is accepted on
  `/arcgis` paths only, from the query string and not from a form body: putting a
  token in a URL means anything that records URLs records it, so prefer
  `Authorization: Bearer`, which still wins when both are sent. Auth refusals on
  the facade are Geoservices-shaped, HTTP 200 with error code 499 (token
  required), 498 (invalid token) or 403 (role or grant insufficient).

- 2026-07-31: A read-only ArcGIS FeatureServer (Geoservices REST) frontend at
  `/arcgis/rest/services`, so an Esri client connects to ptolemy unchanged. One
  dataset is one single-layer service, layer id 0, read from the dataset's `main`
  branch. Serves the catalog, the service root, the layer definition and
  `/query` (GET and form POST) with `objectIds`, `outFields`, `returnGeometry`,
  `returnCountOnly`, `returnIdsOnly`, `resultOffset`/`resultRecordCount` paging
  with `exceededTransferLimit`, an `esriGeometryEnvelope` intersects filter, and
  `f=json`, `f=pjson` or `f=geojson`. OBJECTID comes from an integer `objectid`
  field when the dataset's schema declares one and is otherwise synthesized from
  feature order. A parameter it cannot honor is refused rather than ignored, and
  refusals follow the Geoservices convention of HTTP 200 with an `error` object.
  Datasets whose `geometry_type` is `geometry` or `geometry_collection` are
  excluded: an Esri layer declares exactly one geometry type. Dataset visibility
  is enforced exactly as on the other read routes. Verified against verne's
  extractor: `verne inspect` and `verne extract` both run clean.

- `geometry_type: "geometry"` on a dataset, for a source container whose features
  differ from each other. Distinct from `geometry_collection`, which is one
  feature whose geometry is a collection.

- Attachments may belong to a dataset instead of a feature, via
  `GET`/`POST /datasets/{id}/attachments`. A style's icon or overlay image
  belongs to no single feature. Download, meta and delete serve both kinds.

- A feature version carries an optional valid time, `valid_from` and `valid_to`,
  set per operation on commit and returned on reads. Both null means no time was
  recorded. `GET /branches/{id}/features?valid_at=<RFC3339>` keeps only the
  features whose half-open range `[valid_from, valid_to)` covers the instant.

- A feature version may carry the geometry as its source recorded it, before
  reprojection to 4326: `native_geometry_wkb_hex` on a commit operation, with
  its reference as exactly one of `native_srid` (an EPSG code) or
  `native_crs_wkt` (the WKT definition, for a reference no single code names,
  such as a compound one). Read back exactly with
  `GET /branches/{id}/features/{feature_id}/native`. NULL means the version has
  no distinct original: a 4326 source, an edit, or a repaired geometry. An
  original with srid 4326 or a blank WKT is stored as NULL rather than as a
  duplicate or an unstatable claim, an update never inherits the previous
  version's original, and a merge carries originals across unchanged.

### Fixed

- 2026-08-25: `GET /api/v1/branches/{id}/features/at?at=<RFC3339>` answers
  `geometry_wkb` as WKB. It held the bytes of GeoJSON text, so a client that
  parsed the list route's answer got a parse error from the temporal route for
  the same feature. Each row also carries its real `dataset_id` now instead of
  an all-zero UUID. The README route table said the parameter was `valid_at`,
  and the handler has always read `at`.

- 2026-08-13: `POST /branches/{id}/geoprocessing/merge` and
  `POST /branches/{id}/geoprocessing/simplify` no longer panic on a NULL
  geometry. `ST_Union` over ids that match nothing is NULL rather than an empty
  geometry, and `ST_Simplify` returns NULL for a feature it simplified away, so
  a request either way killed the handler mid-response instead of answering.
  Both now read the geometry as nullable and answer 200 with it null, which is
  what `convex-hull` already did for a branch with no features. `simplify`
  reports `points_after` 0 for a feature that collapsed. `contour` has the same
  latent read, and is left: its query pairs `ST_Dump` with `generate_series`,
  which pads the shorter side with NULLs, but no PostGIS build has the
  `ST_ContourLines` the query calls, so the route answers 501 before it can
  reach the read.

- 2026-08-13: `GET /branches/{id}/permissions/{user}/check?required=write` no
  longer answers allowed for a user the write would refuse. It read the user's
  branch row and fell back to their dataset row when there was none, while a
  write stops at the branch scope as soon as that branch has any rows at all, so
  a dataset write grant was reported as covering a branch that had been given
  its own grantees. The check now reads the same two scopes the write ladder
  reads and picks between them the same way. A `read` check still counts a
  dataset grant, which is what dataset visibility does. Both check routes also
  reject a `required` that is not `read`, `write` or `admin` with a 400, since
  any other string ranked below every grant and answered allowed for anyone
  holding a row.

- 2026-08-13: the conflict listing, merge preview and resolve routes decide a
  conflict the same way the merge does: a side whose version still matches the
  merge base did not change the feature, so an earlier merge's own copy of the
  other branch's work is no longer listed as conflicting or held for a
  resolution. The listing and preview now report what the base held instead of
  leaving those fields null.

- 2026-08-13: merging a branch that is already merged answers up to date instead
  of writing another merge changeset. A merge commit now records the source head
  it brought in (`changesets.merge_parent_id`, migration 030), every lineage walk
  follows both parents, and the merge base advances, so a re-merge carries only
  what the source changed since the last one. Conflicts are decided against the
  base, so a previous merge's own copy of the source's work no longer reads as a
  conflicting edit. The merge response gains `up_to_date`, with `changeset` null
  exactly when it is true.

- 2026-07-31: two `applyEdits` batches of adds racing on one layer could be given
  the same object ids. The highest id is read before the commit that raises it, so
  both batches read the same one; nothing downstream refuses a duplicate, because
  an objectid column is an ordinary property with no unique constraint behind it.
  The read and the commit now run under a transaction-scoped Postgres advisory
  lock keyed on the branch, so the assignment is serialized per layer while reads
  and edits to other layers run untouched. The lock cannot outlive the request:
  the database releases it when the transaction ends. A batch that waits more than
  five seconds for it is refused with code 503 and succeeds on a retry, which is
  also what keeps a pool whose connections are all waiting from deadlocking.

- 2026-07-31: `RUST_LOG` with `tower_http=debug` logged the `token` query
  parameter, which is a live credential on the ArcGIS facade because the
  Geoservices protocol has no header for one. The request span now records the uri
  with the token value replaced by `REDACTED` and everything else in it intact.

- 2026-07-31: the ArcGIS `where` clause and the object id read rendered the
  property key into the SQL as a quoted literal, which is safe only while
  `standard_conforming_strings` is on. Both now bind the key as a parameter, so no
  property key can be quoted wrongly whatever it holds. A derived-fields layer
  takes its field names from the keys its features carry, so those keys are
  arbitrary text.

- 2026-07-31: `applyEdits` refused an add with no geometry as "an added feature
  needs a geometry", which read as a bug rather than a limit. It now names the
  layer and says why: every feature here is a geometry and its attributes, so
  Esri's attribute-only add, for a table or a shape filled in later, has nothing
  to store. An update may still carry attributes alone and keeps the geometry the
  feature has.

- `POST /branches/{id}/import/geojson` and `/import/csv` imported nothing: every
  row failed on the `feature_versions` primary key and the missing `dataset_id`,
  and the endpoint still answered 200 with `imported: 0`. Both now build the
  parsed features into one changeset through the normal commit path, so imported
  data is visible to branch reads, and a request whose rows all fail answers 422.

- A write of 1000 rows or more refreshes planner statistics on `feature_versions`,
  `changesets` and `branches` after it commits, so reads served right after a bulk
  import are no longer planned against pre-import statistics. Tunable with
  `PTOLEMY_ANALYZE_ROW_THRESHOLD`.

## [0.1.0] - 2026-05-30

### Added

- Initial release.
