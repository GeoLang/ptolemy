# Ptolemy

[![CI](https://github.com/GeoLang/ptolemy/actions/workflows/ci.yml/badge.svg)](https://github.com/GeoLang/ptolemy/actions)
[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-blue.svg)](LICENSE)

Ptolemy is a versioned geodatabase on PostgreSQL and PostGIS. Branch, commit,
diff and merge datasets, then read them through the REST API, OGC API Features
or an ArcGIS FeatureServer facade. The facade serves one layer per dataset with
a supported subset of FeatureServer operations. See the
[ArcGIS compatibility reference](docs/reference.md#arcgis-featureserver).

## Quick Start

From a checkout, create a local PostgreSQL database with PostGIS. Set
`DATABASE_URL` to a connection string that matches your PostgreSQL setup.

```sh
createdb ptolemy
psql ptolemy -c "CREATE EXTENSION postgis"
cargo build --release
export DATABASE_URL=postgres://localhost/ptolemy
export PLATFORM_JWT_SECRET=$(openssl rand -hex 32)
./target/release/ptolemy serve --bind 127.0.0.1:3000
```

The server applies migrations at startup. In another terminal, try
[creating a roads dataset, importing a GeoJSON feature, and exporting the branch](docs/reference.md#try-a-dataset).
The same dataset works with the Fenestra quick start.

## Your data is PostGIS

The `features` view exposes current features on each branch to PostGIS clients
such as psql, GDAL and QGIS. See the [query and backup details](docs/reference.md#your-data-is-postgis).

## Documentation

- [Container and Helm setup](docs/reference.md#container-image)
- [Data model](docs/reference.md#data-model) and [access control](docs/reference.md#access-control)
- [REST API](docs/reference.md#api-endpoints) and [CLI](docs/reference.md#cli)
- [GitHub Pages](https://geolang.github.io/ptolemy/)

## License

AGPL-3.0-or-later, see [LICENSE](LICENSE).

Copyright (C) 2026 Grok Image Compression Inc.
