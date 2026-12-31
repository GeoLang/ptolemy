// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use anyhow::Context;
use clap::{Parser, Subcommand};
use geo_types::{Coord, Geometry, LineString, MultiPolygon, Polygon};
use geozero::{CoordDimensions, ToWkb};
use ptolemy_core::branch::Branch;
use ptolemy_core::dataset::{Dataset, GeometryType, Visibility};
use ptolemy_core::diff::DiffOp;
use ptolemy_core::geoconvert::{ensure_geojson_is_wgs84, geojson_to_wkb, wkb_to_geojson};
use ptolemy_storage::{PgStore, UserQuotas, api_key_subject, with_serving_settings};
use serde_json::json;
use sqlx::postgres::PgConnectOptions;
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "ptolemy",
    about = "Versioned geodatabase & collaboration platform"
)]
struct Cli {
    /// PostgreSQL connection URL
    #[arg(long, env = "DATABASE_URL")]
    database_url: String,

    /// Maximum database connections in the pool
    #[arg(long, env = "PTOLEMY_DB_MAX_CONNECTIONS", default_value = "10")]
    db_max_connections: u32,

    /// Minimum database connections in the pool
    #[arg(long, env = "PTOLEMY_DB_MIN_CONNECTIONS", default_value = "0")]
    db_min_connections: u32,

    #[arg(
        long,
        env = "PTOLEMY_STATEMENT_TIMEOUT_SECONDS",
        default_value = "30",
        help = "Seconds one SQL statement may run under `serve` before postgres cancels it, 0 for no limit"
    )]
    statement_timeout_seconds: u64,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the API server
    Serve {
        /// Listen address
        #[arg(long, default_value = "0.0.0.0:3000")]
        bind: String,
    },

    /// Run database migrations
    Migrate,

    /// Dataset management
    Dataset {
        #[command(subcommand)]
        cmd: DatasetCmd,
    },

    /// Branch management
    Branch {
        #[command(subcommand)]
        cmd: BranchCmd,
    },

    /// Commit changes to a branch
    Commit {
        /// Branch ID
        #[arg(long)]
        branch: Uuid,
        /// Commit message
        #[arg(long, short)]
        message: String,
        /// Author name
        #[arg(long)]
        author: String,
        /// GeoJSON file to import as inserts (optional)
        #[arg(long)]
        geojson: Option<String>,
    },

    /// Merge a source branch into a target branch
    Merge {
        /// Source branch ID
        #[arg(long)]
        source: Uuid,
        /// Target branch ID
        #[arg(long)]
        target: Uuid,
        /// Author name
        #[arg(long)]
        author: String,
    },

    /// Show commit history for a branch
    Log {
        /// Branch ID
        #[arg(long)]
        branch: Uuid,
        /// Max number of entries
        #[arg(long, default_value = "20")]
        limit: i64,
    },

    /// List features on a branch
    Features {
        /// Branch ID
        #[arg(long)]
        branch: Uuid,
    },

    /// Show diff between two changesets
    Diff {
        /// From changeset ID
        #[arg(long)]
        from: Uuid,
        /// To changeset ID
        #[arg(long)]
        to: Uuid,
    },

    /// Import geospatial file (auto-detects GeoJSON, Shapefile, GeoPackage)
    Import {
        /// Branch ID
        #[arg(long)]
        branch: Uuid,
        /// Path to file (.geojson, .json, .shp, .gpkg)
        file: String,
        /// Author name
        #[arg(long)]
        author: String,
        /// Commit message
        #[arg(long, short, default_value = "Import features")]
        message: String,
    },

    /// Export features as GeoJSON
    Export {
        /// Branch ID
        #[arg(long)]
        branch: Uuid,
        /// Output file (stdout if omitted)
        #[arg(long, short)]
        output: Option<String>,
    },

    /// Export branch as GeoPackage (.gpkg) for offline editing
    GpkgExport {
        /// Branch ID
        #[arg(long)]
        branch: Uuid,
        /// Output .gpkg file path
        #[arg(long, short)]
        output: String,
        /// Layer name in the GeoPackage
        #[arg(long, default_value = "features")]
        layer: String,
    },

    /// Backup the database to a file
    Backup {
        /// Output file path (.sql or .dump)
        output: String,
        /// Use custom format (restorable with `ptolemy restore`)
        #[arg(long)]
        custom: bool,
    },

    /// Restore a database from a backup file
    Restore {
        /// Backup file path
        input: String,
        /// Drop existing tables before restore
        #[arg(long)]
        clean: bool,
    },

    /// Generate an API key for programmatic access
    ApiKey {
        #[command(subcommand)]
        cmd: ApiKeyCmd,
    },

    #[command(about = "Public pages of projects")]
    TwinPage {
        #[command(subcommand)]
        cmd: TwinPageCmd,
    },
}

#[derive(Subcommand)]
enum TwinPageCmd {
    #[command(about = "Take a public page down")]
    Remove {
        #[arg(help = "The part of the page's address after /twin/")]
        address: String,
    },
}

#[derive(Subcommand)]
enum ApiKeyCmd {
    /// Generate a new API key
    Create {
        /// Key name/description
        name: String,
        /// Role: admin, editor, or viewer
        #[arg(long, default_value = "viewer")]
        role: String,
        /// Expiry in days (0 = never)
        #[arg(long, default_value = "365")]
        expires_days: u64,
    },
    /// List active API keys
    List,
    /// Revoke an API key
    Revoke {
        /// Key prefix or full key to revoke
        key: String,
    },
}

#[derive(Subcommand)]
enum DatasetCmd {
    /// Create a new dataset
    Create {
        /// Dataset name
        name: String,
        /// SRID (default 4326)
        #[arg(long, default_value = "4326")]
        srid: i32,
        /// Geometry type
        #[arg(long)]
        geometry_type: String,
        /// User id of the owner, who gets an admin grant on the dataset
        #[arg(long)]
        created_by: String,
        /// Let anonymous callers read the dataset
        #[arg(long)]
        public: bool,
    },
    /// List all datasets
    List,
    /// Show dataset info
    Show { id: Uuid },
}

#[derive(Subcommand)]
enum BranchCmd {
    /// Create a new branch
    Create {
        /// Dataset ID
        #[arg(long)]
        dataset: Uuid,
        /// Branch name
        name: String,
        /// Fork from this branch ID (copies head)
        #[arg(long)]
        fork_from: Option<Uuid>,
        /// Creator name
        #[arg(long)]
        created_by: String,
    },
    /// List branches for a dataset
    List {
        /// Dataset ID
        #[arg(long)]
        dataset: Uuid,
    },
    /// Show branch info
    Show { id: Uuid },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let cli = Cli::parse();

