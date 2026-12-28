# Ptolemy reference

[Project overview](../README.md)

[![CI](https://github.com/GeoLang/ptolemy/actions/workflows/ci.yml/badge.svg)](https://github.com/GeoLang/ptolemy/actions)
[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-blue.svg)](../LICENSE)

Ptolemy is a versioned geodatabase on PostgreSQL and PostGIS. You branch,
commit, diff and merge geographic datasets the way you would a git repository,
and read them over a REST API, OGC API - Features and an ArcGIS FeatureServer
facade.

## Quick Start

Needs a PostgreSQL server with PostGIS.

```bash
createdb ptolemy
psql ptolemy -c "CREATE EXTENSION postgis"
cargo build --release
export DATABASE_URL=postgres://localhost/ptolemy
export PLATFORM_JWT_SECRET=$(openssl rand -hex 32)
./target/release/ptolemy serve
```

`serve` applies migrations before it binds `0.0.0.0:3000` (`--bind` changes
it). The API is at `http://localhost:3000/api/v1`. Public datasets can be read
without a token, and everything else needs a bearer token.
`ptolemy api-key create dev --role admin` prints one.

The [published container](#container-image) can use an existing PostGIS
database, including Neon. Set `DATABASE_URL` to that database's connection
string.

Tagged releases attach prebuilt `ptolemy` binaries for x86_64 and aarch64 Linux
and macOS.

### Try a dataset

With Ptolemy running on port 3000, run the example below from the checkout in
another terminal. It uses `curl` and `jq`, creates a public dataset and a
`main` branch, then imports and exports one GeoJSON line. Use the same
`DATABASE_URL` as the server.

```bash
export DATABASE_URL=postgres://localhost/ptolemy
api=http://127.0.0.1:3000/api/v1
token=$(./target/release/ptolemy api-key create docs-demo --role admin | awk '$1 == "Key:" {print $2}')
dataset_id=$(curl -fsS "$api/datasets" \
  -H "Authorization: Bearer $token" -H 'Content-Type: application/json' \
  --data '{"name":"demo-roads","created_by":"demo","geometry_type":"linestring","visibility":"public"}' |
  jq -er '.id')
branch_id=$(curl -fsS "$api/datasets/$dataset_id/branches" \
  -H "Authorization: Bearer $token" -H 'Content-Type: application/json' \
  --data '{"name":"main","created_by":"demo"}' | jq -er '.id')
cat > demo-roads.geojson <<'EOF'
{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"name":"Demo road"},"geometry":{"type":"LineString","coordinates":[[7.42,43.73],[7.43,43.74]]}}]}
EOF
./target/release/ptolemy import --branch "$branch_id" --author demo demo-roads.geojson
curl -fsS "$api/branches/$branch_id/export/geojson"
```

The final response is a GeoJSON FeatureCollection with one line. The
`demo-roads` dataset also appears in Fenestra's public collections when
Fenestra is pointed at this server.

## Container image

Every push to `master` publishes `ghcr.io/geolang/ptolemy`, tagged `master` and
`sha-<short-sha>`. A `v*` tag publishes that version plus `latest`. Pin to a
`sha-` tag if you need a fixed API surface.

```bash
docker run -p 3000:3000 \
  -e DATABASE_URL=postgres://ptolemy:ptolemy@db/ptolemy \
  -e PLATFORM_JWT_SECRET=$(openssl rand -hex 32) \
  ghcr.io/geolang/ptolemy:master
```

It refuses to start without `DATABASE_URL`, or when `PLATFORM_JWT_SECRET` is
unset, blank or under 32 bytes, unless `PTOLEMY_AUTH_DISABLED=true`. Wait on
`/api/v1/readyz`, which answers once the database does, rather than
`/api/v1/healthz`, which answers as soon as the process is up.

Pair it with `postgis/postgis:16-3.4`. The first migration declares a PostGIS
`geometry` column, so a database without PostGIS fails to migrate. A database
created by v0.1.0 upgrades in place.

## Helm chart

The chart deploys Ptolemy against a PostGIS database you already run. It brings
no database. It reads the database URL and the JWT secret from two Secrets you
create first, and `helm install` fails if either is not named.

```bash
kubectl create secret generic ptolemy-database \
  --from-literal=url='postgres://user:pass@host/ptolemy?sslmode=verify-full'

kubectl create secret generic ptolemy-auth \
  --from-literal=jwt-secret="$(openssl rand -hex 32)"

helm install ptolemy deploy/helm/ptolemy \
  --set externalDatabase.existingSecret=ptolemy-database \
  --set auth.existingSecret=ptolemy-auth
```

The database URL carries the `sslmode` and `sslrootcert` a managed database
needs, see [Database TLS](#database-tls). The JWT secret must be the same
`PLATFORM_JWT_SECRET` the other platform services use. The keys default to
`url` and `jwt-secret`, and `externalDatabase.existingSecretKey` and
`auth.existingSecretKey` change them.

The image is `ghcr.io/geolang/ptolemy` at `v<appVersion>` from `Chart.yaml`.
Set `image.tag` to run another published tag.

## Database TLS

The `sslmode` parameter on `DATABASE_URL` decides the protection, and the
default is `prefer`: TLS if the server offers it, plaintext if not.

For anything not on localhost use `sslmode=verify-full`. `sslmode=require`,
which most hosting providers tell you to paste, encrypts but accepts any
certificate, even with `sslrootcert` set. Only `verify-ca` and `verify-full`
check the certificate, and only `verify-full` checks the hostname.

The Mozilla root bundle is compiled in, so a provider whose certificate chains
to a public CA, such as Neon, needs only `verify-full`. Amazon RDS signs with
its own roots, so name the bundle:

```
DATABASE_URL=postgres://user:pass@host/ptolemy?sslmode=verify-full&sslrootcert=/etc/ssl/rds-global-bundle.pem
```

The container image ships that bundle at `/etc/ssl/rds-global-bundle.pem`,
downloaded from `https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem`
at build time. Outside the image, download it yourself. `sslrootcert` adds to
the compiled-in roots rather than replacing them. `PTOLEMY_EXTERNAL_DATABASE_URL`
needs its own copy of these parameters.

## Configuration

| Variable | Description | Default |
|----------|-------------|---------|
| `DATABASE_URL` | PostgreSQL connection URL | (required) |
| `PLATFORM_JWT_SECRET` | HS256 signing secret, 32 bytes or more, shared with the other GeoLang services | (required to serve) |
| `PTOLEMY_AUTH_DISABLED` | `true` serves with auth off, for development only | `false` |
| `SMTP_URL` | SMTP relay for invitation email, e.g. `smtp://user:pass@mail.example.com:587?tls=required` | (no email) |
| `SMTP_FROM` | Sender address on invitation email | (no email) |
| `PUBLIC_BASE_URL` | Where the viewer is served, used to build the invitation link | (no email) |
| `PTOLEMY_EXTERNAL_DATABASE_URL` | Database external datasets are registered and read on. Use a read-only role | (external datasets off) |
| `PTOLEMY_DB_MAX_CONNECTIONS` | Max DB pool connections | 10 |
| `PTOLEMY_DB_MIN_CONNECTIONS` | Min DB pool connections. Idle connections close after 60 seconds | 0 |
| `PTOLEMY_STATEMENT_TIMEOUT_SECONDS` | Seconds one SQL statement may run under `serve` before Postgres cancels it. `0` turns it off. `serve` also turns off Postgres JIT compilation on its connections. Startup migrations and the other CLI commands run without it | 30 |
| `PTOLEMY_ANALYZE_ROW_THRESHOLD` | Rows in one write that trigger an `ANALYZE`. `0` leaves it to autoanalyze | 1000 |
| `PTOLEMY_EVENTS_RETENTION_DAYS` | Days a settled webhook delivery and its event are kept. `0` keeps them forever | 30 |
| `PTOLEMY_WEBHOOK_ALLOW_PRIVATE_HOSTS` | `true` lets webhooks subscribe and deliver to loopback, private and link-local addresses, for a receiver on a local network. Any other value refuses them. With `true`, an admin's subscription can make the server post to the cloud metadata endpoint and to any service on its network, so leave it off on a shared or hosted deployment | `false` |
| `PTOLEMY_MAX_ATTACHMENT_MEGABYTES_PER_USER` | Attachment storage one user may upload, deleted attachments included | (no limit) |
| `PTOLEMY_MAX_ATTACHMENTS_PER_USER` | Attachments one user may upload, deleted attachments included | (no limit) |
| `PTOLEMY_MAX_WORKSPACES_PER_USER` | Workspaces one user may create | (no limit) |
| `PTOLEMY_MAX_PROJECTS_PER_USER` | Projects one user may create, across every workspace | (no limit) |
| `PTOLEMY_MAX_INVITATIONS_PER_USER` | Invitations one user may create, revoked and accepted ones included | (no limit) |
| `PTOLEMY_MAX_MEMBERS_PER_WORKSPACE` | Members one workspace may hold | (no limit) |
| `PTOLEMY_MAX_MEMBERS_PER_PROJECT` | Direct members one project may hold | (no limit) |
| `PTOLEMY_MAX_STATE_KEYS_PER_PROJECT` | Project state keys one project may hold | (no limit) |
| `RUST_LOG` | Log filter | (the image sets `info,ptolemy=debug`) |

The `PTOLEMY_MAX_*` quotas are checked in the same transaction as the insert
they limit, under a lock per user, so parallel requests cannot pass one
together. A refusal is a `403` whose body names the limit, for example
`quota reached: the limit on workspaces per user is 3`. A user is the token
subject that created the row. A deleted attachment keeps its bytes as a
tombstone, which is why it still counts. Changing a member's role or rewriting
an existing state key never counts as a new row. A value that is not a whole
number refuses startup.

A write that touches at least `PTOLEMY_ANALYZE_ROW_THRESHOLD` rows runs
`ANALYZE` on `feature_versions`, `changesets` and `branches` after it commits,
off the request path. Without it, reads straight after a bulk import use a plan
made for empty tables until autoanalyze runs. If the role cannot `ANALYZE`
because it does not own the tables, the failure is logged and the write is
unaffected.

## Data model

- **Dataset**: spatial features sharing a schema, like an Esri feature class.
- **Branch**: a named pointer to a changeset. The default branch is `main`.
- **Changeset**: one commit of inserts, updates and deletes. It points to its
  parent, and a merge changeset also to the source head it brought in.
- **Feature**: a UUID, a WKB geometry in EPSG:4326 and JSON properties. A
  version may also carry its pre-reprojection geometry (`/native`) and
  `valid_from` and `valid_to` times, which `GET .../features?valid_at=` filters on.

### Merge

Three-way merge from the common ancestor:

1. Changes to different features merge automatically.
2. One feature edited on both sides merges only when the two sides wrote
   different property keys and neither touched the geometry or the validity
   times.
3. Anything else on one feature is a conflict: the same property key on both
   sides, or a geometry change on either side.
4. Geometries are compared as raw WKB bytes, so a change in vertex order or
   precision counts. There is no tolerance.

`POST /api/v1/commits` writes to several branches, of any datasets, in one transaction:

```json
{
  "message": "correct lot 4",
  "author": "surveyor",
  "branches": [
    {"branch_id": "<uuid>", "expected_head": "<changeset uuid>", "operations": [..]},
    {"branch_id": "<uuid>", "expected_head": null, "operations": [..]}
  ]
}
```

`operations` has the branch commit's shape. `expected_head` is the branch's `head` when the
caller read it, or null for a branch without a commit. If any branch has another head by then
the answer is `409`, and a refusal of one branch writes nothing to the others. Each branch gets
its own changeset, and is checked against its dataset's rules in the order sent.

Conflicts can be resolved through `/api/v1/branches/{target}/merge/{source}/resolve`,
per feature `ours`, `theirs`, `custom`, `delete` or `auto_merge`. `ours` is the target.
`auto_merge` takes each property and the geometry from the side that changed it, and the
target's value for a property both sides changed. It answers `400` when both sides changed
the geometry or the validity times, or one side deleted the feature.

A merge or a resolve answers `409` when the target gets a commit while it runs.
Send it again.

### Your data is PostGIS

Every feature version is a row in `feature_versions` with a GiST-indexed
`geometry` column and a JSONB `properties` column. The `features` view resolves
each branch to its current features, so psql, `ogr2ogr` and QGIS's PostGIS
connector read it with no Ptolemy service running. Backup is `pg_dump`.

```sql
SELECT id, geometry, properties
FROM features
WHERE branch_id = '...'
  AND ST_DWithin(geometry, ST_Point(7.42, 43.73)::geography, 500)
```

The view walks every branch's changeset chain before your `WHERE` filters it,
so its cost grows with the whole instance's history. The API does not use it.
It reads one branch's ancestor chain per query.

### External datasets: your existing PostGIS, read-only

Register a table or view you already have and read it through the API and the
viewer without copying it:

```bash
curl -X POST http://localhost:3000/api/v1/datasets \
  -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{
    "name": "parcels",
    "created_by": "you",
    "geometry_type": "polygon",
    "external_table": "public.parcels",
    "external_id_column": "gid",
    "external_geometry_column": "geom"
  }'
```

Registering needs role `admin` and `PTOLEMY_EXTERNAL_DATABASE_URL`, see below.
Registration checks the relation exists, that the column is PostGIS geometry
and that Ptolemy can select from it, then creates the dataset and its `main`
branch. Feature listing and paging, bbox, CQL2, OGC items, GeoJSON and CSV
export, vector tiles, analytics, geoprocessing, the quality report and the QGIS
pull all work. Commits, merges, imports, QGIS push, branch creation and project
attach answer 409. So do `features/at` and the similarity routes, since Ptolemy
stores no versions or embeddings of the rows.

Non-geometry columns become `properties`. Each row's id is hashed into a stable
UUID and the original key stays in `properties`. Geometry is served in
EPSG:4326.

`features/filter`, OGC items and the exports return rows in the order of the id
column. Give that column an index, so a page stops reading once it is full.

Every non-geometry column is published, and a `public` dataset is readable
anonymously. Before you register with `"visibility": "public"`, make a view that
selects only the columns you want public and register that.

An ordinary GiST index on the geometry column is enough in any SRID. Spatial
reads (bbox, intersects, within, vector tiles, OGC items and CQL2 spatial
filters) add a predicate on the relation's own column in its own SRID, using a
slightly widened reprojected window, so the index serves it. That predicate is
skipped for a window wider than 45 degrees or past 85 degrees latitude, and for
a CQL2 spatial op under `or` or `not`.

External datasets are registered and read on `PTOLEMY_EXTERNAL_DATABASE_URL`,
never on `DATABASE_URL`. Unset, registration answers `400` and an external read
`409`, both naming the variable, and the ArcGIS facade its usual internal error.
Give it a role with `SELECT` on the relations you register and nothing else,
so PostgreSQL enforces the read-only part and the role cannot read Ptolemy's
own tables. It can be the database Ptolemy runs on:

```bash
psql yourdb -c "CREATE ROLE ptolemy_ro LOGIN PASSWORD '...'"
psql yourdb -c "GRANT CONNECT ON DATABASE yourdb TO ptolemy_ro"
psql yourdb -c "GRANT USAGE ON SCHEMA public TO ptolemy_ro"
psql yourdb -c "GRANT SELECT ON public.parcels TO ptolemy_ro"
```

## Access control

With auth on, a request needs:

- no token for `GET`, `HEAD` and `OPTIONS`, and for the query POSTs:
  `features/intersects`, `features/within`, `features/filter`, the point cloud
  `query` and `profile`, and the FeatureServer `query`, `queryAttachments` and
  `extractChanges`
- any valid token for `/permissions`, `/api/v1/workspaces`,
  `/api/v1/projects` and `/api/v1/invitations/accept`
- role `admin` for webhooks, audit, `/metrics`, a dataset's event history,
  every PostGIS Topology route except `validate`, and registering an external
  dataset
- role `editor` or `admin` for everything else

Per-dataset grants and dataset visibility then decide which data a request may
touch. `PTOLEMY_AUTH_DISABLED=true` turns off both layers.

With auth on, attribution fields (`author`, `created_by`, `granted_by`) come
from the token subject and the request body value is ignored.

A JWT with an empty `sub`, with a `geolang_use`, `agora_use` or `aud` claim, with a
`name` that is not a string, or a platform token with no string `role`, is
invalid. A `token_use` of JSON null counts as a `token_use` claim and is invalid
too. An invalid JWT with no `token_use` claim
is anonymous on a route that needs no token. Every other invalid JWT is `401`,
or HTTP `200` with `error.code` `498` in the body under `/arcgis/rest/services`.

### Tool tokens and API keys

A token with `token_use: "tool"` carries a `scope` array and no `role`.
`ptolemy:read` passes a read and `ptolemy:write` a write. It is refused on every
admin-role route, on `/api/v1/workspaces`, `/api/v1/projects`,
`/api/v1/invitations/accept`, `/api/v1/datasets/{id}/project`,
`/api/v1/datasets/network`, `/api/v1/datasets/roads` and `DELETE
/api/v1/datasets/{id}`, so a delegated agent can use its subject's grants but
cannot hand a project a grant or delete a dataset. A token
with both `role` and `token_use`, or an unknown `token_use`, is refused. Missing
scope is `403`.

`ptolemy:arcgis-delta` is the only scope that may send
`"skip_calculation_rules": true` on `POST /api/v1/branches/{id}/commit` and
`POST /api/v1/checks`, see [Attribute rules](#attribute-rules). The token still
needs `ptolemy:write` and a write grant. Every other caller that sets the flag,
an admin role token and an API key included, gets `403`, and so does every
caller with auth off.

An API key from `ptolemy api-key create` is sent as
`Authorization: Bearer ptk_...`. Its subject is `apikey:<row id>` and it runs
with the role stored on the row. `create` and `list` print the subject as the
user id, and a [grant](#grants) takes it unchanged as `user_id`.

### Grants

Grants are rows in `dataset_permissions` and `branch_permissions`, one per user
per scope, with permission `read`, `write` or `admin`. A dataset attached to a
project also grants by project role: `viewer` reads, `editor` writes, `owner`
administers. The stronger of the explicit grant and the project role applies.

The `/permissions` routes admit an instance `admin`, an `admin` grant on the
dataset, or the `owner` of the dataset's project, and that covers the dataset's
branches too. Anyone else gets `403`, or `404` for a private dataset they cannot
read. A branch-level `admin` grant does not let its holder manage grants.

Revoking a dataset's last `admin` row is refused for everyone, including
instance admins and a project owner, so grant a replacement first. Revoking the
last row of any other kind is allowed and leaves the dataset denying writes.

`/permissions/{user}/check?required=read|write|admin` answers with the same
rules the write and read checks use.

### Writes

Commit, batch commit, commit to several branches, every merge, imports, QGIS push, WFS transaction, sync
push, branch creation, repair and compaction check:

1. An `admin` role token passes.
2. If the target branch has permission rows, the caller needs `write` or
   `admin` on that branch. A dataset grant does not reach into it.
3. Otherwise the caller needs `write` or `admin` on the dataset, as a row or
   through its project.

Denial is `403`. Creating a dataset with auth on grants its creator `admin`. So
does `ptolemy dataset create`, to the user id in `--created-by`. A dataset
created through the API with auth off gets no grant. A dataset with no rows and
no project is writable by instance admins only, and readable by them only when
it is private.
Compute-only POSTs, such as geoprocessing, 3D, network analysis and similarity
search, need the `editor` role and no grant.

### Dataset visibility

Each dataset is `private` (the default) or `public`. Set it on create or with
`PATCH /api/v1/datasets/{id}` as an instance admin, a dataset admin or the
project owner.

A `private` dataset's content and everything derived from it (features,
queries, OGC items, exports, tiles, history, diff, H3, similarity, QGIS,
geoprocessing, analytics, sync pull and the vertical listings) needs an
instance admin token, any grant on the dataset or one of its branches, or any
role on its project. Otherwise it answers `404`, so ids cannot be probed. An id
that does not exist answers the same `404`, in the path or in the query parameters
`dataset_id`, `branch_id`, `branch` and `since_changeset`.
External datasets are covered the same way. Listings leave it out: `/api/v1/datasets`,
`/api/v1/catalog/search`, `/api/v1/ogc/collections`, `/api/v1/stac/collections`,
`/api/v1/stac/search`, `/arcgis/rest/services` and `/api/v1/qgis/datasets`.

### Deleting a dataset

`DELETE /api/v1/datasets/{id}` deletes the dataset with everything in it, in one
transaction: branches, history, features, networks, roads, rasters, files,
reviews, rules, checks, webhooks, events and grants, and the relationship
classes and covering topology rules of other datasets that name it. It needs
what changing the visibility needs. Anyone else gets `403`, or `404` for a private
dataset they cannot read. An external dataset answers `409`. The audit log keeps
the request.

A dataset with over 2,000,000 stored rows, counting every version of its features,
is refused with `409`.

### Published datasets

`/api/v1/catalog/search` returns published datasets only. Publishing needs write
access, a `license`, `license_url` and `attribution` in the dataset's metadata,
and at least one feature with a geometry on `main`. It stores the coverage
rectangle, the feature count and the time, and leaves visibility alone, so a
published private dataset is found only by callers who can read it.

```bash
curl -X PUT "$PTOLEMY/api/v1/datasets/$DATASET/metadata" -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' -d '{"description": "Property boundaries with zoning",
  "license": "Open Government Licence – Toronto",
  "license_url": "https://open.toronto.ca/open-data-licence/",
  "attribution": "Contains information licensed under the Open Government Licence – Toronto"}'
curl -X POST "$PTOLEMY/api/v1/datasets/$DATASET/listing" -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' -d '{"version": "2026-12-22"}'
curl "$PTOLEMY/api/v1/catalog/search?q=toronto+zoning&bbox=-79.5,43.6,-79.3,43.7"
```

Every word in `q` must appear in the name, description, keywords or
attribution. `bbox` is `west,south,east,north` in degrees and keeps datasets
whose rectangle overlaps it. West greater than east crosses the antimeridian.
Results are sorted by name, 50 unless `limit` says otherwise, 200 at most.
`changed_since_version` is true once `main` has a newer commit than the
published one, and publishing again updates the listing.

## Workspaces and projects

`/api/v1/workspaces` holds workspaces, `/api/v1/workspaces/{id}/projects` their
projects, and `/api/v1/projects` lists projects across the caller's
workspaces. Roles are `owner`, `editor` and `viewer`. Workspace membership is
inherited by its projects, a direct project membership grants that project
only, and the higher role wins. Owners manage members and invitations and
delete. Editors update metadata and create projects. Viewers read.

Invitations are created at `/api/v1/workspaces/{id}/invitations` or
`/api/v1/projects/{id}/invitations`, grant `editor` or `viewer`, expire, and are
accepted by an authenticated caller at `POST /api/v1/invitations/accept`. The
token is returned once at creation and stored as a SHA-256 hash.

With `SMTP_URL`, `SMTP_FROM` and `PUBLIC_BASE_URL` set, the create body takes an
optional `email` and the reply carries `email: {"status": "sent"}` or
`{"status": "failed", "error": ...}` beside the token. Sending happens on the
request. With any of the three unset, `email` is a 400 and
`GET /api/v1/capabilities` answers `{"email_configured": false}`.

Agora applies these roles to a document linked to a project: `viewer` reads,
`editor` and `owner` edit. The grant is combined with the document's members
table, and the wider of the two applies. Agora needs `PTOLEMY_URL` set for this,
see its README.

### Project state and attachments

`GET` and `PUT /api/v1/projects/{id}/state/{key}` store one JSON value per key,
up to 5 MB. Both answer `{value, updated_at, updated_by}`. A write with
`?expected_updated_at=` set to the `updated_at` the caller read, or to `none` for
a key nobody has set, answers `409` when the key has changed since. Without it
the last write wins.
ViewTopia keeps its map under `map` and its dashboards under `dashboards`.

`/api/v1/projects/{id}/attachments` holds the files that state refers to, up to
32 MiB per upload. Viewers read, editors write. `/api/v1/attachments/{id}`
refuses a project attachment.

### Datasets in projects

`PUT /api/v1/datasets/{id}/project` with `{"project_id": "..."}` attaches a
dataset to one project, and `DELETE` detaches it. Attaching needs an `admin`
grant on the dataset and `editor` or `owner` on the destination project, and
asks nothing of the project it leaves. Detaching needs either one. A project the
caller is not in answers `404`. `expected_project_id` in the body answers `409`
if the dataset moved since the caller read it.

Attaching makes the dataset `private` unless it was already in that project.
Detaching leaves it `private`. Project roles join the dataset scope only, so a
branch with its own rows still decides its own writes. An external dataset
cannot be attached. `project_id` is on every dataset read and ignored on create.

## Networks and roads in one request

`POST /api/v1/datasets/network` creates a private dataset, its `main` branch with
the lines, and a network with its junctions and edges, all or nothing:

```json
{
  "dataset": {"name": "Water mains", "created_by": "ada", "attribution": "City of Example", "project_id": null},
  "junctions": [[-79.4, 43.65], [-79.39, 43.65]],
  "edges": [
    {"from": 0, "to": 1, "cost": 806.6, "geometry_wkb_hex": "0102...", "properties": {"name": "main"}}
  ]
}
```

`from` and `to` are positions in `junctions`, counted from 0. `POST
/api/v1/datasets/roads` takes the same `dataset` and `"roads": [{"name",
"geometry_wkb_hex"}]`, and measures each road from its first position. Both
answer `201` with the dataset. `attribution` and `project_id` are optional, and a
project needs `editor` or `owner` on it.

A request takes up to 50,000 edges or 500 roads, and 60 MB. Two of these requests
and dataset deletions run at once, and one more answers `409`.

## Dataset schema

`PUT /api/v1/datasets/{id}/schema` sets typed fields with `required`,
`allowed_values`, `min`, `max` and `domain`, the name of a domain of the same
dataset. A `date` field holds RFC 3339 text, and its `min` and `max` are RFC 3339
too. `geometry_rules` takes `allowed_types` (WKB type names), `bounds` in
EPSG:4326 and `max_vertices`.

Every write checks each inserted or updated feature against the schema, the
dataset's `geometry_type`, its domains and its subtypes: branch commit, batch
commit, merge, conflict resolution, GeoJSON and CSV import, sync push, the QGIS
writes, ArcGIS `applyEdits`, repair, incidents and the CLI. An update is checked
with its omitted geometry and properties filled from the branch. One broken rule
refuses the whole write with 422, one line per violation:
`feature <uuid>: <rule>: <message>`. ArcGIS answers it as Esri error code 400.
A geometry with collections nested more than 32 deep is refused under the rule
`geometry_type`, and with 400 by the other routes that take WKB.

Creating a dataset needs a `geometry_type` from the table below, in lowercase.
A missing one answers 422 and an unknown one answers 400.

| `geometry_type` | Accepted geometries |
|---|---|
| `point` | Point |
| `multipoint` | MultiPoint |
| `linestring`, `multilinestring` | LineString, MultiLineString |
| `polygon`, `multipolygon` | Polygon, MultiPolygon |
| `geometrycollection` | GeometryCollection |
| `geometry` | any |

`native_srid` or `native_crs_wkt`, at most one, sets the dataset's native CRS,
the CRS attribute rules compute in. Neither means EPSG:4326. `srid` keeps its
meaning.

`source_catalog_id` is the UUID of the class the dataset was loaded from: the
`GDB_Items` UUID of a geodatabase class, or the `catalogID` of a service
layer. Dataset names and `source_catalog_id` are unique per creator, and a second
use by the same creator answers 409. `FeatureSetByName` finds a dataset by
`source_catalog_id`. `GET /api/v1/datasets/{id}` returns it.

A domain is `coded_value` (`coded_values` as `[{"code", "name"}]`) or `range`
(`range_min` and `range_max`, or `range_min_date` and `range_max_date` for a
`date` domain). Integer and float codes compare as numbers. A field's domain is
its subtype's `domain_assignments` entry when there is one, else its own
`domain`. Null passes every domain.

Subtypes of one dataset all read one `subtype_field`, and its value must be one
of their codes. The first subtype must set `is_default`. An insert that leaves
the subtype field out gets the default subtype, and every key of the subtype's
`default_values` the insert does not have. Updates get no defaults.

Setting a schema or creating a subtype checks the live features of every branch
first, and answers 409 listing `branch <uuid>: feature <uuid>: ...` for each one
that breaks it. Deleting a domain a field or subtype uses, or the default subtype
while others exist, or a subtype a topology rule names, answers 409. Schemas and subtypes stored before migration 043
were never checked: `GET /api/v1/branches/{id}/quality` lists the features that
break the rules, and each must be fixed in its next edit.

The check routes run edits through every check without writing anything. `POST
/api/v1/checks` answers an id. `POST /api/v1/checks/{id}/edits` with
`{"branch_id", "operations"}`, in the branch commit's operation shape, appends
edits and can be called any number of times for any branches. `POST
/api/v1/checks/{id}/run` locks every named branch, applies the edits in the
order they arrived, answers `{"violations": [{"branch_id", "feature_id",
"field", "rule", "message"}]}`, rolls back and deletes the check. Edits to one
branch are visible to the checks of later branches. Checks older than a day are
deleted when the next one is created. `POST /api/v1/checks/{id}/topology-rules`
takes an array of topology rule bodies, each with a `dataset_id`. The run checks
each one over every feature of its dataset on each branch the check edits, so a
check that inserts a new dataset's source features finds the overlaps in the
source data. A rule for a dataset the check edits no branch of answers 409,
unless it has a `branch_id`. Then the run checks that stored branch, without an
edit and without a lock, so commits to it go on meanwhile. A check answers only
the caller who created it, anyone else gets 404.
A stored branch is checked up to 100,000 features, and two such checks run at
once. More answer 409, and so does a check that passes the statement timeout.

### Topology rules

`POST /api/v1/datasets/{id}/topology-rules` takes `{"rule", "tolerance",
"tolerance_srid" or "tolerance_crs_wkt", "subtype_code", "covering_dataset_id",
"covering_subtype_code"}`. Every write checks the features it inserts, updates
or deletes, and refuses with 422 in the same lines as the schema checks.

| `rule` | ArcGIS rule | Fails when |
|---|---|---|
| `polygons_must_not_overlap` | Must Not Overlap | two polygons share area |
| `polygons_must_not_have_gaps` | Must Not Have Gaps | the union of the polygons has a hole, a hole inside one polygon included |
| `must_be_covered_by_feature` | Must Be Covered By | a polygon is not inside a single covering polygon |
| `must_be_covered_by_dataset` | Must Be Covered By Feature Class Of | a polygon is not inside the union of the covering polygons |
| `lines_must_not_self_intersect` | Must Not Self-Intersect | a line is not simple |
| `lines_must_not_have_dangles` | Must Not Have Dangles | a line end touches no other line |
| `line_endpoints_must_be_covered_by` | Endpoint Must Be Covered By | a line end has no covering point on it |

The three covering rules need `covering_dataset_id`, and the others refuse it.
The covering features are read from the covering dataset's `main`, whatever
branch is written. A commit to that `main` checks the covered features on every
branch of the covered dataset, and the message ends with `on branch <uuid>`.
A covering dataset with no `main` refuses the write with 409. `subtype_code`
and `covering_subtype_code` limit each side to one subtype.

Creating a rule needs a write grant on the covering dataset as well, since the
rule refuses commits to it. A write grant on either dataset is enough to delete
the rule, so the covering dataset's writers can end it after its creator loses
theirs. A refusal shows no id of a dataset the caller cannot read. When the
covered dataset is hidden, it names the rule's id and the first feature the
commit updates or deletes.

`tolerance` is in the units of the CRS named by exactly one of `tolerance_srid`
and `tolerance_crs_wkt`, and every check runs in that CRS. A feature's
`native_geometry` is used as stored when its CRS is the rule's, otherwise its
EPSG:4326 geometry is transformed with projicio. An overlap or gap counts when
it is still there after a negative buffer of `tolerance`, a polygon is covered
by the covering geometry buffered by `tolerance`, and a line end connects within
`tolerance`. Self-intersection is always exact. A tolerance of 0 makes every
check exact.

Creating a rule refuses the wrong geometry family on either side, an unknown
subtype code and a CRS projicio cannot read with 409, then checks every branch
of the dataset and answers 409 listing the features that break it. A duplicate
rule answers 409. Ptolemy stores no topology errors and no exceptions.

A gap is reported against the edited feature nearest to it, with a point inside
it in EPSG:4326. A polygon that closes a ring of polygons leaves a gap too. The
search for that ring loads the polygons in a growing window around the edit, up
to 20,000 in one commit, and a longer ring is not seen. A check with the rule
sent to `/checks/{id}/topology-rules` reads the whole branch and sees it.
Deleting a line checks the ends of other lines near it only, not their far ends.

### Attribute rules

`POST /api/v1/datasets/{id}/attribute-rules` takes `{"name", "rule_type",
"trigger_event", "field_name", "expression", "error_message", "enabled",
"execution_order", "subtype_codes", "triggering_fields", "is_editable",
"error_number", "severity", "description", "batch"}`, the properties ArcGIS's
Add Attribute Rule tool sets. `rule_type` is `calculation`, `constraint` or
`validation`. `trigger_event` is a comma-separated subset of `insert`, `update`
and `delete`, and empty for a batch rule. A validation rule needs `"batch":
true`, a constraint rule cannot have it, and a calculation rule may. Constraint
and validation rules need `error_message`. Names are unique per dataset.

`expression` is Arcade. Creating a rule, and `PUT /api/v1/attribute-rules/{id}`
with a new expression or `"enabled": true`, answers 400 for an expression that
does not parse, with line and column, or that uses a name outside the subset
below. An enabled constraint rule is then evaluated over the live features of
every branch, as an update, or as an insert for an insert-only rule, and
answers 409 listing those it refuses. Migration 046 disabled every rule stored
before it, so each has to be enabled again through `PUT`.

On every write, for each inserted, updated or deleted feature, the dataset's
enabled calculation and constraint rules run when `trigger_event` names the
operation, `subtype_codes` is null or holds the feature's subtype code, and, on
an update, `triggering_fields` is null or names a property that changed. They
run by `execution_order`, then id. Calculation rules run after subtype defaults
and before the schema and domain checks, so a calculated value that breaks a
domain is refused. Constraint rules run after those checks. A calculation rule
with `"is_editable": false` refuses an update that sends its `field_name` with
a value other than the stored one, whatever triggers the rule. A merge accepts
the source branch's value too, so a custom conflict resolution cannot set
another. A merge runs no attribute rules on a feature it leaves as the target
branch has it. Batch rules never run on a write or a check.

| Global | Value |
|---|---|
| `$feature` | the feature after defaults and earlier calculation rules, the stored feature on delete |
| `$originalFeature` | the stored feature on update and delete, null on insert |
| `$editcontext.editType` | `INSERT`, `UPDATE` or `DELETE` |
| `$editcontext.editTag` | `""` |
| `$featureSet` | the feature's own dataset on the branch being written |
| `$datastore` | the datasets in the rule dataset's project, or the rule dataset alone when it is in none |

Feature attributes are the feature's properties, read without regard to case.
Reading a property the feature does not have raises, so use `?.` or
`DefaultValue($feature, "name", fallback)`. `GlobalID` is the feature id as
`{UPPERCASE-UUID}`.

What a rule returns:

| Rule | Return | Effect |
|---|---|---|
| calculation | Number, Text, Date, DateOnly, Time or `{"result": value}` | written to `field_name` |
| calculation | `{"result": {"attributes": {..}, "geometry": g}}` | writes the named attributes and the geometry, no `field_name` needed |
| calculation | `{"errorMessage": "..."}` | refuses the write with that text |
| constraint | `true` | passes |
| constraint | `false` | refuses the write with `error_message` |
| constraint | `{"errorMessage": "..."}` | refuses the write with that text |

A refusal is a 422 line `feature <uuid>: <rule name>: <message>`, as for the
schema checks, and so is an expression that raises. A calculation result with
`edit`, `calculationRequired` or `validationRequired` is refused. A calculation
rule on a delete can only refuse. A whole Number written to an `integer` field
is stored as a JSON integer. A Date is stored as RFC 3339 text in UTC.

Geometries are in the dataset's native CRS: the version's `native_geometry`
when it is in that CRS, otherwise its EPSG:4326 geometry transformed with
projicio. `Area`, `Length`, `Distance`, `Buffer` and the other planar functions
use the native CRS's units when no unit is given, degrees for EPSG:4326. With a
unit they convert from the length unit of the geometry's CRS, or of the
dataset's CRS for a geometry with no `spatialReference`. The `Geodetic`
functions compute on the ellipsoid, in metres when no unit is given. A geometry a calculation rule returns is
stored as the native geometry and transformed to EPSG:4326. Each geometry
function runs as one PostGIS statement.

A FeatureSet read runs on the write's transaction. The rule's own dataset is
read on the branch being written, with the write's earlier operations applied:
a rule sees the features inserted before it in the same commit, and the feature
it runs on in its stored state, or not at all on insert. Any other dataset is
read on its `main`, whatever branch the rule's dataset is written on, and a
dataset with no `main` refuses the write. A check also sees its own edits to
another dataset's `main`. An external dataset is read through the external
pool, outside the transaction. When a new constraint rule is checked over
stored features as an insert, `$featureSet` leaves out the feature being
checked, as a real insert does.

`FeatureSetByName($datastore, title, fields, includeGeometry)` finds the
dataset by `source_catalog_id` when the title is a UUID in braces, as ArcGIS
writes it, and by name otherwise. Two matches in the project refuse the write.
`FeatureSetByRelationshipName($feature,
name, fields, includeGeometry)` finds the relationship class by name with the
feature's dataset on either side, and reads the rows the class relates to the
feature, see [Relationship classes](#relationship-classes).

Creating or changing a rule needs read access to every dataset its expression
can read through these two functions, mapping datasets included, else it
answers 403. A name that is not a string literal, and a function passed as a
callback, count as every dataset of the project or every relationship class. An
edit that runs the rule needs no such access. A dataset or a class that gets a
name in the expression after the rule is saved is not checked until the rule is
changed.

`Filter` takes an SQL-92 condition in the grammar of the ArcGIS `where`
parameter, and `@name` in it binds the Arcade variable of that name as one
value, so `Filter($featureSet, "asset_id = @id")` with `var id =
$feature.asset_id` is safe whatever the id holds. `OrderBy` takes
`field [ASC|DESC], ...`. `Filter`, `FilterBySubtypeCode`, `OrderBy`, `Top` and
the spatial functions run no SQL. `First`, `Count`, `Distinct`, the statistics
and `for` loops each run one statement. A step after `Top` reads only the rows
`Top` keeps, and at most 32 such steps can follow each other. A spatial function
given a FeatureSet
compares in EPSG:4326, after transforming the geometry from the native CRS.

`"skip_calculation_rules": true` on a commit or a check skips the calculation
rules and keeps the values sent, for deltas ArcGIS already calculated. It needs
the `ptolemy:arcgis-delta` scope, see
[Tool tokens and API keys](#tool-tokens-and-api-keys).

The Arcade subset, from Esri's
[function reference](https://developers.arcgis.com/arcade/function-reference/):

| Family | Supported | Left out |
|---|---|---|
| Logical | Boolean, Decode, DefaultValue, Equals, IIf, IsEmpty, IsNan, TypeOf, When | none |
| Math | Abs, Acos, Asin, Atan, Atan2, Average, Ceil, Constrain, Cos, Exp, Floor, Log, Max, Mean, Min, Number, Pow, Product, Random, Round, Sign, Sin, Sqrt, Stdev, Sum, Tan, Variance | Hash |
| Text | Concatenate, Count, Find, FromCharCode, FromCodePoint, Guid, Left, Lower, Mid, Proper, Replace, Right, Split, StandardizeGuid, Text, ToCharCode, ToCodePoint, ToHex, Trim, Upper, UrlEncode | StandardizeFilename |
| Date | Date, DateAdd, DateDiff, DateOnly, Day, Hour, ISOMonth, ISOWeek, ISOWeekday, ISOYear, Millisecond, Minute, Month, Now, Second, Time, Timestamp, Today, ToUTC, Week, Weekday, Year | ChangeTimeZone, TimeZone, TimeZoneOffset, ToLocal |
| Array | All, Any, Array, Back, Count, DefaultValue, Distinct, Erase, Filter, First, Front, HasValue, Includes, IndexOf, Insert, Map, None, Pop, Push, Reduce, Resize, Reverse, Slice, Sort, Splice, Top | none |
| Dictionary | Count, DefaultValue, Dictionary, Erase, FromJSON, GetKeys, GetValues, HasKey, HasValue, Insert | none |
| Feature | DefaultValue, Domain, DomainCode, DomainName, Expects, Feature, HasKey, HasValue, Schema, SubtypeCode, SubtypeName, Subtypes | FeatureInFilter, GdbVersion, TimeReceived |
| FeatureSet | FeatureSetByName, FeatureSetByRelationshipName, Filter, FilterBySubtypeCode, OrderBy, Top, First, Count, Distinct, Sum, Min, Max, Average, Mean, Stdev, Variance, Intersects, Contains, Within, Touches, Crosses, Overlaps, EnvelopeIntersects, Expects, and Schema, Domain, DomainName, DomainCode and Subtypes of a FeatureSet | FeatureSetById, FeatureSetByAssociation, FeatureSetByRelationshipClass, FeatureSetByPortalItem, FeatureSet, GetFeatureSet, GetFeatureSetInfo, GroupBy, GdbVersion, GetUser, Attachments |
| Geometry | Angle, Area, AreaGeodetic, Bearing, Buffer, BufferGeodetic, Centroid, Clip, Contains, ConvexHull, Crosses, Cut, Densify, DensifyGeodetic, Difference, Disjoint, Distance, DistanceGeodetic, EnvelopeIntersects, Equals, Extent, Generalize, Geometry, Intersection, Intersects, IsSelfIntersecting, IsSimple, Length, LengthGeodetic, MultiPartToSinglePart, Multipoint, Overlaps, Point, Polygon, Polyline, Relate, Simplify, SymmetricDifference, Touches, Union, Within | ConvertDirection, DistanceToCoordinate, Length3D, MeasureToCoordinate, NearestCoordinate, NearestVertex, Offset, PointToCoordinate, RingIsClockwise, Rotate, SetGeometry |

The Debugging, Enterprise, AI, Portal, Track, Knowledge graph, Pixel and Voxel
families are left out, as is the Database bundle (`NextSequenceValue`). So are
the Attachment, Portal, KnowledgeGraph, Pixel and Voxel types.

Where the subset differs from ArcGIS:

- Every Date is in UTC. `Now` and `Today` read the commit's time, the same for
  every rule in one commit.
- Text functions count Unicode characters, not UTF-16 units.
- `Round` rounds half up. `Stdev` and `Variance` use the population form.
- `TypeOf(null)` is `""`. `Domain`, `DomainName`, `DomainCode`, `SubtypeCode`
  and `SubtypeName` answer null when there is no domain, no matching code or no
  subtypes.
- `Filter`, `Any`, `All` and `None` treat a result that is not a Boolean as
  false.
- `Cut` does not sort its pieces into left and right. `IsSimple` on a polygon is
  `ST_IsValid`.
- A planar function given a unit raises on a geographic CRS.
- A script stops with an error after 10 million loop steps, when it keeps more
  than 64 MiB of values, FeatureSet rows included, or when its calls and
  expressions nest deeper than 1000 levels. Source text nested deeper than 100
  levels does not parse, and a value nested deeper than 100 levels cannot be
  returned, copied or turned into text.
- `Do` in a date pattern is the day followed by `o`. Esri prints `Do`.
- A geometry in another spatial reference than the dataset's is not refused,
  where Esri's executor refuses one that differs from its own.
- The statistics of a FeatureSet take a field name of a numeric field. An SQL
  expression in its place is refused, and so is any field of a dataset with no
  schema, whose properties all read as text.
- `Distinct` reads its rows when it is called. Its answer takes `Count`,
  `First`, `Top` and `for` loops, and the other FeatureSet functions refuse it.
- `Expects` requests nothing: every attribute is always read.

### Validation and batch calculation

Batch rules run only when asked, over a branch's live features. Both routes
take `{"rule_ids": [..], "feature_ids": [..]}`, both optional, run the enabled
batch rules of the branch's dataset by `execution_order`, and need write access
on the branch. `$editcontext.editType` is `NA`, and `$originalFeature` is the
stored feature.

`POST /api/v1/branches/{id}/validate` runs the validation rules in one
transaction and answers `{"rules", "features", "errors"}`. A validation rule
returns what a constraint rule returns. A feature that fails gets an error row
for that rule, and one that passes, or is outside the rule's `subtype_codes`,
has its row deleted.

`POST /api/v1/branches/{id}/calculate` runs the calculation rules and commits
every feature whose values changed as one update commit, checked like any
other, so a value that breaks a domain refuses the whole run with a 422. The
update triggers the dataset's other calculation and constraint rules as an
edit would. A rule that returns `{"errorMessage": ".."}` or raises records an
error row, and that feature keeps all its values. It answers `{"changeset_id",
"rules", "features", "updated", "errors"}`, with a null `changeset_id` when no
value changed. A commit to the branch after the run started refuses it with a
409.

An error row holds the rule, the feature, the `feature_version_id` it was found
on, the message, the rule's `error_number` and `severity`, the feature's
geometry, and `is_exception`. A run replaces the row's message, version and
geometry and keeps `is_exception`. Commits leave rows alone, so a row whose
feature was edited or deleted since reads `"current": false` until the next run.
Every run deletes its rules' rows for features that are no longer on the branch,
also when `feature_ids` limits it to other features. Deleting
a rule or a branch deletes its rows, and a merge does not carry rows between
branches.

| Method | Path | Description |
|---|---|---|
| GET | `/api/v1/branches/{id}/rule-errors?rule_id=&feature_id=&exceptions=` | List error rows, each with `current` |
| PATCH | `/api/v1/rule-errors/{id}` | `{"is_exception": bool}`, as ArcGIS's Mark as Exception |
| DELETE | `/api/v1/rule-errors/{id}` | Delete one row |
| DELETE | `/api/v1/branches/{id}/rule-errors?rule_id=` | Delete the branch's rows, or one rule's |

## Relationship classes

A relationship class relates the features of an origin dataset to those of a
destination dataset by comparing two key fields. No pairs are stored, so an edit
to a key changes what is related.

`POST /api/v1/datasets/{id}/relationships` takes:

| Field | |
|---|---|
| `name`, `origin_dataset_id`, `destination_dataset_id` | required |
| `origin_primary_key` | the origin's key field. Left out, the key is the feature id |
| `origin_foreign_key` | the field that has the origin's key, on the destination, or on the mapping dataset when there is one |
| `mapping` | `{"dataset_id", "destination_primary_key", "destination_foreign_key"}`: a dataset with one row per related pair. `destination_foreign_key` is its field for the destination's key, and `destination_primary_key` is the destination's key field, the feature id when left out |
| `cardinality` | `one_to_one`, `one_to_many` (the default) or `many_to_many`, which needs a `mapping`. Nothing checks the features against it |
| `forward_label`, `backward_label` | returned with the related features |
| `is_composite` | stored and returned. Deleting an origin feature does not delete its related features |

Creating or deleting a class needs a write grant on each of its datasets, the
mapping dataset included. A key that is not a field of the dataset's schema
answers 400. A dataset without a schema takes any key.

Keys are equal when their values are. A whole number equals the same number as
text, so `5`, `5.0` and `"5"` are one key and `"007"` is another. A GUID equals
itself with or without braces, in either case. A null or missing key relates to
nothing.

`GET /api/v1/features/{id}/related?branch_id={branch}` answers
`{"forward": [..], "backward": [..]}`, each row with `feature_id`, `dataset_id`,
`class` and `label`. `forward` is from an origin to its destinations.
`direction=forward` or `backward` asks for one of them. The feature is read on
the given branch, and so is the rest of its own dataset. The other datasets are
read on their `main`, and one with no `main` answers 409.

A class with a dataset the caller cannot read, the mapping dataset included, is
left out of this answer and of `GET /api/v1/datasets/{id}/relationships`.

A key is looked up through a GIN index on `feature_versions.properties`, so the
dataset is not scanned. The branch's commits are walked, as on every other read.

## Audit log

Every mutation that answered 2xx writes one row: token subject, method, matched
route, the dataset or branch the write check used, request path and time. Reads
are not recorded, and neither is the query string, which on the ArcGIS routes
carries a token. `GET /api/v1/audit?limit=&actor=` reads it, admin only. The row
is written after the response, so a failed insert is logged and the write
stands. `ip_address` is always empty.

## Webhooks

`POST /api/v1/datasets/{id}/webhooks` subscribes a URL to a dataset's events,
admin only. `events` selects types and an empty array takes all:

| Event | Raised by |
|-------|-----------|
| `commit` | a commit on any branch of the dataset |
| `merge` | the merge commit a three-way merge lands |
| `branch_created` | a new branch |
| `schema_changed` | `PUT /api/v1/datasets/{id}/schema` |

`POST /api/v1/datasets/{id}/events` emits a custom type and refuses those four
with 400.

The event and one delivery per matching subscription are written in the
transaction of the change that raised them. A worker started by `serve` posts
each with `X-Ptolemy-Event`, `X-Ptolemy-Delivery` and, when the subscription has
a `secret`, `X-Ptolemy-Signature: sha256=<hmac>` over the exact body. It retries
with a doubling backoff, five attempts in all, and then leaves the row with its
last error. No endpoint returns the secret.

Subscribing answers 400 for a URL that is not http or https, or whose host
resolves to a loopback, private, link-local or other non-public address. Each
delivery attempt resolves the host again and connects to a public address it
found, so a host that later moves to a private address records a failed attempt
and sends nothing. Set `PTOLEMY_WEBHOOK_ALLOW_PRIVATE_HOSTS=true` for a receiver
on a local network. Delivery follows no redirects, so a 3xx answer counts as a
failed attempt, and it ignores `HTTP_PROXY` and `HTTPS_PROXY`.

The worker polls the queue every 5 seconds. After 10 minutes with nothing to
send it polls every 30 minutes, so the first delivery after a quiet period can
wait up to 30 minutes. Any delivery returns it to the 5 second poll.

Once an hour the worker deletes deliveries settled more than
`PTOLEMY_EVENTS_RETENTION_DAYS` ago, then events no pending delivery needs, in
bounded batches.

## ArcGIS FeatureServer

Point an Esri client at `/arcgis/rest/services`. Each dataset is a single-layer
service named by its name or uuid, the layer id is always 0, and every request
runs on `main`. When several datasets the caller can read share a name, the
oldest has the name and the catalog lists the others by uuid. Visibility applies
as on the other read routes. Datasets whose `geometry_type` is `geometry` or `geometry_collection` are not served. The
routes answer permissive CORS.

### Query

- `where` in the SQL-92 subset Esri clients send: comparisons, `IN`, `LIKE`,
  `BETWEEN`, `IS NULL`, boolean logic and `DATE` literals
- `objectIds`, `outFields`, `returnGeometry`, `returnCountOnly`, `returnIdsOnly`
- `orderByFields` over any field, `ASC` or `DESC`
- `resultOffset` and `resultRecordCount`, with `exceededTransferLimit`
- `esriGeometryEnvelope` with `esriSpatialRelIntersects`
- `inSR` and `outSR` as 4326 or Web Mercator (3857 or 102100)
- `f=json`, `f=pjson` or `f=geojson`
- `returnDistinctValues`, which needs `outFields` to name its fields
- `outStatistics` with `groupByFieldsForStatistics`: `count`, `sum`, `min`,
  `max`, `avg`, `stddev` and `var`
- `having` or `havingClause`, which needs both of the above and names
  aggregates, e.g. `COUNT(houses) > 1000 AND AVG(pop) >= 20`. An aggregate
  need not be in `outStatistics`. `COUNT(*)` counts rows, `COUNT(field)` non-null
  values. A grouped field name or an `outStatisticFieldName` also works.
  Ordering and paging apply after it.

Distinct and grouped answers carry attributes and no geometry, page like rows,
take `orderByFields` over their own columns, and carry an object id only when
`outFields` names it. A parameter the facade cannot honor is refused, as HTTP
200 with an `{"error": {...}}` body.

### Edits and attachments

`applyEdits` makes the batch one commit on `main`, and any failure refuses all
of it. Only a layer with a real integer `objectid` field takes edits. A `date`
field is `esriFieldTypeDate`, read and written as epoch milliseconds.

Attachments: per-feature list and download, `queryAttachments`, and multipart
`addAttachment`, `updateAttachment` and `deleteAttachments` up to 32 MiB, the
writes gated like `applyEdits`. A delete sets `deleted_at` and keeps the bytes,
and every read, here and under `/api/v1`, skips deleted rows.

A layer with an `objectid` also publishes a virtual `globalid` field
(`esriFieldTypeGlobalID`, named by `globalIdField`): the feature uuid in upper
case in braces. `outFields` and `where` (`=` and `IN`, braces and case optional)
accept it. `applyEdits` drops a client-supplied `globalid`.

### Credentials

`Authorization: Bearer <jwt>` first, then `X-Esri-Authorization: Bearer <jwt>`,
which verne sends, then a `token` query parameter for a browser client that can
send no header. The last two are read under `/arcgis/rest/services` only and
carry the same grants. The request log redacts `token`.

### extractChanges

A layer's generation is the epoch milliseconds of the newest of the head
changeset's time and the times attachments on `main` were created or deleted, or
0 for an empty branch. An attachment upload commits no changeset, which is why
the generation is a time and not a commit count. The service root lists
`ChangeTracking` and publishes `changeTrackingInfo.layerServerGens`.

`POST extractChanges` with `layers=0` and
`layerServerGens=[{"id": 0, "serverGen": <n>}]` answers a `statusUrl`, whose
first answer is `Completed` with a `resultUrl`. The change file lists the object
ids added, updated and deleted in the window `(<n>, generation at submit]`,
which is the diff from the newest changeset at or before `<n>` to the head at
submit. Its generation opens the next window. The job id encodes the request,
nothing is stored, and a job id this service did not issue is refused.

A generation below the layer's first commit or ahead of its current one is refused
with a message to extract the layer in full. Change files carry object ids and
no geometry, so fetch rows through `/query`. Refused by name: `dataFormat=sqlite`,
the positional `serverGens` form, and `returnInserts`, `returnUpdates` or
`returnDeletes` set to `false`. A layer without a real `objectid`, and an
external dataset, publish no change tracking.

Attachment changes use the same window. One created inside it and still present
is an add with `attachmentId`, `globalId`, `parentGlobalId`, `contentType`,
`name`, `size` and an absolute `url`. One present at the start and deleted
inside it is a global id in `deleteIds`. One created and deleted inside it is in
neither. `updates` is always empty, since replacing an attachment is a delete
and an upload.

### Symbology

Layer metadata carries `drawingInfo` when the dataset has a symbology rule whose
symbol is tagged `{"format": "esri-drawing-info"}`, which verne writes when it
migrates a hosted feature layer. It is served back verbatim.

`GET /api/v1/datasets/{id}/style` translates that document into Mapbox GL
layers. `source` and `sourceLayer` are query parameters, `losses` lists what
did not translate, and `images` holds the bitmaps picture symbols use, keyed by
name, each with a `data_uri`, `width` and `height` in CSS pixels, to register
before the layers draw.

## API Endpoints

A key a route does not declare is refused: `422` in a JSON body, `400` in a
query string, naming the key. Exempt are
`/api/v1/ogc/collections/{id}/items` and `/api/v1/stac/search`, whose callers
are outside this codebase.

### Routes

| Method | Path | Description |
|--------|------|-------------|
| GET | `/api/v1/health` | Health check |
| GET | `/api/v1/healthz` | Liveness, 200 as soon as the process is up |
| GET | `/api/v1/readyz` | Readiness, 200 once the database answers |
| GET | `/api/v1/capabilities` | What this deployment can do, currently `email_configured` |
| GET POST | `/api/v1/workspaces` | List or create workspaces |
| GET PUT DELETE | `/api/v1/workspaces/{id}` | Read, update, or delete a workspace |
| GET | `/api/v1/workspaces/{id}/members` | List workspace members, owner only |
| PUT DELETE | `/api/v1/workspaces/{workspace_id}/members/{user_id}` | Set or remove a workspace member |
| GET POST | `/api/v1/workspaces/{id}/projects` | List or create projects in a workspace |
| GET POST | `/api/v1/workspaces/{id}/invitations` | List or create workspace invitations |
| DELETE | `/api/v1/workspaces/{workspace_id}/invitations/{invitation_id}` | Revoke a workspace invitation |
| GET | `/api/v1/projects` | List accessible projects |
| GET PUT DELETE | `/api/v1/projects/{id}` | Read, update, or delete a project |
| GET | `/api/v1/projects/{id}/members` | List project members, owner only |
| PUT DELETE | `/api/v1/projects/{project_id}/members/{user_id}` | Set or remove a project member |
| GET POST | `/api/v1/projects/{id}/invitations` | List or create project invitations |
| DELETE | `/api/v1/projects/{project_id}/invitations/{invitation_id}` | Revoke a project invitation |
| GET PUT | `/api/v1/projects/{id}/state/{key}` | Read or write one key of the project's shared state |
| GET POST | `/api/v1/projects/{id}/attachments` | List or upload the project's attachments |
| GET DELETE | `/api/v1/projects/{project_id}/attachments/{id}` | Download or delete one project attachment |
| POST | `/api/v1/invitations/accept` | Accept an invitation as the authenticated caller |
| GET | `/api/v1/datasets` | List datasets |
| POST | `/api/v1/datasets` | Create dataset, `geometry_type` is required |
| GET | `/api/v1/datasets/{id}` | Get dataset |
| PATCH | `/api/v1/datasets/{id}` | Set dataset visibility (dataset admin) |
| GET | `/api/v1/datasets/{id}/branches` | List branches |
| POST | `/api/v1/datasets/{id}/branches` | Create branch, optionally from `fork_from_branch`, a branch of the same dataset |
| GET | `/api/v1/branches/{id}` | Get branch |
| GET | `/api/v1/branches/{id}/history` | Last 100 changesets |
| GET | `/api/v1/branches/{id}/features` | List features, `cursor`, `limit` up to 10000, `valid_at` |
| GET | `/api/v1/branches/{id}/features/{feature_id}` | One live feature, geometry as hex WKB with its properties |
| GET | `/api/v1/branches/{id}/features/{feature_id}/native` | Pre-reprojection original geometry, exact |
| GET | `/api/v1/branches/{id}/features/bbox` | Spatial bbox filter |
| POST | `/api/v1/branches/{id}/features/intersects` | Spatial intersects filter |
| POST | `/api/v1/branches/{id}/features/within` | Spatial within filter |
| GET | `/api/v1/branches/{id}/features/count` | Feature count |
| GET | `/api/v1/branches/{id}/features/at?at=` | Features as of an RFC 3339 instant |
| GET | `/api/v1/branches/{id}/tiles/{z}/{x}/{y}` | MVT vector tiles |
| POST | `/api/v1/branches/{id}/commit` | Commit changes, checked against the dataset's rules |
| POST | `/api/v1/branches/{id}/batch` | Batch commit, checked the same way |
| POST | `/api/v1/commits` | Commit to several branches, all or none |
| POST | `/api/v1/checks` | Create a check of edits that is never written |
| POST | `/api/v1/checks/{id}/edits` | Append edits for one branch to a check |
| POST | `/api/v1/checks/{id}/topology-rules` | Add unstored topology rules to a check |
| POST | `/api/v1/checks/{id}/run` | Run a check, answer every violation, delete it |
| DELETE | `/api/v1/checks/{id}` | Delete a check that was not run |
| POST | `/api/v1/branches/{target}/merge/{source}` | Merge branches |
| GET | `/api/v1/diff/{from}/{to}` | Diff changesets |
| GET | `/api/v1/sync/pull` | Pull branch snapshot (full or incremental) |
| POST | `/api/v1/sync/push` | Push local edits to branch |
| GET | `/api/v1/sync/status` | Check if local is behind remote |
| GET | `/api/v1/reviews` | List merge requests |
| POST | `/api/v1/reviews` | Create merge request |
| GET | `/api/v1/reviews/{id}` | Get merge request |
| PUT | `/api/v1/reviews/{id}/approve` | Approve review |
| PUT | `/api/v1/reviews/{id}/close` | Close review |
| POST | `/api/v1/reviews/{id}/merge` | Merge via review |
| GET | `/api/v1/reviews/{id}/diff` | Review diff |
| GET | `/api/v1/reviews/{id}/comments` | List comments |
| POST | `/api/v1/reviews/{id}/comments` | Add comment |
| GET | `/metrics` | Prometheus metrics (admin) |
| GET | `/review` | Merge request UI. Sends the token pasted into its header field. The map draws inserted and updated geometries. A delete carries no geometry in the diff, so it is only listed |
| GET | `/conflicts` | Conflict resolution UI. Sends the token pasted into its header field |
| GET | `/api/v1/datasets/{id}/schema` | Get dataset schema |
| PUT | `/api/v1/datasets/{id}/schema` | Set dataset schema |
| GET | `/api/v1/branches/{id}/quality` | Data quality report. `errors` lists the live features that break the dataset's rules. The null-field list is always empty |
| POST | `/api/v1/branches/{id}/repair` | Repair invalid geometries with `ST_MakeValid`, keeping the dataset's geometry family, as one commit |
| GET | `/api/v1/datasets/{id}/webhooks` | List webhook subscriptions (admin) |
| POST | `/api/v1/datasets/{id}/webhooks` | Subscribe, `url` must be http or https on a public host (admin) |
| DELETE | `/api/v1/webhooks/{id}` | Delete subscription (admin) |
| GET | `/api/v1/datasets/{id}/events` | List events, `limit` only (admin) |
| POST | `/api/v1/datasets/{id}/events` | Emit a custom event, delivered like the built-in ones |
| GET | `/api/v1/branches/{id}/analytics/buffer` | Buffer one `feature_id` by `distance` meters |
| GET | `/api/v1/branches/{id}/analytics/union` | Union of all features and its area |
| GET | `/api/v1/branches/{id}/analytics/coverage` | Area covered by the live features buffered by `distance` meters, required, over 0 and at most 100000 |
| GET | `/api/v1/branches/{id}/analytics/clusters` | `ST_ClusterDBSCAN` clusters |
| GET | `/api/v1/branches/{id}/analytics/anomalies` | Features over 3 standard deviations from the centroid, and non-simple geometries |
| GET | `/api/v1/branches/{id}/analytics/stats` | Count, total area and length, extent, centroid |
| GET | `/api/v1/ogc` | OGC landing page |
| GET | `/api/v1/ogc/conformance` | OGC conformance |
| GET | `/api/v1/ogc/collections` | OGC collections |
| GET | `/api/v1/ogc/collections/{id}` | One OGC collection |
| GET | `/api/v1/ogc/collections/{id}/items` | OGC feature items in id order, an external dataset's in the order of its id column. Page with `limit` (up to 10000) and the `next` link, filter with `bbox` and with `datetime` on valid time |
| GET | `/api/v1/ogc/collections/{id}/items/{fid}` | OGC single feature |
| GET | `/arcgis/rest/services` | ArcGIS service catalog |
| GET | `/arcgis/rest/services/{service}/FeatureServer` | ArcGIS service root |
| GET | `/arcgis/rest/services/{service}/FeatureServer/0` | ArcGIS layer metadata |
| GET POST | `/arcgis/rest/services/{service}/FeatureServer/0/query` | ArcGIS feature query |
| POST | `/arcgis/rest/services/{service}/FeatureServer/0/applyEdits` | ArcGIS batch edits |
| GET POST | `/arcgis/rest/services/{service}/FeatureServer/0/queryAttachments` | ArcGIS attachment listing |
| GET | `/arcgis/rest/services/{service}/FeatureServer/0/{oid}/attachments` | ArcGIS feature attachments |
| GET | `.../0/{oid}/attachments/{attachmentId}` | Download one ArcGIS attachment |
| POST | `.../0/{oid}/addAttachment`, `updateAttachment`, `deleteAttachments` | ArcGIS attachment edits |
| POST | `/arcgis/rest/services/{service}/FeatureServer/extractChanges` | ArcGIS change extraction |
| GET | `/arcgis/rest/services/{service}/FeatureServer/jobs/{jobId}` | ArcGIS extract job status |
| GET | `/arcgis/rest/services/{service}/FeatureServer/changefiles/{jobId}` | ArcGIS change file |
| GET | `/api/v1/audit` | Audit log, `limit` and `actor` (admin) |
| GET | `/api/v1/catalog/search` | Search published datasets by `q`, `tag` and `bbox` |
| POST | `/api/v1/datasets/{id}/listing` | Publish the head of `main` as `{"version": "2026-12-22"}` |
| DELETE | `/api/v1/datasets/{id}/listing` | Take a dataset out of search |
| GET | `/api/v1/datasets/{id}/tags` | List dataset tags |
| POST | `/api/v1/datasets/{id}/tags` | Add tag |
| DELETE | `/api/v1/datasets/{id}/tags/{tag}` | Remove tag |
| GET | `/api/v1/datasets/{id}/metadata` | Get dataset metadata |
| PUT | `/api/v1/datasets/{id}/metadata` | Set dataset metadata |
| GET | `/api/v1/datasets/{id}/permissions` | List dataset grants (dataset admin) |
| POST | `/api/v1/datasets/{id}/permissions` | Grant on a dataset (dataset admin) |
| DELETE | `/api/v1/datasets/{id}/permissions/{user}` | Revoke on a dataset (dataset admin) |
| GET | `/api/v1/datasets/{id}/permissions/{user}/check` | Whether that user holds `required` on the dataset |
| PUT | `/api/v1/datasets/{id}/project` | Attach to a project and make it private (dataset admin, project editor) |
| DELETE | `/api/v1/datasets/{id}/project` | Detach, leaving it private (dataset admin or project editor) |
| GET | `/api/v1/branches/{id}/permissions` | List branch grants (dataset admin) |
| POST | `/api/v1/branches/{id}/permissions` | Grant on a branch (dataset admin) |
| DELETE | `/api/v1/branches/{id}/permissions/{user}` | Revoke on a branch (dataset admin) |
| GET | `/api/v1/branches/{id}/permissions/{user}/check` | Whether that user holds `required` on the branch |
| GET | `/api/v1/conflicts/{branch_id}` | Conflicts between that branch and its dataset's `main` |
| GET | `/api/v1/branches/{target}/merge/{source}/preview` | Merge preview with conflict GeoJSON |
| POST | `/api/v1/branches/{target}/merge/{source}/resolve` | Resolve conflicts and create the merge commit |
| **Networks** | | |
| GET | `/api/v1/datasets/{id}/networks` | List geometric networks |
| POST | `/api/v1/datasets/{id}/networks` | Create network |
| GET | `/api/v1/networks/{id}` | Get network |
| GET | `/api/v1/networks/{id}/junctions` | List junctions |
| POST | `/api/v1/networks/{id}/junctions` | Add junction |
| GET | `/api/v1/networks/{id}/edges` | List edges |
| POST | `/api/v1/networks/{id}/edges` | Add edge |
| POST | `/api/v1/networks/{id}/trace` | Junctions and edges reached from `start_junction`. `direction` is `upstream`, `downstream` or `both`, and `total_cost` is the cheapest cost to the farthest one |
| POST | `/api/v1/networks/{id}/shortest-path` | Dijkstra shortest path, needs pgRouting |
| POST | `/api/v1/networks/{id}/astar` | A* shortest path, needs pgRouting |
| POST | `/api/v1/networks/{id}/isochrone` | Driving distance from a junction, needs pgRouting |
| POST | `/api/v1/networks/{id}/tsp` | Traveling-salesman tour, needs pgRouting |
| GET | `/api/v1/networks/{id}/connectivity` | Connected components report, needs pgRouting |
| **Linear Referencing** | | |
| GET | `/api/v1/datasets/{id}/routes` | List LRS routes |
| POST | `/api/v1/datasets/{id}/routes` | Create route |
| GET | `/api/v1/routes/{id}` | Get route |
| GET | `/api/v1/routes/{id}/events` | List route events |
| POST | `/api/v1/routes/{id}/events` | Create event (point/linear) |
| GET | `/api/v1/routes/{id}/locate?lng=&lat=` | Locate point on route (measure) |
| GET | `/api/v1/routes/{id}/subline?from_measure=&to_measure=` | Extract sub-line |
| **Raster/Imagery** | | |
| GET | `/api/v1/datasets/{id}/rasters` | List raster catalogs |
| POST | `/api/v1/datasets/{id}/rasters` | Create raster catalog |
| GET | `/api/v1/rasters/{id}` | Get raster catalog |
| GET | `/api/v1/rasters/{id}/tiles` | List tiles |
| POST | `/api/v1/rasters/{id}/tiles` | Upload tile |
| GET | `/api/v1/rasters/{id}/value?lng=&lat=` | Pixel value at point |
| GET | `/api/v1/rasters/{id}/stats` | Band statistics |
| **Domains & Rules** | | |
| GET | `/api/v1/datasets/{id}/domains` | List domains |
| POST | `/api/v1/datasets/{id}/domains` | Create domain (coded value, numeric range or date range) |
| GET | `/api/v1/domains/{id}` | Get domain |
| DELETE | `/api/v1/domains/{id}` | Delete domain |
| GET | `/api/v1/datasets/{id}/subtypes` | List subtypes |
| POST | `/api/v1/datasets/{id}/subtypes` | Create subtype, `is_default` makes it the dataset's default |
| GET | `/api/v1/subtypes/{id}` | Get subtype |
| DELETE | `/api/v1/subtypes/{id}` | Delete subtype |
| GET | `/api/v1/datasets/{id}/topology-rules` | List topology rules |
| POST | `/api/v1/datasets/{id}/topology-rules` | Create topology rule, refused over features that break it |
| DELETE | `/api/v1/topology-rules/{id}` | Delete topology rule |
| GET | `/api/v1/datasets/{id}/attribute-rules` | List attribute rules |
| POST | `/api/v1/datasets/{id}/attribute-rules` | Create attribute rule |
| GET | `/api/v1/attribute-rules/{id}` | Get rule |
| PUT | `/api/v1/attribute-rules/{id}` | Update rule |
| DELETE | `/api/v1/attribute-rules/{id}` | Delete rule |
| **Relationships** | | |
| GET | `/api/v1/datasets/{id}/relationships` | List relationship classes |
| POST | `/api/v1/datasets/{id}/relationships` | Create relationship class |
| GET | `/api/v1/relationship-classes/{id}` | Get relationship class |
| DELETE | `/api/v1/relationship-classes/{id}` | Delete relationship class |
| GET | `/api/v1/features/{id}/related?branch_id=&direction=` | List a feature's related features |
| **Cartography** | | |
| GET | `/api/v1/datasets/{id}/symbology` | List symbology rules |
| POST | `/api/v1/datasets/{id}/symbology` | Create symbology rule |
| GET | `/api/v1/datasets/{id}/style` | Stored Esri style as Mapbox GL layers |
| GET | `/api/v1/symbology/{id}` | Get symbology rule |
| PUT | `/api/v1/symbology/{id}` | Update symbology |
| DELETE | `/api/v1/symbology/{id}` | Delete symbology |
| GET | `/api/v1/datasets/{id}/labels` | List label rules |
| POST | `/api/v1/datasets/{id}/labels` | Create label rule |
| GET | `/api/v1/labels/{id}` | Get label rule |
| PUT | `/api/v1/labels/{id}` | Update label |
| DELETE | `/api/v1/labels/{id}` | Delete label |
| **PostGIS Topology**, admin except `validate` | | |
| GET | `/api/v1/datasets/{id}/topologies` | List topologies |
| POST | `/api/v1/datasets/{id}/topologies` | Create topology |
| POST | `/api/v1/topologies/{name}/validate` | Validate topology |
| GET | `/api/v1/topologies/{name}/faces` | List faces |
| GET | `/api/v1/topologies/{name}/edges` | List edges |
| GET | `/api/v1/topologies/{name}/nodes` | List nodes |
| POST | `/api/v1/topologies/{name}/add-face` | Add face |
| **SFCGAL 3D**, needs SFCGAL | | |
| POST | `/api/v1/branches/{id}/3d/extrude` | Extrude 2D to 3D |
| POST | `/api/v1/branches/{id}/3d/volume` | Compute volume |
| POST | `/api/v1/branches/{id}/3d/intersection` | 3D intersection |
| POST | `/api/v1/branches/{id}/3d/straight-skeleton` | Straight skeleton |
| POST | `/api/v1/branches/{id}/3d/minkowski-sum` | Minkowski sum |
| POST | `/api/v1/branches/{id}/3d/tesselate` | Tesselation |
| POST | `/api/v1/branches/{id}/3d/visibility` | 3D distance from an observer point to a feature, and whether the line to its centroid meets it |
| **H3 Indexing**, needs h3-pg | | |
| POST | `/api/v1/branches/{id}/h3/index` | Index features with H3 |
| GET | `/api/v1/branches/{id}/h3/hexagons` | Get covering hexagons |
| GET | `/api/v1/branches/{id}/h3/aggregate` | Aggregate by hex cell |
| GET | `/api/v1/branches/{id}/h3/neighbors` | K-ring neighbors |
| POST | `/api/v1/branches/{id}/h3/compact` | Compact hex set |
| GET | `/api/v1/h3/cell?lng=&lat=` | Point to H3 cell |
| GET | `/api/v1/h3/boundary?cell=` | Cell to boundary polygon |
| **Vector Similarity**, needs pgvector | | |
| POST | `/api/v1/branches/{id}/similarity/search` | Similarity search |
| GET | `/api/v1/branches/{id}/similarity/duplicates` | Find duplicates |
| POST | `/api/v1/branches/{id}/similarity/embed` | Generate embeddings |
| POST | `/api/v1/branches/{id}/similarity/cluster` | Equal-size buckets by distance to the mean embedding |
| **Point Cloud** | | |
| GET | `/api/v1/datasets/{id}/pointclouds` | List point cloud catalogs |
| POST | `/api/v1/datasets/{id}/pointclouds` | Create catalog |
| GET | `/api/v1/pointclouds/{id}` | Get catalog |
| GET | `/api/v1/pointclouds/{id}/patches` | List patches |
| POST | `/api/v1/pointclouds/{id}/patches` | Add patch, needs pointcloud |
| POST | `/api/v1/pointclouds/{id}/query` | Spatial query |
| GET | `/api/v1/pointclouds/{id}/stats` | Catalog stats |
| POST | `/api/v1/pointclouds/{id}/profile` | Elevation profile, needs pointcloud |
| **Trajectories** | | |
| GET | `/api/v1/datasets/{id}/trajectories` | List trajectories |
| POST | `/api/v1/datasets/{id}/trajectories` | Create trajectory |
| GET | `/api/v1/trajectories/{id}` | Get trajectory |
| GET | `/api/v1/trajectories/{id}/at?timestamp=` | Position at time, needs MobilityDB |
| GET | `/api/v1/trajectories/{id}/speed` | Speed analysis, needs MobilityDB |
| GET | `/api/v1/trajectories/{id}/distance` | Distance/duration, needs MobilityDB |
| POST | `/api/v1/trajectories/{id}/simplify` | Simplify trajectory, needs MobilityDB |
| POST | `/api/v1/datasets/{id}/trajectories/nearest` | Nearest approach, needs MobilityDB |
| **CQL2 + OGC Tiles** | | |
| POST | `/api/v1/branches/{id}/features/filter` | CQL2-JSON filter query, `limit` max 10000 |
| GET | `/api/v1/tiles/tileMatrixSets` | List tile matrix sets |
| GET | `/api/v1/tiles/tileMatrixSets/{tms}` | Get tile matrix set |
| GET | `/api/v1/datasets/{id}/tiles/{tms}/{z}/{x}/{y}` | OGC vector tile of the `main` branch, `WebMercatorQuad` only |
| **STAC** | | |
| GET | `/api/v1/stac` | STAC root catalog |
| GET | `/api/v1/stac/collections` | STAC collections |
| GET | `/api/v1/stac/collections/{id}` | STAC collection |
| GET | `/api/v1/stac/collections/{id}/items` | STAC items |
| GET | `/api/v1/stac/collections/{id}/items/{item_id}` | STAC item |
| GET | `/api/v1/stac/search` | STAC search |
| **Format & CRS** | | |
| GET | `/api/v1/branches/{id}/export/geojson` | Export GeoJSON, `limit` up to 10000, `offset` |
| GET | `/api/v1/branches/{id}/export/csv` | Export CSV, `limit` up to 10000, `offset`. `geometry_wkb_hex` is filled where longitude and latitude are only the centroid |
| GET | `/api/v1/branches/{id}/export/flatgeobuf` | Export FlatGeobuf, `limit` up to 10000 |
| POST | `/api/v1/branches/{id}/transform` | Transform single geometry CRS |
| POST | `/api/v1/branches/{id}/import/geojson` | Import a FeatureCollection in EPSG:4326 or CRS84. Any other `crs` is refused |
| POST | `/api/v1/branches/{id}/import/csv` | Import point rows from CSV, or a file from the CSV export with every geometry type. Features get new ids |
| GET | `/api/v1/crs/search?q=` | Search coordinate systems |
| GET | `/api/v1/crs/{srid}` | Get CRS details |
| **Geoprocessing** | | |
| POST | `/api/v1/branches/{id}/geoprocessing/clip` | Clip features by a GeoJSON polygon |
| POST | `/api/v1/branches/{id}/geoprocessing/intersect` | Pairwise intersection |
| POST | `/api/v1/branches/{id}/geoprocessing/difference` | Difference of two feature sets |
| POST | `/api/v1/branches/{id}/geoprocessing/dissolve` | Dissolve by an attribute |
| POST | `/api/v1/branches/{id}/geoprocessing/spatial-join` | Join attributes by spatial relation |
| POST | `/api/v1/branches/{id}/geoprocessing/voronoi` | Voronoi polygons |
| POST | `/api/v1/branches/{id}/geoprocessing/convex-hull` | Convex hull |
| POST | `/api/v1/branches/{id}/geoprocessing/centroid` | Centroids |
| POST | `/api/v1/branches/{id}/geoprocessing/nearest-neighbor` | Nearest neighbours |
| POST | `/api/v1/branches/{id}/geoprocessing/distance-matrix` | Pairwise distances |
| POST | `/api/v1/branches/{id}/geoprocessing/merge` | Union named features into one geometry |
| POST | `/api/v1/branches/{id}/geoprocessing/split` | Split one feature by a GeoJSON line |
| POST | `/api/v1/branches/{id}/geoprocessing/simplify` | Simplify geometries |
| POST | `/api/v1/branches/{id}/geoprocessing/densify` | Add vertices along segments |
| **QGIS** | | |
| GET | `/api/v1/qgis/capabilities` | What the QGIS integration offers |
| GET | `/api/v1/qgis/datasets` | Datasets a QGIS client may load |
| GET | `/api/v1/qgis/branches/{id}/layer` | Layer definition for one branch |
| POST | `/api/v1/qgis/branches/{id}/transaction` | WFS-T style transaction |
| GET POST | `/api/v1/qgis/branches/{id}/sync` | Pull every feature, or push local edits. A pull with `since` at the current head is empty |
| **Attachments** | | |
| GET POST | `/api/v1/branches/{id}/features/{feature_id}/attachments` | List or upload a feature's attachments |
| GET POST | `/api/v1/datasets/{id}/attachments` | List or upload a dataset's attachments |
| GET DELETE | `/api/v1/attachments/{id}` | Download or delete one attachment |
| GET | `/api/v1/attachments/{id}/meta` | Attachment metadata without the bytes |
| **Compaction** | | |
| POST | `/api/v1/branches/{id}/compact` | Prune old feature versions, keeping the most recent per feature and any a fork or merge reads |
| GET | `/api/v1/datasets/{id}/compaction-history` | What past compactions removed |
| **Industry verticals** | | |
| GET | `/api/v1/sensors` | A branch's features read as sensors |
| GET | `/api/v1/sensors/readings` | Features read as readings of one sensor |
| GET | `/api/v1/construction/surveys` | Features read as surveys |
| GET | `/api/v1/construction/milestones` | Features read as milestones |
| GET | `/api/v1/fields` | Features read as agricultural fields |
| GET | `/api/v1/fields/ndvi` | NDVI held on one field's properties, classified |
| GET | `/api/v1/towers` | Features read as towers |
| POST | `/api/v1/coverage/simulate` | Hata path loss and a coverage circle for one tower |
| GET POST | `/api/v1/incidents` | Features read as incidents, or commit one |
| POST | `/api/v1/incidents/evacuate` | Danger-zone circle and the caller's assembly points by distance |
| GET | `/api/v1/parcels/search` | Search a branch by bbox, apn, address or owner |
| POST | `/api/v1/branches/{id}/parcels/split` | Cut a parcel along a line and commit the pieces |
| POST | `/api/v1/branches/{id}/parcels/merge` | Join parcels that share a boundary and commit the result |
| GET | `/api/v1/comps/search` | Comparable parcels within a radius of a point, nearest first |

A route that needs an extension answers `501` without it.

The geoprocessing routes answer GeoJSON and write no changeset, so commit a
result yourself to keep it. The vertical routes read conventions over feature
`properties` on a branch, such as a `sensor_type`, `mean_elevation` or
`ndvi_mean` property. `POST /api/v1/incidents` and the parcel split and merge
are the ones that commit.

A split takes `{"parcel_id", "cut_line", "author"}`, where `cut_line` is a GeoJSON
LineString in longitude and latitude. A merge takes `{"parcel_ids", "author"}`. Both
answer `{changeset, parcels}`, with the `id` and `apn` of each new parcel.

- The work is done on the parcel's native geometry, in its own CRS, and each new parcel
  has a native geometry. A parcel without one is cut in EPSG:4326.
- One changeset adds the new parcels and deletes the old ones. It needs the same write
  grant as a commit and runs the dataset's rules. A commit that lands meanwhile answers 409.
- Pieces of `10` are `10-1`, `10-2` and so on, with `split_from`. A merge of `10` and `11`
  is `10-M`, with `merged_from`, and where attributes differ the first parcel's are kept.
  `source_parcel_ids` has the feature ids of the old parcels.
- `area_sqm`, `sqft`, `area_sqft`, `acres`, and `lng` with `lat`, are measured again when
  the parcel has them. The area is on the ellipsoid, not on the CRS's grid.
- A merge takes corners closer than 1e-10 of the coordinate, about a millimetre, as the same corner.
  Other corners keep their native coordinates bit for bit.
- These answer 400: a line that does not cross the parcel, parcels that do not share a
  boundary or have different CRSs, a parcel of several parts, one without an `apn`, and one
  with a `course_count`, whose saved course lines would no longer match it.

Both imports answer `{imported, skipped, changeset_id, errors}`. Rows that fail
to parse are skipped and named in `errors`, and the rest land as one changeset.
A request whose rows all fail answers 422 and writes nothing. One request takes
at most 50,000 features and a 64 MiB body. A CSV cell of digits becomes an
integer, and one with a decimal point a float.

A feature attachment upload takes a 32 MiB body, a file of about 24 MiB in
base64. A dataset attachment upload takes axum's default 2 MB body.

## Optional PostgreSQL extensions

Migrations create each of these when the server has it and skip it when not.
Ptolemy ships no database image, so install the ones you need yourself. Tests
exercise only the `501` branch of the pgRouting, SFCGAL, pgvector, pointcloud
and MobilityDB routes.

| Extension | Used for |
|-----------|----------|
| PostGIS Topology | `/api/v1/topologies` |
| pg_trgm | Index for the catalog's case-insensitive substring search. No ranking, no typo tolerance |
| pgRouting | Dijkstra, A*, TSP, connected components, isochrones |
| SFCGAL | 3D routes |
| h3-pg | H3 routes |
| pgvector | Similarity routes. The embedding is a SHA-256 hash spread over 256 floats, so identical text matches and near-identical text does not |
| pointcloud | Point cloud patches and profiles |
| MobilityDB | Trajectory analytics. Without it a trajectory is stored as JSONB |

## Standards

- **OGC API - Features** Part 1 (core, GeoJSON) and Part 2 (CRS by
  reference). Every collection offers CRS84, EPSG:4326 and EPSG:3857, plus the
  dataset's own srid. CRS84 is longitude first and a geographic EPSG code
  latitude first, and `bbox-crs` is read the same way.
- **CQL2-JSON**: comparisons, `and`, `or`, `not`, `like`, `between`, `in`,
  `isNull`, `s_intersects`, `s_within`, `s_contains`
- **OGC Tiles**: WebMercatorQuad
- **STAC 1.0** over raster catalogs
- **ArcGIS Geoservices REST** FeatureServer, see above

## Not built

| Subsystem | State |
|-----------|-------|
| Rate limiting | None. Put a proxy in front |
| Feature locking | None. Use branches and the merge conflict flow |
| Multi-tenancy | None. One instance is one tenant |
| Pluggable storage backends | `DataStore` in `ptolemy-core` is implemented by `ptolemy-geopackage`, `ptolemy-mongodb` and `ptolemy-elasticsearch`, and no binary uses any of them. The server and CLI use `PgStore`, which does not implement it |

## CLI

`serve`, `migrate`, `dataset` (`create`, `list`, `show`), `branch` (`create`,
`list`, `show`), `commit`, `merge`, `log`, `features`, `diff`, `import`,
`export`, `gpkg-export`, `backup`, `restore` and `api-key` (`create`, `list`,
`revoke`). `--database-url`, `--db-max-connections` and `--db-min-connections`
go before the subcommand and default to their environment variables.

`export` writes a GeoJSON FeatureCollection to `--output` or stdout.
`gpkg-export --branch <uuid> --output out.gpkg` writes a GeoPackage, with the
layer named by `--layer` (`features` by default).

`dataset create <name> --geometry-type polygon --created-by <user id>` makes a
private dataset and grants that user `admin`. The user id is the token subject.
Add `--public` to allow anonymous reads.

### Import

The format is picked by extension: `.shp` (with its `.dbf`), `.gpkg`, and
anything else as GeoJSON. The file is positional, the branch is a uuid, and it
lands as one commit.

Coordinates must be in EPSG:4326. A GeoPackage layer or a GeoJSON `crs` member
that says otherwise is refused.
A shapefile's `.prj` is not read, so reproject it first. Features with no
geometry are skipped, and the count is printed.

```bash
ptolemy import --branch <branch-uuid> --author you data.geojson
ptolemy import --branch <branch-uuid> --author you parcels.shp
ptolemy import --branch <branch-uuid> --author you terrain.gpkg
```

`--message` defaults to `Import features`.

### API keys

```bash
ptolemy api-key create "CI Pipeline" --role editor --expires-days 365
ptolemy api-key list
ptolemy api-key revoke ptk_abc123
```

The key is printed once and stored as a SHA-256 hash. `list` shows prefixes and
user ids. The user id is the `user_id` of a [grant](#grants) to the key.
`revoke` takes a prefix or the full key. `--role` takes `admin`, `editor` or
`viewer`, and anything else becomes `viewer`. `--expires-days` defaults to 365,
and `0` means never.

### Backup and restore

```bash
ptolemy backup --custom ptolemy_backup.dump
ptolemy restore ptolemy_backup.dump
```

`backup` runs `pg_dump`, plain SQL unless `--custom`. `restore` takes either, and
runs `pg_restore` on a custom backup and `psql` on plain SQL. `--clean` drops
existing objects first and needs a custom backup. Plain SQL goes into an empty
database. These client tools are not in the container image, and `pg_dump` must
be at least as new as the server.

## Tests

The suite needs a PostGIS database:

```bash
DATABASE_URL=postgres://postgres:postgres@localhost/ptolemy_test cargo test --all -- --test-threads=1
```

`crates/ptolemy-api/tests/route_sweep.rs` calls every route on the router,
reading the list off the router itself, and fails on SQLSTATE 42703 (undefined
column) and 42P01 (undefined table). Every query is a runtime `sqlx::query`, so
this is the only check of handler SQL against the migrated schema. It prints
what it covered and every 500. Skipped routes are listed in the test with a
reason each.

The MongoDB and Elasticsearch tests are ignored by default. Run them with
`cargo test -p ptolemy-mongodb -- --ignored` against `PTOLEMY_MONGO_URI`
(default `mongodb://localhost:27019`) and `cargo test -p ptolemy-elasticsearch
-- --ignored` against `PTOLEMY_ES_URL` (default `http://localhost:9209`).

`proofs/arcade-parity/` runs `corpus.txt`, expressions separated by `---`
lines, through `ptolemy-arcade` and through the Arcade executor of
`@arcgis/core` under Node, and prints every result that differs:

```bash
cargo run -q -p ptolemy-arcade --example parity -- proofs/arcade-parity/corpus.txt target/arcade-ptolemy.json
cd proofs/arcade-parity
pnpm install
TZ=UTC node compare.mjs corpus.txt ../../target/arcade-ptolemy.json
```

The corpus covers the language and the functions that need no database.
Numbers agree within a relative 1e-12, and two errors agree whatever their text.

## Project Structure

```
crates/
├── ptolemy-core/          # Domain types, diff, the DataStore trait
├── ptolemy-storage/       # PgStore: migrations, commits, merges, queries
├── ptolemy-api/           # Axum router
├── ptolemy-cli/           # the ptolemy binary
├── ptolemy-geopackage/    # GeoPackage DataStore, unused by the binary
├── ptolemy-mongodb/       # MongoDB DataStore, unused by the binary
└── ptolemy-elasticsearch/ # Elasticsearch DataStore, unused by the binary
```

The CLI reads shapefiles through the `shapefile` crate and GeoPackage through
`rusqlite`, not through `ptolemy-geopackage`.

## Prior art

| Project | Status | Difference |
|---------|--------|-----------|
| [GeoGig](https://geogig.org/) | Abandoned | Java |
| [Kart](https://kartproject.org/) | Active | Git-backed CLI with local working copies, no multi-user server |
| [pg_version](https://github.com/CartoDB/cartodb-postgresql) | Limited | Single-table temporal, no branching |

## License

AGPL-3.0-or-later, see [LICENSE](../LICENSE).

Copyright (C) 2026 Grok Image Compression Inc.