    let connect_options: PgConnectOptions = cli.database_url.parse()?;
    let serving = matches!(cli.command, Commands::Serve { .. });
    let pool_connect_options = match serving {
        true => with_serving_settings(connect_options.clone(), cli.statement_timeout_seconds),
        false => connect_options.clone(),
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(cli.db_max_connections)
        .min_connections(cli.db_min_connections)
        // aurora does not pause while any connection is open, idle ones included
        .idle_timeout(std::time::Duration::from_secs(60))
        .connect_with(pool_connect_options)
        .await?;
    let quotas = UserQuotas::from_env().map_err(anyhow::Error::msg)?;
    let store = PgStore::new(pool).with_user_quotas(quotas);
    let store = Arc::new(match serving {
        true => store.with_external_statement_timeout(cli.statement_timeout_seconds),
        false => store,
    });

    match cli.command {
        Commands::Serve { bind } => {
            // resolved before anything else: serving with no JWT secret would
            // leave every write endpoint open, so refuse to start instead
            let auth = ptolemy_api::AuthConfig::from_env_strict().map_err(anyhow::Error::msg)?;
            // a migration can outlast the statement timeout the serving pool has
            let migration_pool = sqlx::PgPool::connect_with(connect_options).await?;
            // migrations are idempotent; running them here means the server
            // can never come up against an unmigrated database
            PgStore::new(migration_pool.clone()).migrate().await?;
            migration_pool.close().await;
            let app = ptolemy_api::app_with_auth(store.clone(), auth);
            // drains webhook_deliveries; the queue is in the database, so a
            // restart picks up whatever the last run did not send
            let deliveries = ptolemy_api::spawn_delivery_worker(store.clone());
            let listener = tokio::net::TcpListener::bind(&bind).await?;
            tracing::info!("Ptolemy listening on {bind}");
            tracing::info!("Metrics available at http://{bind}/metrics");
            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown_signal())
                .await?;
            deliveries.abort();
            tracing::info!("Server shut down gracefully");
        }

        Commands::Migrate => {
            store.migrate().await?;
            println!("Migrations applied successfully.");
        }

        Commands::TwinPage {
            cmd: TwinPageCmd::Remove { address },
        } => {
            store.remove_twin_page(&address).await?;
            println!("The page {address} was taken down.");
        }

        Commands::Dataset { cmd } => match cmd {
            DatasetCmd::Create {
                name,
                srid,
                geometry_type,
                created_by,
                public,
            } => {
                let ds = Dataset {
                    id: Uuid::now_v7(),
                    name: name.clone(),
                    srid,
                    geometry_type: GeometryType::parse(&geometry_type)
                        .map_err(anyhow::Error::msg)?,
                    created_at: OffsetDateTime::now_utc(),
                    created_by,
                    external: None,
                    visibility: if public {
                        Visibility::Public
                    } else {
                        Visibility::Private
                    },
                    project_id: None,
                    native_srid: None,
                    native_crs_wkt: None,
                    source_catalog_id: None,
                };
                store.create_dataset(&ds, Some(&ds.created_by)).await?;
                println!("Created dataset '{}' ({})", name, ds.id);
            }
            DatasetCmd::List => {
                // the CLI holds database credentials, not a token, so it lists everything
                let datasets = store
                    .list_datasets(&ptolemy_storage::Reader {
                        bypass: true,
                        id: None,
                    })
                    .await?;
                for ds in datasets {
                    println!(
                        "{} | {} | srid={} | {}",
                        ds.id, ds.name, ds.srid, ds.created_by
                    );
                }
            }
            DatasetCmd::Show { id } => {
                let ds = store.get_dataset(id).await?;
                println!("{}", serde_json::to_string_pretty(&ds)?);
            }
        },

        Commands::Branch { cmd } => match cmd {
            BranchCmd::Create {
                dataset,
                name,
                fork_from,
                created_by,
            } => {
                let head = if let Some(src_id) = fork_from {
                    let src = store.get_branch(src_id).await?;
                    src.head
                } else {
                    None
                };
                let branch = Branch {
                    id: Uuid::now_v7(),
                    dataset_id: dataset,
                    name: name.clone(),
                    head,
                    created_at: OffsetDateTime::now_utc(),
                    created_by,
                };
                store
                    .create_branch(&branch, &ptolemy_storage::Writer::Unenforced)
                    .await?;
                println!("Created branch '{}' ({})", name, branch.id);
            }
            BranchCmd::List { dataset } => {
                let branches = store.list_branches(dataset).await?;
                for b in branches {
                    let head_str = b
                        .head
                        .map(|h| h.to_string())
                        .unwrap_or_else(|| "(empty)".to_string());
                    println!("{} | {} | head={}", b.id, b.name, head_str);
                }
            }
            BranchCmd::Show { id } => {
                let b = store.get_branch(id).await?;
                println!("{}", serde_json::to_string_pretty(&b)?);
            }
        },

        Commands::Commit {
            branch,
            message,
            author,
            geojson,
        } => {
            let ops = if let Some(path) = geojson {
                let parsed = parse_geojson_to_ops(&std::fs::read_to_string(&path)?)?;
                report_skipped(&parsed)?;
                parsed.ops
            } else {
                vec![]
            };
            let changeset = store
                .commit(
                    branch,
                    &message,
                    &author,
                    &ops,
                    &ptolemy_storage::Writer::Unenforced,
                )
                .await?;
            println!("Committed {} ({} operations)", changeset.id, ops.len());
        }

        Commands::Merge {
            source,
            target,
            author,
        } => {
            let result = store
                .merge(
                    source,
                    target,
                    &author,
                    &ptolemy_storage::Writer::Unenforced,
                )
                .await?;
            match result {
                ptolemy_storage::MergeResult::Success(cs) => {
                    println!("Merge successful: {}", cs.id);
                }
                ptolemy_storage::MergeResult::AlreadyUpToDate => {
                    println!("Already up to date");
                }
                ptolemy_storage::MergeResult::Conflicts(conflicts) => {
                    println!("Merge has {} conflict(s):", conflicts.len());
                    for c in &conflicts {
                        println!("  - feature {} conflict", c.feature_id);
                    }
                    std::process::exit(1);
                }
            }
        }

        Commands::Log { branch, limit } => {
            let history = store.get_branch_history(branch, limit).await?;
            for cs in history {
                let parent = cs
                    .parent_id
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "(root)".to_string());
                println!(
                    "{} | {} | {} | parent={}",
                    cs.id, cs.author, cs.message, parent
                );
            }
        }

        Commands::Features { branch } => {
            let features = store.list_features_at_head(branch).await?;
            // Output as GeoJSON FeatureCollection
            let fc = features_to_geojson(&features)?;
            println!("{}", serde_json::to_string_pretty(&fc)?);
        }

        Commands::Diff { from, to } => {
            let diff = store.diff(Some(from), to).await?;
            println!("{}", serde_json::to_string_pretty(&diff)?);
        }

        Commands::Import {
            branch,
            file,
            author,
            message,
        } => {
            let path = std::path::Path::new(&file);
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();

            let parsed = match ext.as_str() {
                "shp" => parse_shapefile_to_ops(path)?,
                "gpkg" => parse_geopackage_to_ops(path)?,
                _ => {
                    let content = std::fs::read_to_string(&file)?;
                    parse_geojson_to_ops(&content)?
                }
            };

            report_skipped(&parsed)?;
            let count = parsed.ops.len();
            let changeset = store
                .commit(
                    branch,
                    &message,
                    &author,
                    &parsed.ops,
                    &ptolemy_storage::Writer::Unenforced,
                )
                .await?;
            println!("Imported {} features as changeset {}", count, changeset.id);
        }

        Commands::Export { branch, output } => {
            let features = store.list_features_at_head(branch).await?;
            let fc = features_to_geojson(&features)?;
            let json = serde_json::to_string_pretty(&fc)?;
            if let Some(path) = output {
                std::fs::write(&path, &json)?;
                println!("Exported {} features to {}", features.len(), path);
            } else {
                println!("{json}");
            }
        }

        Commands::GpkgExport {
            branch,
            output,
            layer,
        } => {
            let features = store.list_features_at_head(branch).await?;
            export_geopackage(&features, &output, &layer)?;
            println!(
                "Exported {} features to GeoPackage: {}",
                features.len(),
                output
            );
        }

        Commands::Backup { output, custom } => {
            let format_flag = if custom { "-Fc" } else { "-Fp" };
            let mut command = std::process::Command::new("pg_dump");
            command.args([format_flag, "-f", &output, &cli.database_url]);
            run_postgres_client(command)?;
            println!("Backup written to {output}");
        }

        Commands::Restore { input, clean } => {
            run_postgres_client(restore_command(&cli.database_url, &input, clean)?)?;
            println!("Restore complete from {input}");
        }

        Commands::ApiKey { cmd } => match cmd {
            ApiKeyCmd::Create {
                name,
                role,
                expires_days,
            } => {
                let id = Uuid::now_v7();
                let key = generate_api_key();
                let key_hash = hash_api_key(&key);
                let key_prefix = api_key_prefix(&key_hash);
                let role_enum = match role.as_str() {
                    "admin" => "admin",
                    "editor" => "editor",
                    _ => "viewer",
                };
                let expires_at = if expires_days > 0 {
                    Some(OffsetDateTime::now_utc() + time::Duration::days(expires_days as i64))
                } else {
                    None
                };
                sqlx::query(
                    "INSERT INTO api_keys (id, name, key_hash, key_prefix, role, expires_at, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6, NOW())",
                )
                .bind(id)
                .bind(&name)
                .bind(&key_hash)
                .bind(&key_prefix)
                .bind(role_enum)
                .bind(expires_at)
                .execute(store.unguarded_pool())
                .await?;
                println!("API Key created (save this — it won't be shown again):");
                println!("  Key:  {key}");
                println!("  User ID: {}", api_key_subject(id));
                println!("  Name: {name}");
                println!("  Role: {role_enum}");
            }
            ApiKeyCmd::List => {
                let rows = sqlx::query_as::<_, (Uuid, String, String, String, Option<time::OffsetDateTime>)>(
                    "SELECT id, key_prefix, name, role, expires_at FROM api_keys WHERE revoked_at IS NULL ORDER BY created_at DESC",
                )
                .fetch_all(store.read_pool())
                .await?;
                println!(
                    "{:<16} {:<43} {:<20} {:<8} EXPIRES",
                    "PREFIX", "USER ID", "NAME", "ROLE"
                );
                for (id, prefix, name, role, expires) in rows {
                    let exp = expires
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "never".into());
                    let user_id = api_key_subject(id);
                    println!("{prefix:<16} {user_id:<43} {name:<20} {role:<8} {exp}");
                }
            }
            ApiKeyCmd::Revoke { key } => {
                let result = sqlx::query(
                    "UPDATE api_keys SET revoked_at = NOW() WHERE key_prefix = $1 OR key_hash = $2",
                )
                .bind(&key)
                .bind(hash_api_key(&key))
                .execute(store.unguarded_pool())
                .await?;
                if result.rows_affected() > 0 {
                    println!("API key revoked.");
                } else {
                    println!("No matching API key found.");
                }
            }
        },
    }

    Ok(())
}

fn run_postgres_client(mut command: std::process::Command) -> anyhow::Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command.status().with_context(|| {
        format!("could not run {program}, which is one of the PostgreSQL client tools")
    })?;
    anyhow::ensure!(status.success(), "{program} failed: {status}");
    Ok(())
}

fn restore_command(
    database_url: &str,
    input: &str,
    clean: bool,
) -> anyhow::Result<std::process::Command> {
    use std::io::Read;

    let mut first_bytes = Vec::new();
    std::fs::File::open(input)
        .with_context(|| format!("could not open {input}"))?
        .take(5)
        .read_to_end(&mut first_bytes)?;
    // pg_dump starts a custom format file with PGDMP
    if first_bytes == b"PGDMP" {
        let mut command = std::process::Command::new("pg_restore");
        if clean {
            command.args(["--clean", "--if-exists"]);
        }
        command.args(["-d", database_url, input]);
        return Ok(command);
    }
    anyhow::ensure!(
        !clean,
        "--clean needs a backup made with --custom, and {input} is plain SQL"
    );
    let mut command = std::process::Command::new("psql");
    command.args(["--no-psqlrc", "--quiet", "--single-transaction"]);
    // psql carries on after a failed statement and exits 0 without ON_ERROR_STOP
    command.args(["--set", "ON_ERROR_STOP=1", "-f", input, "-d", database_url]);
    Ok(command)
}

struct ParsedFeatures {
    ops: Vec<DiffOp>,
    skipped_without_geometry: usize,
}

fn report_skipped(parsed: &ParsedFeatures) -> anyhow::Result<()> {
    let skipped = parsed.skipped_without_geometry;
    if skipped == 0 {
        return Ok(());
    }
    anyhow::ensure!(
        !parsed.ops.is_empty(),
        "none of the {skipped} features has a geometry"
    );
    eprintln!("Skipped {skipped} features with no geometry");
    Ok(())
}

fn parse_geojson_to_ops(content: &str) -> anyhow::Result<ParsedFeatures> {
    let v: serde_json::Value = serde_json::from_str(content)?;
    let features = v["features"].as_array().ok_or_else(|| {
        anyhow::anyhow!("Expected GeoJSON FeatureCollection with 'features' array")
    })?;
    ensure_geojson_is_wgs84(&v)?;

    let mut ops = Vec::with_capacity(features.len());
    let mut skipped_without_geometry = 0;
    for (i, f) in features.iter().enumerate() {
        let geometry = &f["geometry"];
        if geometry.is_null() {
            skipped_without_geometry += 1;
            continue;
        }
        let geometry_wkb =
            geojson_to_wkb(geometry).map_err(|e| anyhow::anyhow!("feature {i}: {e}"))?;
        ops.push(DiffOp::Insert {
            feature_id: Uuid::now_v7(),
            geometry_wkb,
            properties: f.get("properties").cloned().unwrap_or(json!({})),
            native: None,
            valid_from: None,
            valid_to: None,
        });
    }
    Ok(ParsedFeatures {
        ops,
        skipped_without_geometry,
    })
}

fn features_to_geojson(features: &[ptolemy_core::Feature]) -> anyhow::Result<serde_json::Value> {
    let geojson_features = features
        .iter()
        .map(|f| {
            let geometry = wkb_to_geojson(&f.geometry_wkb)
                .map_err(|e| anyhow::anyhow!("feature {}: {e}", f.id))?;
            Ok(json!({
                "type": "Feature",
                "id": f.id.to_string(),
                "geometry": geometry,
                "properties": f.properties,
            }))
        })
        .collect::<anyhow::Result<Vec<serde_json::Value>>>()?;

    Ok(json!({
        "type": "FeatureCollection",
        "features": geojson_features,
    }))
}

fn dbase_number(number: f64) -> serde_json::Value {
    // dbase numeric columns of whole numbers are read as f64, which is exact up to 2^53
    if number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_992.0 {
        return json!(number as i64);
    }
    json!(number)
}

/// Import features from a Shapefile (.shp).
/// Reads the .shp and its companion .dbf for attributes.
fn parse_shapefile_to_ops(path: &std::path::Path) -> anyhow::Result<ParsedFeatures> {
    use shapefile::dbase::FieldValue;
    let reader =
        shapefile::read(path).map_err(|e| anyhow::anyhow!("Failed to read shapefile: {e}"))?;

    let mut ops = Vec::new();
    let mut skipped_without_geometry = 0;
    for (i, (shape, record)) in reader.into_iter().enumerate() {
        let geometry = shape_to_geometry(shape).map_err(|e| anyhow::anyhow!("feature {i}: {e}"))?;
        let Some(geometry) = geometry else {
            skipped_without_geometry += 1;
            continue;
        };
        let mut properties = serde_json::Map::new();
        for (name, value) in record.into_iter() {
            let json_val = match value {
                FieldValue::Character(Some(s)) => serde_json::Value::String(s),
                FieldValue::Numeric(Some(n)) => dbase_number(n),
                FieldValue::Float(Some(f)) => serde_json::Value::Number(
                    serde_json::Number::from_f64(f as f64).unwrap_or(0.into()),
                ),
                FieldValue::Integer(i) => json!(i),
                FieldValue::Double(d) => {
                    serde_json::Value::Number(serde_json::Number::from_f64(d).unwrap_or(0.into()))
                }
                FieldValue::Logical(Some(b)) => serde_json::Value::Bool(b),
                _ => serde_json::Value::Null,
            };
            properties.insert(name, json_val);
        }

        ops.push(DiffOp::Insert {
            feature_id: Uuid::now_v7(),
            geometry_wkb: geometry.to_wkb(CoordDimensions::xy())?,
            properties: serde_json::Value::Object(properties),
            native: None,
            valid_from: None,
            valid_to: None,
        });
    }
    Ok(ParsedFeatures {
        ops,
        skipped_without_geometry,
    })
}

fn shape_to_geometry(shape: shapefile::Shape) -> anyhow::Result<Option<Geometry<f64>>> {
    use shapefile::Shape;
    let geometry = match shape {
        Shape::NullShape => return Ok(None),
        Shape::Polygon(polygon) => Geometry::MultiPolygon(rings_to_polygons(polygon.rings())),
        Shape::PolygonM(polygon) => Geometry::MultiPolygon(rings_to_polygons(polygon.rings())),
        Shape::PolygonZ(polygon) => Geometry::MultiPolygon(rings_to_polygons(polygon.rings())),
        other => Geometry::try_from(other).map_err(anyhow::Error::msg)?,
    };
    Ok(match geometry {
        Geometry::MultiPolygon(mut parts) if parts.0.len() < 2 => {
            parts.0.pop().map(Geometry::Polygon)
        }
        Geometry::MultiLineString(mut parts) if parts.0.len() < 2 => {
            parts.0.pop().map(Geometry::LineString)
        }
        geometry => Some(geometry),
    })
}

fn rings_to_polygons<P>(rings: &[shapefile::PolygonRing<P>]) -> MultiPolygon<f64>
where
    P: Copy,
    Coord<f64>: From<P>,
{
    let mut polygons: Vec<Polygon<f64>> = Vec::new();
    let mut holes: Vec<LineString<f64>> = Vec::new();
    for ring in rings {
        let points: LineString<f64> = ring.points().iter().copied().map(Coord::from).collect();
        match ring {
            shapefile::PolygonRing::Outer(_) => polygons.push(Polygon::new(points, vec![])),
            shapefile::PolygonRing::Inner(_) => holes.push(points),
        }
    }
    for hole in holes {
        let smallest_around_hole = polygons
            .iter_mut()
            .filter(|polygon| encloses(polygon.exterior(), &hole))
            .min_by(|a, b| ring_area(a.exterior()).total_cmp(&ring_area(b.exterior())));
        match smallest_around_hole {
            Some(polygon) => polygon.interiors_push(hole),
            // shapefiles from some writers have counterclockwise exteriors
            None => polygons.push(Polygon::new(hole, vec![])),
        }
    }
    MultiPolygon(polygons)
}

fn encloses(exterior: &LineString<f64>, hole: &LineString<f64>) -> bool {
    let Some(edge) = hole.lines().find(|edge| edge.start != edge.end) else {
        return false;
    };
    // a hole may touch the exterior at a vertex, so an edge midpoint is tested
    let point = (edge.start + edge.end) / 2.0;
    let crossings = exterior
        .lines()
        .filter(|side| (side.start.y > point.y) != (side.end.y > point.y))
        .filter(|side| {
            let along = (point.y - side.start.y) / (side.end.y - side.start.y);
            point.x < side.start.x + along * (side.end.x - side.start.x)
        })
        .count();
    crossings % 2 == 1
}

fn ring_area(ring: &LineString<f64>) -> f64 {
    ring.lines()
        .map(|side| side.determinant())
        .sum::<f64>()
        .abs()
        / 2.0
}

/// Import features from a GeoPackage (.gpkg) file.
/// Reads the first feature table found in the GeoPackage.
fn parse_geopackage_to_ops(path: &std::path::Path) -> anyhow::Result<ParsedFeatures> {
    use rusqlite::Connection;

    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;

    // Find the first feature table
    let table_name: String = conn
        .query_row(
            "SELECT table_name FROM gpkg_contents WHERE data_type = 'features' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .map_err(|_| anyhow::anyhow!("No feature tables found in GeoPackage"))?;

    let (geom_col, organization, code): (String, String, i64) = conn.query_row(
        "SELECT g.column_name, s.organization, s.organization_coordsys_id
         FROM gpkg_geometry_columns g JOIN gpkg_spatial_ref_sys s ON s.srs_id = g.srs_id
         WHERE g.table_name = ?1",
        [&table_name],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    anyhow::ensure!(
        organization.eq_ignore_ascii_case("EPSG") && code == 4326,
        "layer {table_name} is in {organization}:{code}, reproject it to EPSG:4326 first"
    );

    // Read all features
    let mut stmt = conn.prepare(&format!("SELECT * FROM \"{table_name}\""))?;
    let col_count = stmt.column_count();
    let col_names: Vec<String> = (0..col_count)
        .map(|i| stmt.column_name(i).unwrap_or("").to_string())
        .collect();

    let mut ops = Vec::new();
    let mut skipped_without_geometry = 0;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let mut wkb = Vec::new();
        let mut properties = serde_json::Map::new();

        for (i, name) in col_names.iter().enumerate() {
            if name == &geom_col {
                // GeoPackage geometry: strip GP header (8 bytes) to get WKB
                if let Ok(blob) = row.get::<_, Vec<u8>>(i) {
                    if blob.len() > 8 && blob[0] == 0x47 && blob[1] == 0x50 {
                        // Standard GP header: magic(2) + version(1) + flags(1) + srs_id(4) = 8
                        let flags = blob[3];
                        let envelope_type = (flags >> 1) & 0x07;
                        let envelope_size = match envelope_type {
                            0 => 0,
                            1 => 32,
                            2 | 3 => 48,
                            4 => 64,
                            _ => 0,
                        };
                        let header_size = 8 + envelope_size;
                        if blob.len() > header_size {
                            wkb = blob[header_size..].to_vec();
                        }
                    } else {
                        wkb = blob;
                    }
                }
            } else if name == "fid" || name == "ogc_fid" {
                // Skip auto-increment primary key
            } else {
                // Try to extract as different types
                if let Ok(v) = row.get::<_, String>(i) {
                    properties.insert(name.clone(), serde_json::Value::String(v));
                } else if let Ok(v) = row.get::<_, i64>(i) {
                    properties.insert(name.clone(), json!(v));
                } else if let Ok(v) = row.get::<_, f64>(i)
                    && let Some(n) = serde_json::Number::from_f64(v)
                {
                    properties.insert(name.clone(), serde_json::Value::Number(n));
                }
            }
        }

        if wkb.is_empty() {
            skipped_without_geometry += 1;
            continue;
        }

        ops.push(DiffOp::Insert {
            feature_id: Uuid::now_v7(),
            geometry_wkb: wkb,
            properties: serde_json::Value::Object(properties),
            native: None,
            valid_from: None,
            valid_to: None,
        });
    }
    Ok(ParsedFeatures {
        ops,
        skipped_without_geometry,
    })
}

/// Export features to a GeoPackage (.gpkg) SQLite file.
/// Creates a minimal spec-compliant GeoPackage with the features as a layer.
fn export_geopackage(
    features: &[ptolemy_core::Feature],
    path: &str,
    layer_name: &str,
) -> anyhow::Result<()> {
    use rusqlite::Connection;

    // Remove file if exists
    if std::path::Path::new(path).exists() {
        std::fs::remove_file(path)?;
    }

    let conn = Connection::open(path)?;

    // Set GeoPackage application ID
    conn.execute_batch("PRAGMA application_id = 0x47504B47;")?; // 'GPKG'

    // Create GeoPackage metadata tables
    conn.execute_batch(
        "CREATE TABLE gpkg_spatial_ref_sys (
            srs_name TEXT NOT NULL,
            srs_id INTEGER NOT NULL PRIMARY KEY,
            organization TEXT NOT NULL,
            organization_coordsys_id INTEGER NOT NULL,
            definition TEXT NOT NULL,
            description TEXT
        );

        INSERT INTO gpkg_spatial_ref_sys VALUES
            ('WGS 84', 4326, 'EPSG', 4326,
             'GEOGCS[\"WGS 84\",DATUM[\"WGS_1984\",SPHEROID[\"WGS 84\",6378137,298.257223563]],PRIMEM[\"Greenwich\",0],UNIT[\"degree\",0.0174532925199433]]',
             'WGS 84 geographic coordinate system');

        CREATE TABLE gpkg_contents (
            table_name TEXT NOT NULL PRIMARY KEY,
            data_type TEXT NOT NULL,
            identifier TEXT UNIQUE,
            description TEXT DEFAULT '',
            last_change DATETIME NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
            min_x DOUBLE,
            min_y DOUBLE,
            max_x DOUBLE,
            max_y DOUBLE,
            srs_id INTEGER,
            CONSTRAINT fk_gc_r_srs_id FOREIGN KEY (srs_id) REFERENCES gpkg_spatial_ref_sys(srs_id)
        );

        CREATE TABLE gpkg_geometry_columns (
            table_name TEXT NOT NULL,
            column_name TEXT NOT NULL,
            geometry_type_name TEXT NOT NULL,
            srs_id INTEGER NOT NULL,
            z TINYINT NOT NULL,
            m TINYINT NOT NULL,
            CONSTRAINT pk_geom_cols PRIMARY KEY (table_name, column_name),
            CONSTRAINT fk_gc_tn FOREIGN KEY (table_name) REFERENCES gpkg_contents(table_name),
            CONSTRAINT fk_gc_srs FOREIGN KEY (srs_id) REFERENCES gpkg_spatial_ref_sys(srs_id)
        );"
    )?;

    // Create feature table
    conn.execute_batch(&format!(
        "CREATE TABLE \"{layer_name}\" (
            fid INTEGER PRIMARY KEY AUTOINCREMENT,
            feature_id TEXT NOT NULL,
            geom BLOB,
            properties TEXT
        );"
    ))?;

    // Register in gpkg_contents
    conn.execute(
        "INSERT INTO gpkg_contents (table_name, data_type, identifier, srs_id)
         VALUES (?1, 'features', ?1, 4326)",
        [layer_name],
    )?;

    // Register geometry column
    conn.execute(
        "INSERT INTO gpkg_geometry_columns (table_name, column_name, geometry_type_name, srs_id, z, m)
         VALUES (?1, 'geom', 'GEOMETRY', 4326, 0, 0)",
        [layer_name],
    )?;

    // Insert features
    let mut stmt = conn.prepare(&format!(
        "INSERT INTO \"{layer_name}\" (feature_id, geom, properties) VALUES (?1, ?2, ?3)"
    ))?;

    for feature in features {
        // GeoPackage uses its own binary format (GP header + WKB)
        let gpkg_geom = wkb_to_gpkg_binary(&feature.geometry_wkb);
        let props_str = serde_json::to_string(&feature.properties)?;
        stmt.execute(rusqlite::params![
            feature.id.to_string(),
            gpkg_geom,
            props_str,
        ])?;
    }

    Ok(())
}

/// Wrap WKB in a GeoPackage binary header.
/// GeoPackage Binary format: magic (2) + version (1) + flags (1) + srs_id (4) + WKB
fn wkb_to_gpkg_binary(wkb: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8 + wkb.len());
    buf.push(0x47); // 'G'
    buf.push(0x50); // 'P'
    buf.push(0x00); // version 0
    buf.push(0x01); // flags: little-endian, no envelope
    // SRS ID 4326 as little-endian i32
    buf.extend_from_slice(&4326i32.to_le_bytes());
    buf.extend_from_slice(wkb);
    buf
}

/// Wait for SIGINT (Ctrl+C) or SIGTERM for graceful shutdown.
async fn shutdown_signal() {
    use tokio::signal;

    let ctrl_c = async {
        signal::ctrl_c().await.expect("failed to listen for Ctrl+C");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to listen for SIGTERM")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => { tracing::info!("Received Ctrl+C, shutting down..."); }
        _ = terminate => { tracing::info!("Received SIGTERM, shutting down..."); }
    }
}

/// Generate a `ptk_` API key from a CSPRNG. The stored prefix is not taken
/// from this string; callers derive it from the hash so two keys minted in
/// the same millisecond still revoke independently.
fn generate_api_key() -> String {
    format!("ptk_{}", Uuid::new_v4().simple())
}

/// First 12 hex chars of the key hash, with a `ptk_` prefix. Unique per key
/// because the hash is.
fn api_key_prefix(key_hash: &str) -> String {
    format!("ptk_{}", &key_hash[..12])
}

/// Hash an API key for storage (SHA-256).
///
/// `api_keys.key_hash` holds these strings, so the encoding has to stay byte
/// for byte what it always was or no stored key matches again.
fn hash_api_key(key: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
fn api_key_revoke_matches(stored_prefix: &str, stored_hash: &str, given: &str) -> bool {
    given == stored_prefix || hash_api_key(given) == stored_hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_geojson_point() {
        let geojson = r#"{
            "type": "FeatureCollection",
            "features": [{
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [-1.5, 52.0]},
                "properties": {"name": "Test"}
            }]
        }"#;
        let ops = parse_geojson_to_ops(geojson).unwrap().ops;
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            DiffOp::Insert {
                geometry_wkb,
                properties,
                ..
            } => {
                assert_eq!(geometry_wkb.len(), 21); // WKB point: 1 + 4 + 8 + 8
                assert_eq!(properties["name"], "Test");
            }
            _ => panic!("Expected Insert op"),
        }
    }

    #[test]
    fn geojson_in_another_crs_is_refused() {
        let collection = |crs: &str| {
            json!({
                "type": "FeatureCollection",
                "crs": {"type": "name", "properties": {"name": crs}},
                "features": [{
                    "type": "Feature",
                    "geometry": {"type": "Point", "coordinates": [-8837348.0, 5410645.0]},
                    "properties": {}
                }]
            })
            .to_string()
        };

        let Err(error) = parse_geojson_to_ops(&collection("EPSG:3857")) else {
            panic!("Expected the file to be refused");
        };
        assert!(error.to_string().contains("EPSG:3857"), "{error}");
        assert!(parse_geojson_to_ops(&collection("urn:ogc:def:crs:OGC:1.3:CRS84")).is_ok());
    }

    fn backup_starting_with(bytes: &[u8]) -> TemporaryFile {
        let path = std::env::temp_dir().join(format!("{}.backup", Uuid::now_v7()));
        std::fs::write(&path, bytes).unwrap();
        TemporaryFile(path)
    }

    fn command_line(command: &std::process::Command) -> Vec<&str> {
        std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|part| part.to_str().unwrap())
            .collect()
    }

    #[test]
    fn a_plain_sql_backup_is_restored_by_psql() {
        let backup = backup_starting_with(b"--\n-- PostgreSQL database dump\n--\n\\restrict abc\n");
        let input = backup.0.to_str().unwrap();

        let command = restore_command("postgres://db", input, false).unwrap();

        let words = command_line(&command);
        assert_eq!(words[0], "psql");
        assert!(words.contains(&"ON_ERROR_STOP=1"), "{words:?}");
        assert!(words.ends_with(&["-f", input, "-d", "postgres://db"]));
        assert!(restore_command("postgres://db", input, true).is_err());
    }

    #[test]
    fn a_custom_format_backup_is_restored_by_pg_restore() {
        let backup = backup_starting_with(b"PGDMP\x01\x10\x00");
        let input = backup.0.to_str().unwrap();

        let command = restore_command("postgres://db", input, true).unwrap();

        assert_eq!(
            command_line(&command),
            [
                "pg_restore",
                "--clean",
                "--if-exists",
                "-d",
                "postgres://db",
                input
            ]
        );
    }

    #[test]
    fn parse_geojson_linestring() {
        let geojson = r#"{
            "type": "FeatureCollection",
            "features": [{
                "type": "Feature",
                "geometry": {"type": "LineString", "coordinates": [[0,0],[1,1],[2,2]]},
                "properties": {}
            }]
        }"#;
        let ops = parse_geojson_to_ops(geojson).unwrap().ops;
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            DiffOp::Insert { geometry_wkb, .. } => {
                // WKB LineString: 1 (byte order) + 4 (type) + 4 (num_points) + 3*16 (coords)
                assert_eq!(geometry_wkb.len(), 1 + 4 + 4 + 3 * 16);
            }
            _ => panic!("Expected Insert op"),
        }
    }

    #[test]
    fn parse_geojson_polygon() {
        let geojson = r#"{
            "type": "FeatureCollection",
            "features": [{
                "type": "Feature",
                "geometry": {"type": "Polygon", "coordinates": [[[0,0],[1,0],[1,1],[0,1],[0,0]]]},
                "properties": {"area": 1.0}
            }]
        }"#;
        let ops = parse_geojson_to_ops(geojson).unwrap().ops;
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            DiffOp::Insert { properties, .. } => {
                assert_eq!(properties["area"], 1.0);
            }
            _ => panic!("Expected Insert op"),
        }
    }

    #[test]
    fn parse_geojson_multiple_features() {
        let geojson = r#"{
            "type": "FeatureCollection",
            "features": [
                {"type": "Feature", "geometry": {"type": "Point", "coordinates": [0,0]}, "properties": {"id": 1}},
                {"type": "Feature", "geometry": {"type": "Point", "coordinates": [1,1]}, "properties": {"id": 2}},
                {"type": "Feature", "geometry": {"type": "Point", "coordinates": [2,2]}, "properties": {"id": 3}}
            ]
        }"#;
        let ops = parse_geojson_to_ops(geojson).unwrap().ops;
        assert_eq!(ops.len(), 3);
    }

    fn feature_with(geometry_wkb: Vec<u8>) -> ptolemy_core::Feature {
        ptolemy_core::Feature {
            id: Uuid::now_v7(),
            dataset_id: Uuid::now_v7(),
            geometry_wkb,
            properties: json!({"name": "x"}),
            valid_from: None,
            valid_to: None,
        }
    }

    fn geometries_after_import_and_export(parsed: ParsedFeatures) -> Vec<serde_json::Value> {
        let features: Vec<ptolemy_core::Feature> = parsed
            .ops
            .into_iter()
            .map(|op| match op {
                DiffOp::Insert { geometry_wkb, .. } => feature_with(geometry_wkb),
                _ => panic!("Expected Insert op"),
            })
            .collect();
        let collection = features_to_geojson(&features).unwrap();
        collection["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|feature| feature["geometry"].clone())
            .collect()
    }

    #[test]
    fn every_geojson_geometry_type_survives_import_and_export() {
        let square = json!([[0, 0], [4, 0], [4, 4], [0, 4], [0, 0]]);
        let hole = json!([[1, 1], [1, 2], [2, 2], [2, 1], [1, 1]]);
        let far_square = json!([[9, 9], [10, 9], [10, 10], [9, 9]]);
        let geometries = vec![
            json!({"type": "Point", "coordinates": [-1.5, 52]}),
            json!({"type": "LineString", "coordinates": [[0, 0], [1, 1]]}),
            json!({"type": "Polygon", "coordinates": [square, hole]}),
            json!({"type": "MultiPoint", "coordinates": [[1, 2], [3, 4]]}),
            json!({"type": "MultiLineString", "coordinates": [[[0, 0], [1, 1]], [[2, 2], [3, 3]]]}),
            json!({"type": "MultiPolygon", "coordinates": [[square, hole], [far_square]]}),
            json!({"type": "GeometryCollection", "geometries": [
                {"type": "Point", "coordinates": [1, 2]},
                {"type": "LineString", "coordinates": [[0, 0], [1, 1]]},
            ]}),
        ];
        let features: Vec<serde_json::Value> = geometries
            .iter()
            .map(|geometry| json!({"type": "Feature", "geometry": geometry, "properties": {}}))
            .collect();
        let collection = json!({"type": "FeatureCollection", "features": features}).to_string();

        let parsed = parse_geojson_to_ops(&collection).unwrap();

        assert_eq!(geometries_after_import_and_export(parsed), geometries);
    }

    #[test]
    fn geojson_feature_without_geometry_is_skipped_and_counted() {
        let collection = json!({"type": "FeatureCollection", "features": [
            {"type": "Feature", "geometry": null, "properties": {}},
            {"type": "Feature", "geometry": {"type": "Point", "coordinates": [1, 2]}, "properties": {}},
        ]});

        let parsed = parse_geojson_to_ops(&collection.to_string()).unwrap();

        assert_eq!(parsed.skipped_without_geometry, 1);
        assert_eq!(
            geometries_after_import_and_export(parsed),
            [json!({"type": "Point", "coordinates": [1, 2]})]
        );
    }

    #[test]
    fn import_with_no_geometry_at_all_is_an_error() {
        let parsed = ParsedFeatures {
            ops: vec![],
            skipped_without_geometry: 3,
        };
        assert!(report_skipped(&parsed).is_err());
    }

    fn square_ring(min: f64, max: f64) -> Vec<shapefile::Point> {
        [(min, min), (min, max), (max, max), (max, min), (min, min)]
            .map(|(x, y)| shapefile::Point::new(x, y))
            .to_vec()
    }

    #[test]
    fn shapefile_hole_goes_to_the_smallest_exterior_around_it() {
        use shapefile::PolygonRing::{Inner, Outer};
        let shape = shapefile::Shape::Polygon(shapefile::Polygon::with_rings(vec![
            Outer(square_ring(0.0, 10.0)),
            Outer(square_ring(4.0, 6.0)),
            Outer(square_ring(20.0, 30.0)),
            Inner(square_ring(3.0, 7.0)),
            Inner(square_ring(4.5, 5.0)),
        ]));

        let Some(Geometry::MultiPolygon(parts)) = shape_to_geometry(shape).unwrap() else {
            panic!("Expected a MultiPolygon");
        };

        let first_corners: Vec<(f64, Vec<f64>)> = parts
            .iter()
            .map(|part| {
                let holes = part.interiors().iter().map(|hole| hole[0].x).collect();
                (part.exterior()[0].x, holes)
            })
            .collect();
        assert_eq!(
            first_corners,
            [(0.0, vec![3.0]), (4.0, vec![4.5]), (20.0, vec![])]
        );
    }

    #[test]
    fn shapefile_counterclockwise_exterior_is_a_polygon() {
        let shape = shapefile::Shape::Polygon(shapefile::Polygon::with_rings(vec![
            shapefile::PolygonRing::Inner(square_ring(0.0, 10.0)),
        ]));

        let Some(Geometry::Polygon(polygon)) = shape_to_geometry(shape).unwrap() else {
            panic!("Expected a Polygon");
        };

        assert_eq!(polygon.exterior().0.len(), 5);
        assert!(polygon.interiors().is_empty());
    }

    #[test]
    fn shapefile_lines_and_points_keep_every_part() {
        use shapefile::{Multipoint, Point, Polyline, Shape};
        let part = |start: f64| vec![Point::new(start, 0.0), Point::new(start + 1.0, 0.0)];

        let one_part = shape_to_geometry(Shape::Polyline(Polyline::new(part(0.0)))).unwrap();
        let two_parts = Polyline::with_parts(vec![part(0.0), part(5.0)]);
        let two_parts = shape_to_geometry(Shape::Polyline(two_parts)).unwrap();
        let points = shape_to_geometry(Shape::Multipoint(Multipoint::new(part(0.0)))).unwrap();

        assert!(
            matches!(one_part, Some(Geometry::LineString(_))),
            "{one_part:?}"
        );
        assert!(
            matches!(&two_parts, Some(Geometry::MultiLineString(lines)) if lines.0.len() == 2),
            "{two_parts:?}"
        );
        assert!(
            matches!(&points, Some(Geometry::MultiPoint(points)) if points.0.len() == 2),
            "{points:?}"
        );
        assert_eq!(shape_to_geometry(Shape::NullShape).unwrap(), None);
    }

    struct TemporaryFile(std::path::PathBuf);

    impl Drop for TemporaryFile {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).unwrap();
        }
    }

    fn exported_geopackage(features: &[ptolemy_core::Feature]) -> TemporaryFile {
        let path = std::env::temp_dir().join(format!("{}.gpkg", Uuid::now_v7()));
        export_geopackage(features, path.to_str().unwrap(), "features").unwrap();
        TemporaryFile(path)
    }

    #[test]
    fn geopackage_row_without_geometry_is_skipped_and_counted() {
        let lines =
            json!({"type": "MultiLineString", "coordinates": [[[0, 0], [1, 1]], [[2, 2], [3, 3]]]});
        let file = exported_geopackage(&[feature_with(geojson_to_wkb(&lines).unwrap())]);
        rusqlite::Connection::open(&file.0)
            .unwrap()
            .execute("INSERT INTO features (feature_id) VALUES ('none')", [])
            .unwrap();

        let parsed = parse_geopackage_to_ops(&file.0).unwrap();

        assert_eq!(parsed.skipped_without_geometry, 1);
        assert_eq!(geometries_after_import_and_export(parsed), [lines]);
    }

    #[test]
    fn geopackage_integer_and_real_columns_keep_their_types() {
        let point = json!({"type": "Point", "coordinates": [1.0, 2.0]});
        let file = exported_geopackage(&[feature_with(geojson_to_wkb(&point).unwrap())]);
        rusqlite::Connection::open(&file.0)
            .unwrap()
            .execute_batch(
                "ALTER TABLE features ADD COLUMN lanes INTEGER;
                 ALTER TABLE features ADD COLUMN width REAL;
                 UPDATE features SET lanes = 2, width = 3.5;",
            )
            .unwrap();

        let parsed = parse_geopackage_to_ops(&file.0).unwrap();

        let [DiffOp::Insert { properties, .. }] = &parsed.ops[..] else {
            panic!("Expected one insert");
        };
        assert_eq!(properties["lanes"], json!(2));
        assert_eq!(properties["width"], json!(3.5));
    }

    #[test]
    fn shapefile_whole_numbers_are_integers() {
        use shapefile::dbase::{FieldValue, Record, TableWriterBuilder};
        let folder = std::env::temp_dir().join(Uuid::now_v7().to_string());
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("roads.shp");
        let table = TableWriterBuilder::new()
            .add_numeric_field("lanes".try_into().unwrap(), 10, 0)
            .add_numeric_field("width".try_into().unwrap(), 10, 2);
        let mut record = Record::default();
        record.insert("lanes".into(), FieldValue::Numeric(Some(2.0)));
        record.insert("width".into(), FieldValue::Numeric(Some(2.5)));
        let mut writer = shapefile::Writer::from_path(&path, table).unwrap();
        writer
            .write_shape_and_record(&shapefile::Point::new(1.0, 2.0), &record)
            .unwrap();
        drop(writer);

        let parsed = parse_shapefile_to_ops(&path).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();

        let [DiffOp::Insert { properties, .. }] = &parsed.ops[..] else {
            panic!("Expected one insert");
        };
        assert_eq!(*properties, json!({"lanes": 2, "width": 2.5}));
    }

    #[test]
    fn geopackage_layer_in_another_crs_is_refused() {
        let point = json!({"type": "Point", "coordinates": [500000.0, 180000.0]});
        let file = exported_geopackage(&[feature_with(geojson_to_wkb(&point).unwrap())]);
        rusqlite::Connection::open(&file.0)
            .unwrap()
            .execute_batch(
                "INSERT INTO gpkg_spatial_ref_sys VALUES ('British National Grid', 27700, 'EPSG', 27700, '', '');
                 UPDATE gpkg_geometry_columns SET srs_id = 27700;",
            )
            .unwrap();

        let Err(error) = parse_geopackage_to_ops(&file.0) else {
            panic!("Expected the layer to be refused");
        };
        assert!(error.to_string().contains("EPSG:27700"), "{error}");
    }

    #[test]
    fn geopackage_binary_header() {
        let wkb = geojson_to_wkb(&json!({"type": "Point", "coordinates": [1.0, 2.0]})).unwrap();
        let gpkg = wkb_to_gpkg_binary(&wkb);
        assert_eq!(gpkg[0], 0x47); // 'G'
        assert_eq!(gpkg[1], 0x50); // 'P'
        assert_eq!(gpkg[2], 0x00); // version
        assert_eq!(gpkg[3], 0x01); // flags
        // SRS ID 4326 as LE i32
        let srs = i32::from_le_bytes([gpkg[4], gpkg[5], gpkg[6], gpkg[7]]);
        assert_eq!(srs, 4326);
        // Rest is WKB
        assert_eq!(&gpkg[8..], &wkb[..]);
    }

    #[test]
    fn api_key_generation() {
        let key = generate_api_key();
        assert!(key.starts_with("ptk_"));
        assert!(key.len() > 20);
        let other = generate_api_key();
        assert_ne!(key, other);
    }

    #[test]
    fn api_key_generation_is_not_a_clock_function() {
        let keys: Vec<String> = (0..8).map(|_| generate_api_key()).collect();
        let unique: std::collections::HashSet<_> = keys.iter().cloned().collect();
        assert_eq!(unique.len(), keys.len());
    }

    #[test]
    fn two_keys_have_different_prefixes() {
        let a = generate_api_key();
        let b = generate_api_key();
        let prefix_a = api_key_prefix(&hash_api_key(&a));
        let prefix_b = api_key_prefix(&hash_api_key(&b));
        assert_ne!(prefix_a, prefix_b);
        assert_eq!(prefix_a.len(), 16);
        assert_eq!(prefix_a, format!("ptk_{}", &hash_api_key(&a)[..12]));
        // the stored prefix is not a leading slice of the raw secret
        assert_ne!(prefix_a, &a[..8]);
    }

    #[test]
    fn revoke_by_one_prefix_does_not_match_another_key() {
        let a = generate_api_key();
        let b = generate_api_key();
        let hash_a = hash_api_key(&a);
        let hash_b = hash_api_key(&b);
        let prefix_a = api_key_prefix(&hash_a);
        let prefix_b = api_key_prefix(&hash_b);

        assert!(api_key_revoke_matches(&prefix_a, &hash_a, &prefix_a));
        assert!(api_key_revoke_matches(&prefix_a, &hash_a, &a));
        assert!(!api_key_revoke_matches(&prefix_b, &hash_b, &prefix_a));
        assert!(!api_key_revoke_matches(&prefix_b, &hash_b, &a));
    }

    #[test]
    fn api_key_hashing() {
        let key = "ptk_test_key_12345";
        let hash1 = hash_api_key(key);
        let hash2 = hash_api_key(key);
        assert_eq!(hash1, hash2); // deterministic
        assert_ne!(hash1, hash_api_key("different_key")); // different keys → different hashes
        assert_eq!(hash1.len(), 64); // SHA-256 hex = 64 chars
        // this digest holds two 0x00 bytes, so a dropped zero pad fails here
        assert_eq!(
            hash1,
            "6c8a16a1b715daad00a766ad25d32d65e8d70d02e64451fa7602590eb8a1368e"
        );
    }

    #[test]
    fn geopackage_import_nonexistent_file() {
        let result = parse_geopackage_to_ops(std::path::Path::new("/nonexistent.gpkg"));
        assert!(result.is_err());
    }

    #[test]
    fn shapefile_import_nonexistent_file() {
        let result = parse_shapefile_to_ops(std::path::Path::new("/nonexistent.shp"));
        assert!(result.is_err());
    }
}
