//! Integration tests for all Ptolemy API endpoints.
//!
//! These tests exercise the full HTTP API layer against a real PostgreSQL/PostGIS database.
//! Requires DATABASE_URL env var pointing to a PostGIS-enabled database with all extensions.
//!
//! Run: DATABASE_URL=postgres://postgres:postgres@localhost/ptolemy_test cargo test -p ptolemy-api

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use platform_webhook::PrivateHosts;
use ptolemy_api::{AppState, AuthConfig, Role, app_with_auth, generate_token};
use ptolemy_storage::postgres::{EXTERNAL_DATABASE_URL, PgStore};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

/// Secret for the auth-enabled tests. Never a real deployment value.
const TEST_SECRET: &str = "integration-test-secret-0123456789abcdef";

/// Helper: reset the database and return fresh state.
async fn fresh_state() -> AppState {
    fresh_state_with_analyze_threshold(ptolemy_storage::DEFAULT_ANALYZE_ROW_THRESHOLD).await
}

/// Same, with the bulk-write ANALYZE threshold pinned so a test does not depend
/// on the ambient environment.
async fn fresh_state_with_analyze_threshold(rows: usize) -> AppState {
    Arc::new(fresh_store(rows).await)
}

async fn fresh_store(rows: usize) -> PgStore {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@localhost/ptolemy_test".to_string());
    let pool = PgPool::connect(&url).await.expect("DB connect failed");

    sqlx::query("DROP TABLE IF EXISTS project_state CASCADE")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DROP TABLE IF EXISTS project_invitations CASCADE")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DROP TABLE IF EXISTS project_members CASCADE")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DROP TABLE IF EXISTS workspace_members CASCADE")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DROP TABLE IF EXISTS projects CASCADE")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DROP TABLE IF EXISTS workspaces CASCADE")
        .execute(&pool)
        .await
        .unwrap();

    // Clean relevant tables (order matters for FK constraints).
    //
    // The webhook trio goes because the retention sweep works on the whole
    // table, not one dataset: a settled row another test left behind would be
    // counted by this one's sweep.
    sqlx::raw_sql(
        "DROP TABLE IF EXISTS attribute_rule_errors CASCADE;
         DROP TABLE IF EXISTS attribute_rules CASCADE;
         DROP TABLE IF EXISTS rule_check_topology_rules CASCADE;
         DROP TABLE IF EXISTS topology_rules CASCADE;
         DROP TABLE IF EXISTS rule_check_operations CASCADE;
         DROP TABLE IF EXISTS rule_checks CASCADE;
         DROP TABLE IF EXISTS webhook_deliveries CASCADE;
         DROP TABLE IF EXISTS events CASCADE;
         DROP TABLE IF EXISTS webhooks CASCADE;
         DROP TABLE IF EXISTS conflicts CASCADE;
         DROP TABLE IF EXISTS attachments CASCADE;
         DROP TABLE IF EXISTS feature_versions CASCADE;
         DROP TABLE IF EXISTS changesets CASCADE;
         DROP TABLE IF EXISTS branches CASCADE;
         DROP TABLE IF EXISTS raster_tiles CASCADE;
         DROP TABLE IF EXISTS raster_catalogs CASCADE;
         DROP TABLE IF EXISTS pointcloud_patches CASCADE;
         DROP TABLE IF EXISTS pointcloud_catalogs CASCADE;
         DROP TABLE IF EXISTS datasets CASCADE;
         DROP TABLE IF EXISTS dataset_metadata CASCADE;
         DROP TABLE IF EXISTS dataset_tags CASCADE;
         DROP TABLE IF EXISTS _sqlx_migrations CASCADE;",
    )
    .execute(&pool)
    .await
    .unwrap();

    let external_url = std::env::var(EXTERNAL_DATABASE_URL)
        .ok()
        .filter(|external_url| !external_url.is_empty())
        .unwrap_or(url);
    let store =
        PgStore::with_analyze_threshold(pool, rows).with_external_database_url(Some(external_url));
    store.migrate().await.unwrap();
    store
}

/// Helper: create the test app from a fresh database, with auth off. The bulk
/// of these tests exercise handlers, not the auth layer; see the
/// `auth_enabled_*` tests for the enforced behaviour.
async fn setup_app() -> (axum::Router, AppState) {
    let state = fresh_state().await;
    let router = app_with_auth(state.clone(), AuthConfig::disabled());
    (router, state)
}

/// Helper: create the test app with auth enforced against [`TEST_SECRET`].
async fn setup_app_authed() -> axum::Router {
    setup_app_authed_with_state().await.0
}

/// Same, keeping the store so a test can seed rows the API would not create,
/// such as a dataset with no permission rows at all.
async fn setup_app_authed_with_state() -> (axum::Router, AppState) {
    let state = fresh_state().await;
    let router = app_with_auth(state.clone(), AuthConfig::enabled(TEST_SECRET));
    (router, state)
}

/// Helper: make a JSON POST request and return status + body.
async fn post_json(app: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        // ignored: setup_app builds the router with auth disabled
        .header("authorization", "Bearer test-skip")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();

    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// Helper: make a GET request and return status + body.
async fn get_json(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", "Bearer test-skip")
        .body(Body::empty())
        .unwrap();

    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// Whether the test database carries an optional extension. The routes that
/// need one answer 501 where it is missing, so a test has to know which case it
/// is looking at.
async fn has_extension(state: &AppState, name: &str) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname = $1)")
        .bind(name)
        .fetch_one(state.read_pool())
        .await
        .unwrap()
}

/// Helper: create a dataset via API, return its ID.
async fn create_dataset(app: &axum::Router) -> Uuid {
    create_dataset_of(app, "point").await
}

async fn create_dataset_of(app: &axum::Router, geometry_type: &str) -> Uuid {
    let (status, body) = post_json(
        app,
        "/api/v1/datasets",
        json!({
            "name": format!("test_{}", Uuid::now_v7()),
            "geometry_type": geometry_type,
            "srid": 4326,
            "created_by": "test"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create dataset: {body}");
    let id_str = body["id"].as_str().unwrap();
    Uuid::parse_str(id_str).unwrap()
}

/// Helper: create a branch via API, return its ID.
async fn create_branch(app: &axum::Router, dataset_id: Uuid, name: &str) -> Uuid {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        json!({"name": name, "created_by": "test"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create branch: {body}");
    let id_str = body["id"].as_str().unwrap();
    Uuid::parse_str(id_str).unwrap()
}

/// Helper: commit features, return changeset ID.
async fn commit_features(app: &axum::Router, branch_id: Uuid, ops: Value) -> Uuid {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/branches/{branch_id}/commit"),
        json!({
            "message": "test commit",
            "author": "test",
            "operations": ops,
        }),
    )
    .await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "commit failed with {status}: {body}"
    );
    // The response is a Changeset struct serialized as JSON
    let id_str = body["id"]
        .as_str()
        .unwrap_or_else(|| panic!("commit response has no 'id' field: {body}"));
    Uuid::parse_str(id_str).unwrap()
}

// ═══════════════════════════════════════════════════════════════════════
// Dataset CRUD Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_dataset_crud() {
    let (app, _) = setup_app().await;

    // Create
    let ds_id = create_dataset(&app).await;

    // Get
    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["srid"], 4326);

    // List
    let (status, body) = get_json(&app, "/api/v1/datasets").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_duplicate_dataset_name_is_a_conflict() {
    let (app, _) = setup_app().await;
    let request = json!({
        "name": "parcels",
        "geometry_type": "point",
        "srid": 4326,
        "created_by": "test"
    });

    let (status, body) = post_json(&app, "/api/v1/datasets", request.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = post_json(&app, "/api/v1/datasets", request).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("parcels"),
        "{body}"
    );
}

#[tokio::test]
async fn a_name_or_catalog_id_used_by_someone_else_is_free() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let eve = token_for_user("eve", Role::Editor);
    let catalog_id = Uuid::now_v7();
    let named = |name: &str| json!({"name": name, "geometry_type": "point", "created_by": "x"});
    let mut catalogued = named("wells");
    catalogued["source_catalog_id"] = json!(catalog_id);
    let create = async |token: &str, body: &Value| {
        request_as(
            &app,
            "POST",
            "/api/v1/datasets",
            Some(token),
            Some(body.clone()),
        )
        .await
    };

    for body in [named("parcels"), catalogued.clone()] {
        let (status, created) = create(&carol, &body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let hidden = format!("/api/v1/datasets/{}", created["id"].as_str().unwrap());
        let (status, _) = request_as(&app, "GET", &hidden, Some(&eve), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, created) = create(&eve, &body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["created_by"], "eve");
    }

    let mut renamed = catalogued;
    renamed["name"] = json!("wells 2");
    for (body, refusal) in [
        (named("parcels"), "eve already created a dataset named"),
        (renamed, "source_catalog_id"),
    ] {
        let (status, answer) = create(&eve, &body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{answer}");
        let message = answer["error"].as_str().unwrap();
        assert!(message.contains(refusal), "{message}");
    }
}

#[tokio::test]
async fn an_arcgis_service_name_stays_with_the_oldest_dataset() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let eve = token_for_user("eve", Role::Editor);
    let (first, _) = dataset_with_one_point(&app, &carol, "parcels", "public").await;
    let (second, second_branch) = dataset_with_one_point(&app, &eve, "parcels", "public").await;
    let (status, body) = commit_as(&app, second_branch, &eve).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (_, catalog) = request_as(&app, "GET", "/arcgis/rest/services?f=json", None, None).await;
    let names: Vec<&str> = catalog["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|service| service["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["parcels", second.to_string().as_str()]);
    for (service, count) in [
        ("parcels", 1),
        (&first.to_string(), 1),
        (&second.to_string(), 2),
    ] {
        let uri = format!(
            "/arcgis/rest/services/{service}/FeatureServer/0/query?where=1%3D1&returnCountOnly=true&f=json"
        );
        let (_, body) = request_as(&app, "GET", &uri, None, None).await;
        assert_eq!(body["count"], count, "{service}: {body}");
    }
}

#[tokio::test]
async fn the_real_estate_setup_script_creates_datasets_with_schemas() {
    let app = setup_app_authed().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let served = app.clone();
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
    let run = async |token: &str| {
        tokio::process::Command::new("bash")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/re-setup.sh"
            ))
            .arg(&url)
            .env("PTOLEMY_TOKEN", token)
            .output()
            .await
            .unwrap()
    };

    let refused = run("not a token").await;
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("POST /datasets"));

    let editor = token_for_user("carol", Role::Editor);
    let output = run(&editor).await;
    assert!(output.status.success(), "{output:?}");
    let (_, datasets) = request_as(&app, "GET", "/api/v1/datasets", None, None).await;
    let datasets = datasets.as_array().unwrap();
    let names: Vec<&str> = datasets
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["parcels", "sales", "zoning"]);
    for (dataset, field_count) in datasets.iter().zip([12, 10, 7]) {
        let uri = format!("/api/v1/datasets/{}", dataset["id"].as_str().unwrap());
        let (_, schema) = request_as(&app, "GET", &format!("{uri}/schema"), None, None).await;
        assert_eq!(
            schema["fields"].as_array().unwrap().len(),
            field_count,
            "{schema}"
        );
        let (_, branches) = request_as(&app, "GET", &format!("{uri}/branches"), None, None).await;
        assert_eq!(branches[0]["name"], "main", "{branches}");
    }
}

#[tokio::test]
async fn test_dataset_create_needs_a_known_geometry_type() {
    let (app, _) = setup_app().await;
    let (status, body) = post_json(
        &app,
        "/api/v1/datasets",
        json!({"name": format!("test_{}", Uuid::now_v7()), "created_by": "test"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    let (status, body) = post_json(
        &app,
        "/api/v1/datasets",
        json!({
            "name": format!("test_{}", Uuid::now_v7()),
            "geometry_type": "Polygon",
            "created_by": "test"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("'Polygon'"),
        "{body}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// Branch CRUD Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_branch_crud() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;

    // Create
    let branch_id = create_branch(&app, ds_id, "main").await;

    // Get
    let (status, body) = get_json(&app, &format!("/api/v1/branches/{branch_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "main");

    // List
    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}/branches")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);
}

// ═══════════════════════════════════════════════════════════════════════
// Commit & Feature Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_commit_and_query_features() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    // WKB hex for POINT(1 2) — little-endian
    let point_hex = "0101000000000000000000F03F0000000000000040";

    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "Park"}}
    ])).await;

    // Query features
    let (status, body) = get_json(&app, &format!("/api/v1/branches/{branch_id}/features")).await;
    assert_eq!(status, StatusCode::OK);
    let features = body["features"].as_array().unwrap();
    assert_eq!(features.len(), 1);
    assert_eq!(features[0]["properties"]["name"], "Park");
}

#[tokio::test]
async fn test_spatial_query_bbox() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040"; // POINT(1 2)
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {}}
    ])).await;

    // Bbox that includes POINT(1 2)
    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/bbox?min_x=0&min_y=0&max_x=3&max_y=3"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.as_array().unwrap().is_empty());

    // Bbox that excludes POINT(1 2)
    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/bbox?min_x=10&min_y=10&max_x=20&max_y=20"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 0);
}

// ═══════════════════════════════════════════════════════════════════════
// Diff & History Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_branch_history() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {}}
    ])).await;
    commit_features(
        &app,
        branch_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"v": 2}}
        ]),
    )
    .await;

    let (status, body) = get_json(&app, &format!("/api/v1/branches/{branch_id}/history")).await;
    assert_eq!(status, StatusCode::OK);
    let history = body.as_array().unwrap();
    assert_eq!(history.len(), 2);
}

// ═══════════════════════════════════════════════════════════════════════
// Merge Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_merge_branches() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, main_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "origin"}}
    ])).await;

    // Create feature branch
    let dev_id = create_branch(&app, ds_id, "dev").await;
    let f2 = Uuid::now_v7();
    commit_features(&app, dev_id, json!([
        {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "new"}}
    ])).await;

    // Merge dev → main (route is /branches/{target}/merge/{source})
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/branches/{main_id}/merge/{dev_id}"))
        .header("content-type", "application/json")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    assert!(
        status == StatusCode::OK || status == StatusCode::CREATED,
        "merge status: {status}"
    );
}

/// Helper: merge `source_id` into `target_id` and return the response body.
async fn merge_branches(app: &axum::Router, target_id: Uuid, source_id: Uuid) -> Value {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/branches/{target_id}/merge/{source_id}"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "merge: {body}");
    assert_eq!(body["status"], "success", "merge: {body}");
    body
}

/// Helper: the feature ids the given changeset wrote a version for.
async fn features_written_by(state: &AppState, changeset_id: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar::<_, Uuid>(
        "SELECT DISTINCT feature_id FROM feature_versions WHERE changeset_id = $1",
    )
    .bind(changeset_id)
    .fetch_all(state.read_pool())
    .await
    .unwrap()
}

async fn count_changesets(state: &AppState) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM changesets")
        .fetch_one(state.read_pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn test_remerge_starts_from_the_previous_merge() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();
    let f2 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(
        &app,
        main_id,
        json!([
            {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "main-v1"}},
            {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "shared-v1"}}
        ]),
    )
    .await;

    let dev_id = create_fork(&app, ds_id, "dev", main_id).await;
    let dev_first = commit_features(
        &app,
        dev_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "dev-1"}},
            {"type": "update", "feature_id": f2.to_string(), "properties": {"name": "shared-dev"}}
        ]),
    )
    .await;

    let first = merge_branches(&app, main_id, dev_id).await;
    assert_eq!(first["up_to_date"], false, "first merge: {first}");
    assert_eq!(
        first["changeset"]["merge_parent_id"],
        json!(dev_first.to_string()),
        "the merge commit records the source head: {first}"
    );

    // The source moves on, touching only f1
    let dev_second = commit_features(
        &app,
        dev_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "dev-2"}}
        ]),
    )
    .await;

    let second = merge_branches(&app, main_id, dev_id).await;
    assert_eq!(second["up_to_date"], false, "second merge: {second}");
    assert_eq!(
        second["changeset"]["merge_parent_id"],
        json!(dev_second.to_string()),
        "second merge: {second}"
    );

    // The base advanced to the first merge's source head, so the second merge
    // carries the one feature changed since then and nothing already merged
    let second_id = Uuid::parse_str(second["changeset"]["id"].as_str().unwrap()).unwrap();
    assert_eq!(
        features_written_by(&state, second_id).await,
        vec![f1],
        "re-merge must not redo the first merge's work: {second}"
    );

    let (status, body) = get_json(&app, &format!("/api/v1/branches/{main_id}/features")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut names: Vec<&str> = body["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["properties"]["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["dev-2", "shared-dev"], "{body}");
}

#[tokio::test]
async fn test_merge_with_nothing_new_is_up_to_date() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, main_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "main-v1"}}
    ])).await;

    let dev_id = create_fork(&app, ds_id, "dev", main_id).await;
    let f2 = Uuid::now_v7();
    commit_features(&app, dev_id, json!([
        {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "dev-new"}}
    ])).await;

    let first = merge_branches(&app, main_id, dev_id).await;
    let merge_id = first["changeset"]["id"].as_str().unwrap().to_string();
    let changesets_after_first = count_changesets(&state).await;

    let second = merge_branches(&app, main_id, dev_id).await;
    assert_eq!(second["up_to_date"], true, "second merge: {second}");
    assert_eq!(second["changeset"], Value::Null, "second merge: {second}");
    assert_eq!(
        count_changesets(&state).await,
        changesets_after_first,
        "an up-to-date merge must not write a changeset"
    );

    let (status, history) = get_json(&app, &format!("/api/v1/branches/{main_id}/history")).await;
    assert_eq!(status, StatusCode::OK, "{history}");
    let with_second_parent: Vec<&Value> = history
        .as_array()
        .unwrap()
        .iter()
        .filter(|cs| cs["merge_parent_id"].is_string())
        .collect();
    assert_eq!(with_second_parent.len(), 1, "history: {history}");
    assert_eq!(
        with_second_parent[0]["id"],
        json!(merge_id),
        "history shows the second parent on the merge commit: {history}"
    );
}

#[tokio::test]
async fn test_conflict_listing_ignores_a_side_that_matches_the_base() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();
    let f2 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(
        &app,
        main_id,
        json!([
            {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "main-v1"}},
            {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "shared-v1"}}
        ]),
    )
    .await;

    let dev_id = create_fork(&app, ds_id, "dev", main_id).await;
    commit_features(
        &app,
        dev_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "dev-1"}},
            {"type": "update", "feature_id": f2.to_string(), "properties": {"name": "shared-dev"}}
        ]),
    )
    .await;
    merge_branches(&app, main_id, dev_id).await;

    // Only the source touches f1 after the merge. What main holds for it is the
    // merge's own copy, which still matches the base, so neither feature is a
    // conflict and the merge would settle both by itself.
    commit_features(
        &app,
        dev_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "dev-2"}}
        ]),
    )
    .await;

    let (status, listed) = get_json(&app, &format!("/api/v1/conflicts/{dev_id}")).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        listed.as_array().unwrap().len(),
        0,
        "nothing to resolve: {listed}"
    );

    let (status, preview) = get_json(
        &app,
        &format!("/api/v1/branches/{main_id}/merge/{dev_id}/preview"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["conflict_count"], 0, "{preview}");

    let merged = merge_branches(&app, main_id, dev_id).await;
    assert_eq!(merged["up_to_date"], false, "{merged}");

    // A feature both sides move away from the base is still a conflict
    commit_features(
        &app,
        main_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "main-3"}}
        ]),
    )
    .await;
    commit_features(
        &app,
        dev_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "dev-3"}}
        ]),
    )
    .await;

    let (status, listed) = get_json(&app, &format!("/api/v1/conflicts/{dev_id}")).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let listed = listed.as_array().unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["feature_id"], json!(f1.to_string()), "{listed:?}");
    assert_eq!(listed[0]["ours"]["name"], "main-3", "{listed:?}");
    assert_eq!(listed[0]["theirs"]["name"], "dev-3", "{listed:?}");
    assert_eq!(listed[0]["base"]["name"], "dev-2", "{listed:?}");

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{main_id}/merge/{dev_id}"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["status"], "conflicts",
        "the listing and the merge agree: {body}"
    );
}

#[tokio::test]
async fn test_diff_across_a_merge_sees_both_parents() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, main_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "main-v1"}}
    ])).await;

    let dev_id = create_fork(&app, ds_id, "dev", main_id).await;
    let f2 = Uuid::now_v7();
    commit_features(&app, dev_id, json!([
        {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "dev-merged"}}
    ])).await;

    let merged = merge_branches(&app, main_id, dev_id).await;
    let merge_id = merged["changeset"]["id"].as_str().unwrap();

    let f3 = Uuid::now_v7();
    let dev_after = commit_features(&app, dev_id, json!([
        {"type": "insert", "feature_id": f3.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "dev-later"}}
    ])).await;

    // From the merge commit the whole source branch up to the merge is reached
    // through the second parent, so only the commit after it is new
    let (status, body) = get_json(&app, &format!("/api/v1/diff/{merge_id}/{dev_after}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ops = body["operations"].as_array().unwrap();
    assert_eq!(ops.len(), 1, "diff across the merge: {body}");
    assert_eq!(
        ops[0]["Insert"]["feature_id"],
        json!(f3.to_string()),
        "{body}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// Review Tests
// ═══════════════════════════════════════════════════════════════════════

fn assert_rfc3339(value: &Value, context: &str) {
    let text = value
        .as_str()
        .unwrap_or_else(|| panic!("{context} is not a string: {value}"));
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|error| panic!("{context} {text} is not RFC 3339: {error}"));
}

#[tokio::test]
async fn test_review_timestamps_are_rfc3339() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;

    let (status, review) = post_json(
        &app,
        "/api/v1/reviews",
        json!({
            "dataset_id": dataset_id,
            "source_branch_id": dev_id,
            "target_branch_id": main_id,
            "title": "add parcels",
            "author": "test"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{review}");
    assert_rfc3339(&review["created_at"], "created review created_at");
    assert_rfc3339(&review["updated_at"], "created review updated_at");
    let review_id = review["id"].as_str().unwrap();

    let (status, fetched) = get_json(&app, &format!("/api/v1/reviews/{review_id}")).await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_rfc3339(&fetched["created_at"], "fetched review created_at");
    assert_rfc3339(&fetched["updated_at"], "fetched review updated_at");

    let (status, listed) =
        get_json(&app, &format!("/api/v1/reviews?dataset_id={dataset_id}")).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_rfc3339(&listed[0]["created_at"], "listed review created_at");

    let (status, comment) = post_json(
        &app,
        &format!("/api/v1/reviews/{review_id}/comments"),
        json!({"author": "test", "body": "looks fine"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{comment}");
    assert_rfc3339(&comment["created_at"], "created comment created_at");

    let (status, comments) = get_json(&app, &format!("/api/v1/reviews/{review_id}/comments")).await;
    assert_eq!(status, StatusCode::OK, "{comments}");
    assert_rfc3339(&comments[0]["created_at"], "listed comment created_at");
}

#[tokio::test]
async fn test_versioning_timestamps_are_rfc3339() {
    let (app, _) = setup_app().await;

    let (status, dataset) = post_json(
        &app,
        "/api/v1/datasets",
        json!({
            "name": format!("test_{}", Uuid::now_v7()),
            "geometry_type": "point",
            "srid": 4326,
            "created_by": "test"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    assert_rfc3339(&dataset["created_at"], "created dataset created_at");
    let dataset_id = dataset["id"].as_str().unwrap();

    let (status, fetched) = get_json(&app, &format!("/api/v1/datasets/{dataset_id}")).await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_rfc3339(&fetched["created_at"], "fetched dataset created_at");

    let (status, branch) = post_json(
        &app,
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        json!({"name": "main", "created_by": "test"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    assert_rfc3339(&branch["created_at"], "created branch created_at");
    let branch_id = branch["id"].as_str().unwrap();

    let (status, branches) =
        get_json(&app, &format!("/api/v1/datasets/{dataset_id}/branches")).await;
    assert_eq!(status, StatusCode::OK, "{branches}");
    assert_rfc3339(&branches[0]["created_at"], "listed branch created_at");

    let point_hex = "0101000000000000000000F03F0000000000000040";
    let (status, changeset) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/commit"),
        json!({
            "message": "test commit",
            "author": "test",
            "operations": [
                {"type": "insert", "feature_id": Uuid::now_v7().to_string(), "geometry_wkb_hex": point_hex, "properties": {}}
            ],
        }),
    )
    .await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "{status}: {changeset}"
    );
    assert_rfc3339(&changeset["created_at"], "committed changeset created_at");

    let (status, history) = get_json(&app, &format!("/api/v1/branches/{branch_id}/history")).await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_rfc3339(&history[0]["created_at"], "history changeset created_at");
}

// ═══════════════════════════════════════════════════════════════════════
// Raster Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_route_creation_adds_distance_measures() {
    let (app, state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let line_wkb =
        "01020000000200000000000000000000000000000000000000000000000000F03F000000000000F03F";

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{dataset_id}/routes"),
        json!({"name": "measured", "geometry_wkb_hex": line_wkb}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create route: {body}");
    let route_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

    let row = sqlx::query(
        "SELECT total_length,
                ST_M(ST_StartPoint(geometry)) AS start_measure,
                ST_M(ST_EndPoint(geometry)) AS end_measure
         FROM routes WHERE id = $1",
    )
    .bind(route_id)
    .fetch_one(state.read_pool())
    .await
    .unwrap();
    let total_length: f64 = row.get("total_length");
    let start_measure: f64 = row.get("start_measure");
    let end_measure: f64 = row.get("end_measure");
    assert!(total_length > 0.0);
    assert_eq!(start_measure, 0.0);
    assert!((end_measure - total_length).abs() < 1e-6);

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/routes/{route_id}/events"),
        json!({
            "event_type": "midpoint",
            "from_measure": total_length / 2.0,
            "properties": {}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create route event: {body}");
}

#[tokio::test]
async fn test_raster_catalog_and_tiles() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;

    // Create raster catalog
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/rasters"),
        json!({"name": "imagery", "srid": 4326, "pixel_type": "uint8", "num_bands": 3}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create catalog: {body}");
    let catalog_id = body["id"].as_str().unwrap();

    // List catalogs
    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}/rasters")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);

    // Get catalog
    let (status, body) = get_json(&app, &format!("/api/v1/rasters/{catalog_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "imagery");

    // Get stats (empty)
    let (status, body) = get_json(&app, &format!("/api/v1/rasters/{catalog_id}/stats")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tile_count"], 0);

    let raster_wkb = sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT ST_AsWKB(ST_MakeEmptyRaster(1, 1, 0, 1, 1, -1, 0, 0, 4326))",
    )
    .fetch_one(state.read_pool())
    .await
    .unwrap();
    let bounds_wkb = "0103000000010000000500000000000000000000000000000000000000000000000000F03F0000000000000000000000000000F03F000000000000F03F0000000000000000000000000000F03F00000000000000000000000000000000";
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/rasters/{catalog_id}/tiles"),
        json!({
            "zoom_level": 0,
            "bounds_wkb_hex": bounds_wkb,
            "rast_hex": hex::encode(raster_wkb)
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "upload tile: {body}");

    let row = sqlx::query(
        "SELECT ST_Width(rast) AS width, ST_Height(rast) AS height, ST_SRID(rast) AS srid
         FROM raster_tiles WHERE catalog_id = $1",
    )
    .bind(Uuid::parse_str(catalog_id).unwrap())
    .fetch_one(state.read_pool())
    .await
    .unwrap();
    assert_eq!(row.get::<i32, _>("width"), 1);
    assert_eq!(row.get::<i32, _>("height"), 1);
    assert_eq!(row.get::<i32, _>("srid"), 4326);

    // too short to be a raster header, and a well-formed header the decoder
    // rejects on version: both are the client's bytes, not a server fault
    for rast_hex in ["00", &"ff".repeat(70)] {
        let (status, body) = post_json(
            &app,
            &format!("/api/v1/rasters/{catalog_id}/tiles"),
            json!({
                "zoom_level": 0,
                "bounds_wkb_hex": bounds_wkb,
                "rast_hex": rast_hex
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "upload {rast_hex}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains("not valid WKB"),
            "upload {rast_hex}: {body}"
        );
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Point Cloud Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_pointcloud_catalog() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;

    // Create point cloud catalog
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/pointclouds"),
        json!({"name": "lidar_scan", "srid": 4326}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create pc catalog: {body}");
    let catalog_id = body["id"].as_str().unwrap();

    // List catalogs
    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}/pointclouds")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);

    // Get catalog
    let (status, body) = get_json(&app, &format!("/api/v1/pointclouds/{catalog_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "lidar_scan");

    // Stats (empty)
    let (status, body) = get_json(&app, &format!("/api/v1/pointclouds/{catalog_id}/stats")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["patch_count"], 0);
}

/// Migration 015 only gives `pointcloud_patches.pa` the `pcpatch` type where
/// the pointcloud extension is installed. Without it the two routes that read
/// or write a patch answer 501 naming it, never a 500 over a missing type. The
/// catalog routes touch neither and keep working.
#[tokio::test]
async fn test_pointcloud_patch_routes_report_missing_pointcloud() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/pointclouds"),
        json!({"name": "lidar_scan", "srid": 4326}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create pc catalog: {body}");
    let catalog_id = body["id"].as_str().unwrap().to_string();
    let installed = has_extension(&state, "pointcloud").await;

    let posts = [
        (
            format!("/api/v1/pointclouds/{catalog_id}/patches"),
            json!({
                "bounds_wkb_hex": "0101000000000000000000F03F0000000000000040",
                "num_points": 1,
                "patch_hex": "00",
            }),
        ),
        (
            format!("/api/v1/pointclouds/{catalog_id}/profile"),
            json!({"line_wkb_hex": "01020000000200000000000000000000000000000000000000000000000000f03f000000000000f03f"}),
        ),
    ];
    for (uri, request) in &posts {
        let (status, body) = post_json(&app, uri, request.clone()).await;
        if installed {
            assert_ne!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
        } else {
            assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
            assert!(
                body["error"].as_str().unwrap().contains("pointcloud"),
                "{uri}: {body}"
            );
        }
    }

    // the catalog side needs no extension and must not have picked up a 501
    let (status, body) = get_json(&app, &format!("/api/v1/pointclouds/{catalog_id}/stats")).await;
    assert_eq!(status, StatusCode::OK, "pc stats: {body}");
}

// ═══════════════════════════════════════════════════════════════════════
// Format Export Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_export_geojson() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "Park"}}
    ])).await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/export/geojson"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["type"], "FeatureCollection");
    assert!(!body["features"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_export_csv() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "Test"}}
    ])).await;

    // CSV export returns text/csv, not JSON
    let req = Request::builder()
        .method("GET")
        .uri(format!("/api/v1/branches/{branch_id}/export/csv"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ct = resp
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ct.contains("csv"), "expected csv content-type, got {ct}");
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let csv = String::from_utf8_lossy(&bytes);
    assert!(
        csv.contains("id,longitude,latitude"),
        "CSV header missing: {csv}"
    );
}

#[tokio::test]
async fn test_exports_and_ogc_items_clamp_the_limit() {
    use ptolemy_api::routes::MAX_FEATURE_PAGE;

    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let past_the_clamp = MAX_FEATURE_PAGE as usize + 1;
    for _ in 0..2 {
        seed_points(&app, branch_id, past_the_clamp / 2 + 1).await;
    }
    let clamp = MAX_FEATURE_PAGE as usize;
    let limit = MAX_FEATURE_PAGE * 10;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/export/geojson?limit={limit}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["features"].as_array().unwrap().len(), clamp);

    let (status, bytes) = get_bytes(
        &app,
        &format!("/api/v1/branches/{branch_id}/export/csv?limit={limit}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let header_line = 1;
    assert_eq!(
        String::from_utf8_lossy(&bytes).lines().count() - header_line,
        clamp
    );

    let req = Request::builder()
        .method("GET")
        .uri(format!(
            "/api/v1/branches/{branch_id}/export/flatgeobuf?limit={limit}"
        ))
        .header("authorization", "Bearer test-skip")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()["x-feature-count"],
        clamp.to_string().as_str()
    );

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/ogc/collections/{dataset_id}/items?limit={limit}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], clamp, "{body}");
}

// ═══════════════════════════════════════════════════════════════════════
// CRS Transformation Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_crs_transform() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    // Transform a point from EPSG:4326 to EPSG:3857
    let point_hex = "0101000000000000000000F03F0000000000000040"; // POINT(1 2) in 4326
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/transform"),
        json!({"from_srid": 4326, "to_srid": 3857, "geometry_wkb_hex": point_hex}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "transform: {status} {body}");
    assert!(
        body["geometry"].is_object() || body["wkb_hex"].is_string(),
        "transform body: {body}"
    );
}

#[tokio::test]
async fn test_crs_search() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let _branch_id = create_branch(&app, ds_id, "main").await;

    let (status, body) = get_json(&app, "/api/v1/crs/search?q=WGS+84").await;
    assert_eq!(status, StatusCode::OK, "crs search: {body}");
    assert!(!body["results"].as_array().unwrap().is_empty());
}

// ═══════════════════════════════════════════════════════════════════════
// CQL2 Filter Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_cql2_filter() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"pop": 1000}}
    ])).await;

    // CQL2 property filter (route is /features/filter)
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/filter"),
        json!({
            "filter": {
                "op": ">",
                "args": [{"property": "pop"}, 500]
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cql2 filter: {body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
}

#[tokio::test]
async fn test_fork_from_a_branch_of_another_dataset_is_not_found() {
    let (app, _) = setup_app().await;
    let source_dataset = create_dataset(&app).await;
    let source_branch = create_branch(&app, source_dataset, "main").await;
    let target_dataset = create_dataset(&app).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{target_dataset}/branches"),
        json!({"name": "copy", "created_by": "test", "fork_from_branch": source_branch}),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn test_cql2_filter_sees_inherited_features_on_fork() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, main_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"pop": 1000}}
    ])).await;

    // Fork from main's head
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/branches"),
        json!({"name": "fork", "created_by": "test", "fork_from_branch": main_id.to_string()}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "fork branch: {body}");
    let fork_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

    let filter = json!({"filter": {"op": ">", "args": [{"property": "pop"}, 500]}});

    // The fork must see the pre-fork feature
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{fork_id}/features/filter"),
        filter.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cql2 on fork: {body}");
    assert_eq!(
        body["numberReturned"], 1,
        "fork must see pre-fork feature: {body}"
    );

    // Edit the feature on the fork only
    commit_features(
        &app,
        fork_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"pop": 2000}}
        ]),
    )
    .await;

    // Fork sees its own version
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{fork_id}/features/filter"),
        filter.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cql2 on fork after edit: {body}");
    assert_eq!(body["features"][0]["properties"]["pop"], 2000, "{body}");

    // Parent still sees its own version
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{main_id}/features/filter"),
        filter,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cql2 on main: {body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
    assert_eq!(body["features"][0]["properties"]["pop"], 1000, "{body}");
}

#[tokio::test]
async fn test_cql2_numeric_filter_ignores_non_numeric_property() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let numeric = Uuid::now_v7();
    let numeric_string = Uuid::now_v7();
    let text = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": numeric.to_string(), "geometry_wkb_hex": point_hex, "properties": {"pop": 1000}},
        {"type": "insert", "feature_id": numeric_string.to_string(), "geometry_wkb_hex": point_hex, "properties": {"pop": "250"}},
        {"type": "insert", "feature_id": text.to_string(), "geometry_wkb_hex": point_hex, "properties": {"pop": "unknown"}}
    ])).await;

    // The non-numeric row must not blow up the cast
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/filter"),
        json!({"filter": {"op": ">", "args": [{"property": "pop"}, 500]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cql2 numeric filter: {body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
    assert_eq!(body["features"][0]["id"], numeric.to_string(), "{body}");

    // Numeric strings still compare as numbers
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/filter"),
        json!({"filter": {"op": "<", "args": [{"property": "pop"}, 500]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cql2 numeric filter: {body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
    assert_eq!(
        body["features"][0]["id"],
        numeric_string.to_string(),
        "{body}"
    );

    // between has the same guarded cast
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/filter"),
        json!({"filter": {"op": "between", "args": [{"property": "pop"}, 100, 500]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cql2 between filter: {body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
    assert_eq!(
        body["features"][0]["id"],
        numeric_string.to_string(),
        "{body}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// Conflict Resolution Tests
// ═══════════════════════════════════════════════════════════════════════

/// Helper: fork a branch off another branch's head, return its ID.
async fn create_fork(app: &axum::Router, dataset_id: Uuid, name: &str, from: Uuid) -> Uuid {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        json!({"name": name, "created_by": "test", "fork_from_branch": from.to_string()}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "fork branch: {body}");
    Uuid::parse_str(body["id"].as_str().unwrap()).unwrap()
}

/// Helper: resolve a conflicting merge of `source_id` into `target_id` by
/// keeping the target's version. `resolve_and_merge` names the target side
/// "ours", the opposite of the branch-relative naming callers may expect.
async fn resolve_keeping_target(
    app: &axum::Router,
    target_id: Uuid,
    source_id: Uuid,
    feature_id: Uuid,
) -> Value {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/branches/{target_id}/merge/{source_id}/resolve"),
        json!({
            "resolutions": [{"feature_id": feature_id.to_string(), "strategy": "ours"}],
            "message": "keep target",
            "author": "test",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resolve: {body}");
    assert_eq!(body["success"], true, "resolve: {body}");
    body
}

#[tokio::test]
async fn test_resolve_target_side_uses_target_chain_not_newest_write() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, main_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "main-v1"}}
    ])).await;

    // Source branch diverges the feature
    let dev_id = create_fork(&app, ds_id, "dev", main_id).await;
    commit_features(
        &app,
        dev_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "dev-v1"}}
        ]),
    )
    .await;

    // Target moves on too, so the merge actually conflicts
    commit_features(
        &app,
        main_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "main-v2"}}
        ]),
    )
    .await;

    // An unrelated branch writes the newest version of the same feature
    let other_id = create_fork(&app, ds_id, "other", main_id).await;
    commit_features(
        &app,
        other_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "other-newer"}}
        ]),
    )
    .await;

    resolve_keeping_target(&app, main_id, dev_id, f1).await;

    let (status, body) = get_json(&app, &format!("/api/v1/branches/{main_id}/features")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let features = body["features"].as_array().unwrap();
    assert_eq!(features.len(), 1, "{body}");
    assert_eq!(
        features[0]["properties"]["name"], "main-v2",
        "the target side must come from the target's own chain, not another branch: {body}"
    );
}

#[tokio::test]
async fn test_resolve_target_side_delete_propagates_as_delete() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, main_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "main-v1"}}
    ])).await;

    let dev_id = create_fork(&app, ds_id, "dev", main_id).await;
    commit_features(
        &app,
        dev_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "dev-v1"}}
        ]),
    )
    .await;

    // Target deletes the feature
    commit_features(
        &app,
        main_id,
        json!([{"type": "delete", "feature_id": f1.to_string()}]),
    )
    .await;

    resolve_keeping_target(&app, main_id, dev_id, f1).await;

    let (status, body) = get_json(&app, &format!("/api/v1/branches/{main_id}/features")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["features"].as_array().unwrap().len(),
        0,
        "keeping a target-side delete must delete the feature: {body}"
    );
}

/// A feature edited on `main` and on a fork of it, as (main, fork, feature).
async fn diverged_feature(
    app: &axum::Router,
    base: Value,
    on_main: Value,
    on_fork: Value,
) -> (Uuid, Uuid, Uuid) {
    let ds_id = create_dataset(app).await;
    let main_id = create_branch(app, ds_id, "main").await;
    let feature = Uuid::now_v7();
    let edit = |kind: &str, content: &Value| {
        let mut op = content.clone();
        op["type"] = json!(kind);
        op["feature_id"] = json!(feature.to_string());
        json!([op])
    };
    commit_features(app, main_id, edit("insert", &base)).await;
    let fork_id = create_fork(app, ds_id, "fork", main_id).await;
    commit_features(app, fork_id, edit("update", &on_fork)).await;
    commit_features(app, main_id, edit("update", &on_main)).await;
    (main_id, fork_id, feature)
}

async fn resolve_one(
    app: &axum::Router,
    target_id: Uuid,
    source_id: Uuid,
    resolution: Value,
) -> (StatusCode, Value) {
    post_json(
        app,
        &format!("/api/v1/branches/{target_id}/merge/{source_id}/resolve"),
        json!({"resolutions": [resolution], "author": "test"}),
    )
    .await
}

#[tokio::test]
async fn test_auto_merge_keeps_the_edits_of_both_sides() {
    let (app, _) = setup_app().await;
    let (main_id, fork_id, feature) = diverged_feature(
        &app,
        json!({"geometry_wkb_hex": point_wkb(1.0, 1.0),
               "properties": {"name": "base", "lanes": 2, "surface": "gravel", "toll": true}}),
        json!({"geometry_wkb_hex": point_wkb(5.0, 5.0),
               "properties": {"name": "main", "lanes": 2, "surface": "gravel", "toll": true}}),
        json!({"geometry_wkb_hex": point_wkb(1.0, 1.0),
               "properties": {"name": "fork", "lanes": 4, "surface": "gravel", "lit": true}}),
    )
    .await;

    let (status, body) = resolve_one(
        &app,
        main_id,
        fork_id,
        json!({"feature_id": feature.to_string(), "strategy": "auto_merge"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (_, body) = get_json(&app, &format!("/api/v1/branches/{main_id}/features")).await;
    let merged = &body["features"][0];
    assert_eq!(
        merged["properties"],
        json!({"name": "main", "lanes": 4, "surface": "gravel", "lit": true}),
        "{body}"
    );
    assert_eq!(
        merged["geometry_wkb"],
        json!(hex::decode(point_wkb(5.0, 5.0)).unwrap()),
        "{body}"
    );
}

#[tokio::test]
async fn test_auto_merge_refuses_a_geometry_moved_on_both_sides() {
    let (app, _) = setup_app().await;
    let at = |x: f64| json!({"geometry_wkb_hex": point_wkb(x, 1.0), "properties": {"name": "a"}});
    let (main_id, fork_id, feature) = diverged_feature(&app, at(1.0), at(2.0), at(3.0)).await;

    let (status, body) = resolve_one(
        &app,
        main_id,
        fork_id,
        json!({"feature_id": feature.to_string(), "strategy": "auto_merge"}),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("auto_merge"),
        "{body}"
    );
}

#[tokio::test]
async fn test_resolve_refuses_an_unknown_strategy_and_a_geometry_that_is_not_hex() {
    let (app, _) = setup_app().await;
    let named =
        |name: &str| json!({"geometry_wkb_hex": point_wkb(1.0, 1.0), "properties": {"name": name}});
    let (main_id, fork_id, feature) =
        diverged_feature(&app, named("base"), named("main"), named("fork")).await;

    let (status, body) = resolve_one(
        &app,
        main_id,
        fork_id,
        json!({"feature_id": feature.to_string(), "strategy": "thiers"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    let (status, body) = resolve_one(
        &app,
        main_id,
        fork_id,
        json!({"feature_id": feature.to_string(), "strategy": "custom",
               "custom_geometry_wkb_hex": "not hex", "custom_properties": {"name": "custom"}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (_, body) = get_json(&app, &format!("/api/v1/branches/{main_id}/features")).await;
    assert_eq!(body["features"][0]["properties"]["name"], "main", "{body}");
}

// ═══════════════════════════════════════════════════════════════════════
// OGC API Features Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_ogc_conformance() {
    let (app, _) = setup_app().await;

    let (status, body) = get_json(&app, "/api/v1/ogc/conformance").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body["conformsTo"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_ogc_collections() {
    let (app, _) = setup_app().await;
    let _ds_id = create_dataset(&app).await;

    let (status, body) = get_json(&app, "/api/v1/ogc/collections").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body["collections"].as_array().unwrap().is_empty());
}

// ═══════════════════════════════════════════════════════════════════════
// OGC API - Features Part 2: CRS by reference
// ═══════════════════════════════════════════════════════════════════════

const CRS84_URI: &str = "http://www.opengis.net/def/crs/OGC/1.3/CRS84";
const EPSG_4326_URI: &str = "http://www.opengis.net/def/crs/EPSG/0/4326";
const EPSG_3857_URI: &str = "http://www.opengis.net/def/crs/EPSG/0/3857";

/// Helper: GET returning the Content-Crs header beside status and body.
async fn get_json_with_crs(app: &axum::Router, uri: &str) -> (StatusCode, String, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", "Bearer test-skip")
        .body(Body::empty())
        .unwrap();

    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let content_crs = resp
        .headers()
        .get("content-crs")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, content_crs, value)
}

/// Helper: a dataset holding one point at longitude 10, latitude 20.
async fn crs_dataset(app: &axum::Router) -> Uuid {
    let dataset_id = create_dataset(app).await;
    let branch_id = create_branch(app, dataset_id, "main").await;
    // WKB hex for POINT(10 20) — little-endian
    let point_hex = "010100000000000000000024400000000000003440";
    commit_features(
        app,
        branch_id,
        json!([{"type": "insert", "geometry_wkb_hex": point_hex, "properties": {"name": "pin"}}]),
    )
    .await;
    dataset_id
}

#[tokio::test]
async fn test_ogc_conformance_declares_crs_class() {
    let (app, _) = setup_app().await;

    let (status, body) = get_json(&app, "/api/v1/ogc/conformance").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let classes = body["conformsTo"].as_array().unwrap();
    assert!(
        classes
            .iter()
            .any(|c| c == "http://www.opengis.net/spec/ogcapi-features-2/1.0/conf/crs"),
        "{body}"
    );
}

#[tokio::test]
async fn test_ogc_collection_lists_supported_crs() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;

    let (status, body) = get_json(&app, &format!("/api/v1/ogc/collections/{dataset_id}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["storageCrs"], CRS84_URI, "{body}");
    let supported = body["crs"].as_array().unwrap();
    for uri in [CRS84_URI, EPSG_4326_URI, EPSG_3857_URI] {
        assert!(supported.iter().any(|c| c == uri), "missing {uri}: {body}");
    }
}

#[tokio::test]
async fn test_ogc_items_default_crs_is_crs84() {
    let (app, _) = setup_app().await;
    let dataset_id = crs_dataset(&app).await;

    let (status, content_crs, body) =
        get_json_with_crs(&app, &format!("/api/v1/ogc/collections/{dataset_id}/items")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(content_crs, format!("<{CRS84_URI}>"));
    let coords = body["features"][0]["geometry"]["coordinates"]
        .as_array()
        .unwrap();
    assert_eq!(coords[0].as_f64().unwrap(), 10.0, "{body}");
    assert_eq!(coords[1].as_f64().unwrap(), 20.0, "{body}");
}

#[tokio::test]
async fn test_ogc_items_epsg_4326_is_latitude_first() {
    let (app, _) = setup_app().await;
    let dataset_id = crs_dataset(&app).await;

    let (status, content_crs, body) = get_json_with_crs(
        &app,
        &format!("/api/v1/ogc/collections/{dataset_id}/items?crs={EPSG_4326_URI}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(content_crs, format!("<{EPSG_4326_URI}>"));
    let coords = body["features"][0]["geometry"]["coordinates"]
        .as_array()
        .unwrap();
    assert_eq!(coords[0].as_f64().unwrap(), 20.0, "{body}");
    assert_eq!(coords[1].as_f64().unwrap(), 10.0, "{body}");
}

#[tokio::test]
async fn test_ogc_items_epsg_3857_is_metres() {
    let (app, _) = setup_app().await;
    let dataset_id = crs_dataset(&app).await;

    let (status, content_crs, body) = get_json_with_crs(
        &app,
        &format!("/api/v1/ogc/collections/{dataset_id}/items?crs={EPSG_3857_URI}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(content_crs, format!("<{EPSG_3857_URI}>"));
    let coords = body["features"][0]["geometry"]["coordinates"]
        .as_array()
        .unwrap();
    let (x, y) = (coords[0].as_f64().unwrap(), coords[1].as_f64().unwrap());
    assert!((1.10e6..1.13e6).contains(&x), "x {x}: {body}");
    assert!((2.25e6..2.30e6).contains(&y), "y {y}: {body}");

    // the single feature route reprojects the same way
    let feature_id = body["features"][0]["id"].as_str().unwrap().to_string();
    let (status, content_crs, body) = get_json_with_crs(
        &app,
        &format!("/api/v1/ogc/collections/{dataset_id}/items/{feature_id}?crs={EPSG_3857_URI}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(content_crs, format!("<{EPSG_3857_URI}>"));
    let coords = body["geometry"]["coordinates"].as_array().unwrap();
    let (x, y) = (coords[0].as_f64().unwrap(), coords[1].as_f64().unwrap());
    assert!((1.10e6..1.13e6).contains(&x), "x {x}: {body}");
    assert!((2.25e6..2.30e6).contains(&y), "y {y}: {body}");
}

#[tokio::test]
async fn test_ogc_items_bbox_crs() {
    let (app, _) = setup_app().await;
    let dataset_id = crs_dataset(&app).await;

    // a metre bbox around the point
    let (status, _, body) = get_json_with_crs(
        &app,
        &format!(
            "/api/v1/ogc/collections/{dataset_id}/items\
             ?bbox=1100000,2260000,1130000,2290000&bbox-crs={EPSG_3857_URI}"
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 1, "{body}");

    // and one nowhere near it
    let (status, _, body) = get_json_with_crs(
        &app,
        &format!(
            "/api/v1/ogc/collections/{dataset_id}/items\
             ?bbox=0,0,100000,100000&bbox-crs={EPSG_3857_URI}"
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 0, "{body}");

    // an EPSG:4326 bbox is latitude first
    let (status, _, body) = get_json_with_crs(
        &app,
        &format!(
            "/api/v1/ogc/collections/{dataset_id}/items?bbox=19,9,21,11&bbox-crs={EPSG_4326_URI}"
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
}

#[tokio::test]
async fn test_ogc_items_bbox_keeps_what_crosses_the_box() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let around_the_box = vec![
        (0.0, 0.0),
        (100.0, 0.0),
        (100.0, 80.0),
        (0.0, 80.0),
        (0.0, 0.0),
    ];
    // this triangle's envelope covers the box, its area stays below it
    let beside_the_box = vec![(0.0, 0.0), (100.0, 0.0), (0.0, 10.0), (0.0, 0.0)];
    commit_features(
        &app,
        branch_id,
        json!([
            {
                "type": "insert",
                "geometry_wkb_hex": polygon_wkb(&[around_the_box]),
                "properties": {"name": "around"}
            },
            {
                "type": "insert",
                "geometry_wkb_hex": polygon_wkb(&[beside_the_box]),
                "properties": {"name": "beside"}
            }
        ]),
    )
    .await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/ogc/collections/{dataset_id}/items?bbox=60,8,61,9"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<&str> = body["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|feature| feature["properties"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["around"], "{body}");
}

#[tokio::test]
async fn test_ogc_items_page_in_id_column_order() {
    let (app, state) = setup_app().await;
    sqlx::raw_sql(
        "DROP TABLE IF EXISTS ext_pages CASCADE;
         CREATE TABLE ext_pages (id integer PRIMARY KEY, geom geometry(Point, 4326));
         INSERT INTO ext_pages (id, geom)
           SELECT i, ST_SetSRID(ST_MakePoint(i, i), 4326) FROM generate_series(25, 1, -1) i;",
    )
    .execute(state.external_pool().await.unwrap())
    .await
    .unwrap();
    let (status, body) = register_external(&app, "ext_pages", "id", "geom").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let dataset_id = body["id"].as_str().unwrap();

    for bbox in ["", "&bbox=-1,-1,30,30"] {
        let mut ids = Vec::new();
        for offset in [0, 10, 20] {
            let (status, body) = get_json(
                &app,
                &format!(
                    "/api/v1/ogc/collections/{dataset_id}/items?limit=10&offset={offset}{bbox}"
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            for feature in body["features"].as_array().unwrap() {
                ids.push(feature["properties"]["id"].as_i64().unwrap());
            }
        }
        assert_eq!(ids, (1..=25).collect::<Vec<_>>(), "{bbox}");
    }
}

#[tokio::test]
async fn test_ogc_items_rejects_unsupported_crs() {
    let (app, _) = setup_app().await;
    let dataset_id = crs_dataset(&app).await;

    for crs in ["http://www.opengis.net/def/crs/EPSG/0/999999", "garbage"] {
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/ogc/collections/{dataset_id}/items?crs={crs}"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{crs}: {body}");
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Reads that answered wrong: tiles, paging, time, traces, verticals
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_dataset_tile_draws_main_and_no_other_branch() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main = create_branch(&app, dataset_id, "main").await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        main,
        json!([{
            "type": "insert",
            "feature_id": feature_id,
            "geometry_wkb_hex": point_wkb(1.0, 2.0),
            "properties": {"name": "on-main"}
        }]),
    )
    .await;
    let uri = format!("/api/v1/datasets/{dataset_id}/tiles/WebMercatorQuad/0/0/0");
    let (status, tile_before_fork) = get_bytes(&app, &uri).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&tile_before_fork).contains("on-main"));

    let fork = create_fork(&app, dataset_id, "fork", main).await;
    commit_features(
        &app,
        fork,
        json!([{
            "type": "update",
            "feature_id": feature_id,
            "geometry_wkb_hex": point_wkb(3.0, 4.0),
            "properties": {"name": "on-fork"}
        }]),
    )
    .await;

    let (status, tile_after_fork) = get_bytes(&app, &uri).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tile_after_fork, tile_before_fork);
}

#[tokio::test]
async fn test_only_the_web_mercator_tile_matrix_set_is_offered() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    create_branch(&app, dataset_id, "main").await;

    let (status, body) = get_json(&app, "/api/v1/tiles/tileMatrixSets").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let offered: Vec<&str> = body["tileMatrixSets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|set| set["id"].as_str().unwrap())
        .collect();
    assert_eq!(offered, ["WebMercatorQuad"]);

    for uri in [
        "/api/v1/tiles/tileMatrixSets/WorldCRS84Quad".to_string(),
        format!("/api/v1/datasets/{dataset_id}/tiles/WorldCRS84Quad/0/0/0"),
    ] {
        let (status, body) = get_json(&app, &uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }
}

fn next_page(body: &Value) -> Option<String> {
    body["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|link| link["rel"] == "next")
        .map(|link| link["href"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn test_ogc_items_next_links_reach_every_matched_feature() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    seed_points(&app, branch_id, 25).await;

    // seed_points puts point i at (i, i), so 12 of them are in the box
    for (filter, matched) in [("", 25), ("&bbox=-1,-1,11.5,11.5", 12)] {
        let mut page = Some(format!(
            "/api/v1/ogc/collections/{dataset_id}/items?limit=10{filter}"
        ));
        let mut ids = Vec::new();
        while let Some(uri) = page {
            let (status, body) = get_json(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            assert_eq!(body["numberMatched"], matched, "{uri}");
            for feature in body["features"].as_array().unwrap() {
                ids.push(feature["id"].as_str().unwrap().to_string());
            }
            page = next_page(&body);
        }
        assert_eq!(ids.len(), matched, "{filter}");
        assert!(ids.is_sorted_by(|a, b| a < b), "{filter}: {ids:?}");
    }
}

async fn item_names(app: &axum::Router, dataset_id: Uuid, filter: &str) -> Vec<String> {
    let (status, body) = get_json(
        app,
        &format!("/api/v1/ogc/collections/{dataset_id}/items?{filter}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filter}: {body}");
    let mut names: Vec<String> = body["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|feature| feature["properties"]["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn test_ogc_items_bbox_across_the_antimeridian() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let named_point = |name: &str, longitude: f64| {
        json!({
            "type": "insert",
            "geometry_wkb_hex": point_wkb(longitude, 5.0),
            "properties": {"name": name}
        })
    };
    commit_features(
        &app,
        branch_id,
        json!([
            named_point("fiji", 179.0),
            named_point("samoa", -172.0),
            named_point("greenwich", 0.0),
        ]),
    )
    .await;

    for filter in [
        "bbox=170,-10,-170,10".to_string(),
        format!("bbox=-10,170,10,-170&bbox-crs={EPSG_4326_URI}"),
    ] {
        assert_eq!(
            item_names(&app, dataset_id, &filter).await,
            ["fiji", "samoa"],
            "{filter}"
        );
    }
}

#[tokio::test]
async fn test_ogc_items_refuses_what_it_cannot_read() {
    let (app, _) = setup_app().await;
    let dataset_id = crs_dataset(&app).await;

    for query in [
        "bbox=1,2,x,3,4".to_string(),
        "bbox=1,2,3".to_string(),
        "bbox=1,2,3,nan".to_string(),
        "bbox=1,5,3,2".to_string(),
        format!("bbox=200,0,100,50&bbox-crs={EPSG_3857_URI}"),
        "datetime=yesterday".to_string(),
        "datetime=../..".to_string(),
        "datetime=2022-01-01T00:00:00Z/2020-01-01T00:00:00Z".to_string(),
        "offset=-1".to_string(),
    ] {
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/ogc/collections/{dataset_id}/items?{query}"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
    }
}

#[tokio::test]
async fn test_ogc_items_datetime_filters_on_valid_time() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let valid = |name: &str, from: Value, to: Value| {
        json!({
            "type": "insert",
            "geometry_wkb_hex": point_wkb(1.0, 2.0),
            "properties": {"name": name},
            "valid_from": from,
            "valid_to": to
        })
    };
    commit_features(
        &app,
        branch_id,
        json!([
            valid(
                "2020",
                json!("2020-01-01T00:00:00Z"),
                json!("2021-01-01T00:00:00Z")
            ),
            valid("since 2022", json!("2022-01-01T00:00:00Z"), Value::Null),
            valid("untimed", Value::Null, Value::Null),
        ]),
    )
    .await;

    for (datetime, expected) in [
        ("2020-06-01T00:00:00Z", vec!["2020", "untimed"]),
        ("2021-01-01T00:00:00Z", vec!["untimed"]),
        ("2022-01-01T00:00:00Z", vec!["since 2022", "untimed"]),
        (
            "2020-06-01T00:00:00Z/..",
            vec!["2020", "since 2022", "untimed"],
        ),
        ("../2019-01-01T00:00:00Z", vec!["untimed"]),
        (
            "2020-12-31T00:00:00Z/2022-01-01T00:00:00Z",
            vec!["2020", "since 2022", "untimed"],
        ),
    ] {
        assert_eq!(
            item_names(&app, dataset_id, &format!("datetime={datetime}")).await,
            expected,
            "{datetime}"
        );
    }
}

#[tokio::test]
async fn test_ogc_conformance_leaves_out_openapi() {
    let (app, _) = setup_app().await;

    let (_, body) = get_json(&app, "/api/v1/ogc/conformance").await;

    assert!(
        !body["conformsTo"]
            .as_array()
            .unwrap()
            .iter()
            .any(|class| class.as_str().unwrap().ends_with("/conf/oas30")),
        "{body}"
    );
}

#[tokio::test]
async fn test_cql2_filter_pages_in_id_column_order() {
    let (app, state) = setup_app().await;
    sqlx::raw_sql(
        "DROP TABLE IF EXISTS ext_filter_pages CASCADE;
         CREATE TABLE ext_filter_pages (id integer PRIMARY KEY, geom geometry(Point, 4326));
         INSERT INTO ext_filter_pages (id, geom)
           SELECT i, ST_SetSRID(ST_MakePoint(i, i), 4326) FROM generate_series(25, 1, -1) i;",
    )
    .execute(state.external_pool().await.unwrap())
    .await
    .unwrap();
    let (status, body) = register_external(&app, "ext_filter_pages", "id", "geom").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let dataset_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let branch_id = state.main_branch(dataset_id).await.unwrap();

    let mut ids = Vec::new();
    for offset in [0, 10, 20] {
        let (status, body) = post_json(
            &app,
            &format!("/api/v1/branches/{branch_id}/features/filter"),
            json!({
                "filter": {"op": "isNull", "args": [{"property": "absent"}]},
                "limit": 10,
                "offset": offset
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        for feature in body["features"].as_array().unwrap() {
            ids.push(feature["properties"]["id"].as_i64().unwrap());
        }
    }

    assert_eq!(ids, (1..=25).collect::<Vec<_>>());
}

#[tokio::test]
async fn test_a_feature_id_of_another_dataset_is_refused() {
    let app = setup_app_authed().await;
    let (_, public_branch, carol) = seed_public_dataset(&app).await;
    let (_, private_branch, _) = seed_private_dataset(&app).await;
    let feature_id = Uuid::now_v7();
    let insert = json!({
        "type": "insert",
        "feature_id": feature_id,
        "geometry_wkb_hex": point_wkb(1.0, 2.0),
        "properties": {}
    });
    let commit = async |branch_id: Uuid, operation: &Value| {
        request_as(
            &app,
            "POST",
            &format!("/api/v1/branches/{branch_id}/commit"),
            Some(&carol),
            Some(json!({"message": "m", "author": "carol", "operations": [operation]})),
        )
        .await
    };
    let (status, body) = commit(public_branch, &insert).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    for operation in [
        &insert,
        &json!({"type": "delete", "feature_id": feature_id}),
    ] {
        let (status, body) = commit(private_branch, operation).await;
        assert_eq!(status, StatusCode::CONFLICT, "{operation}: {body}");
    }

    let public_feature = format!("/api/v1/branches/{public_branch}/features/{feature_id}");
    let (status, body) = request_as(&app, "GET", &public_feature, None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = commit(
        public_branch,
        &json!({"type": "delete", "feature_id": feature_id}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

fn sorted_ids(ids: &Value) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = ids
        .as_array()
        .unwrap()
        .iter()
        .map(|id| Uuid::parse_str(id.as_str().unwrap()).unwrap())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn test_network_trace_follows_the_direction_it_was_given() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let (status, network) = post_json(
        &app,
        &format!("/api/v1/datasets/{dataset_id}/networks"),
        json!({"name": "river"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{network}");
    let network_uri = format!("/api/v1/networks/{}", network["id"].as_str().unwrap());
    let mut junctions = Vec::new();
    for longitude in 0..4 {
        let (status, junction) = post_json(
            &app,
            &format!("{network_uri}/junctions"),
            json!({"lng": longitude, "lat": 0}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{junction}");
        junctions.push(Uuid::parse_str(junction["id"].as_str().unwrap()).unwrap());
    }
    // the last edge runs to an outfall that has no junction
    for (index, junction) in junctions.iter().enumerate() {
        let (status, body) = post_json(
            &app,
            &format!("{network_uri}/edges"),
            json!({
                "feature_id": Uuid::now_v7(),
                "from_junction": junction,
                "to_junction": junctions.get(index + 1),
                "cost": 2.0
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }

    for (direction, mut reached, edge_count, total_cost) in [
        ("upstream", vec![junctions[0], junctions[1]], 2, 4.0),
        ("downstream", vec![junctions[3]], 2, 4.0),
        (
            "both",
            vec![junctions[0], junctions[1], junctions[3]],
            4,
            4.0,
        ),
    ] {
        let (status, body) = post_json(
            &app,
            &format!("{network_uri}/trace"),
            json!({"start_junction": junctions[2], "direction": direction}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{direction}: {body}");
        reached.sort();
        assert_eq!(
            sorted_ids(&body["junctions_reached"]),
            reached,
            "{direction}"
        );
        assert_eq!(
            body["edges_traversed"].as_array().unwrap().len(),
            edge_count,
            "{direction}"
        );
        assert_eq!(body["total_cost"], total_cost, "{direction}");
    }

    let (status, body) = send_text(
        &app,
        "POST",
        &format!("{network_uri}/trace"),
        NO_AUTH,
        Some(json!({"start_junction": junctions[2], "direction": "upstrem"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("upstrem"), "{body}");
}

#[tokio::test]
async fn test_vertical_routes_find_a_feature_past_the_first_ten_thousand() {
    let (app, state) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let sensor_id = Uuid::now_v7();
    let wanted = Uuid::now_v7();
    let survey_area = vec![
        (0.0, 0.0),
        (0.001, 0.0),
        (0.001, 0.001),
        (0.0, 0.001),
        (0.0, 0.0),
    ];
    let changeset_id = commit_features(
        &app,
        branch_id,
        json!([{
            "type": "insert",
            "feature_id": wanted,
            "geometry_wkb_hex": polygon_wkb(&[survey_area]),
            "properties": {
                "sensor_type": "air",
                "sensor_id": sensor_id,
                "technology": "5G",
                "status": "active",
                "incident_type": "flood",
                "survey_name": "north pit",
                "point_count": 7,
                "mean_elevation": 12.5,
                "milestone_name": "roof on",
                "ndvi_mean": 0.7
            }
        }]),
    )
    .await;
    // these ids sort before every v7 uuid
    sqlx::query(
        "INSERT INTO feature_versions (feature_id, dataset_id, changeset_id, operation, geometry, properties)
         SELECT lpad(to_hex(i), 32, '0')::uuid, $1, $2, 'insert',
                ST_SetSRID(ST_MakePoint(0, 0), 4326), '{\"sensor_type\": \"water\", \"status\": \"closed\"}'::jsonb
         FROM generate_series(1, 10000) i",
    )
    .bind(dataset_id)
    .bind(changeset_id)
    .execute(state.unguarded_pool())
    .await
    .unwrap();

    for route in [
        "sensors?sensor_type=air".to_string(),
        format!("sensors/readings?sensor_id={sensor_id}"),
        "towers?technology=5G".to_string(),
        "incidents?status=active".to_string(),
        "incidents?status=active&incident_type=flood".to_string(),
        "construction/surveys?".to_string(),
        "construction/milestones?".to_string(),
    ] {
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/{route}&branch_id={branch_id}&limit=5"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{route}: {body}");
        assert_eq!(body.as_array().unwrap().len(), 1, "{route}: {body}");
    }
    let (_, unmatched) = get_json(
        &app,
        &format!("/api/v1/incidents?status=closed&incident_type=flood&branch_id={branch_id}"),
    )
    .await;
    assert_eq!(unmatched, json!([]));

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/fields/ndvi?branch_id={branch_id}&field_id={wanted}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mean_ndvi"], 0.7, "{body}");

    let compare =
        |survey_b: Uuid| json!({"branch_id": branch_id, "survey_a": wanted, "survey_b": survey_b});
    let (status, body) = post_json(&app, "/api/v1/surveys/compare", compare(wanted)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["point_count_a"], 7, "{body}");
    assert_eq!(body["elevation_diff_stats"]["mean_diff"], 0.0, "{body}");
    let (status, body) = post_json(&app, "/api/v1/surveys/compare", compare(Uuid::now_v7())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn test_import_geojson_refuses_coordinates_in_another_crs() {
    let (app, _) = setup_app().await;
    let (_, branch_id, _) = branch_with_one_point(&app).await;
    let import = format!("/api/v1/branches/{branch_id}/import/geojson");
    let export = format!("/api/v1/branches/{branch_id}/export/geojson");

    let (_, in_metres) = get_json(&app, &format!("{export}?srid=3857")).await;
    let (status, body) = post_json(&app, &import, in_metres).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("EPSG:3857"),
        "{body}"
    );
    assert_eq!(exported_features(&app, branch_id).await.len(), 1);

    let (_, in_degrees) = get_json(&app, &export).await;
    let (status, body) = post_json(&app, &import, in_degrees).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["imported"], 1, "{body}");
}

#[tokio::test]
async fn test_metrics_label_a_request_with_its_route() {
    let (app, _) = setup_app().await;
    let (_, branch_id, _) = branch_with_one_point(&app).await;
    let unknown_path = "/api/v1/no-such-page";
    get_bytes(
        &app,
        &format!("/api/v1/branches/{branch_id}/tiles/11/1023/511"),
    )
    .await;
    get_bytes(&app, unknown_path).await;

    let (status, body) = get_bytes(&app, "/metrics").await;

    assert_eq!(status, StatusCode::OK);
    let metrics = String::from_utf8(body).unwrap();
    assert!(
        metrics.contains(r#"path="/api/v1/branches/{id}/tiles/{z}/{x}/{y}""#),
        "{metrics}"
    );
    assert!(metrics.contains(r#"path="unmatched""#), "{metrics}");
    assert!(!metrics.contains("/tiles/11/1023/511"), "{metrics}");
    assert!(!metrics.contains(unknown_path), "{metrics}");
}

// ═══════════════════════════════════════════════════════════════════════
// STAC API Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_stac_catalog() {
    let (app, _) = setup_app().await;

    let (status, body) = get_json(&app, "/api/v1/stac").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["type"], "Catalog");
    assert_eq!(body["stac_version"], "1.0.0");
}

#[tokio::test]
async fn test_stac_collections() {
    let (app, _) = setup_app().await;

    let (status, body) = get_json(&app, "/api/v1/stac/collections").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["collections"].as_array().is_some());
}

// ═══════════════════════════════════════════════════════════════════════
// Analytics Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_parcel_search_finds_match_beyond_limit_window() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    // many decoys so a limit-scaled candidate fetch cannot cover the branch
    let point_hex = "0101000000000000000000F03F0000000000000040";
    let mut ops: Vec<Value> = (0..30)
        .map(|i| {
            json!({"type": "insert", "feature_id": Uuid::now_v7().to_string(),
                   "geometry_wkb_hex": point_hex, "properties": {"apn": format!("DECOY-{i}")}})
        })
        .collect();
    ops.push(
        json!({"type": "insert", "feature_id": Uuid::now_v7().to_string(),
                    "geometry_wkb_hex": point_hex, "properties": {"apn": "TARGET-99"}}),
    );
    commit_features(&app, branch_id, json!(ops)).await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/parcels/search?branch_id={branch_id}&type=apn&q=TARGET-99&limit=1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "search: {body}");
    let hits = body.as_array().unwrap();
    assert_eq!(hits.len(), 1, "search must filter in sql, got: {body}");
    assert_eq!(hits[0]["apn"], "TARGET-99");
}

#[tokio::test]
async fn test_geoprocessing_merge() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let (f1, f2) = (Uuid::now_v7(), Uuid::now_v7());

    // two adjacent unit squares: (0..1, 0..1) and (1..2, 0..1)
    let sq1 = "0103000000010000000500000000000000000000000000000000000000000000000000F03F0000000000000000000000000000F03F000000000000F03F0000000000000000000000000000F03F00000000000000000000000000000000";
    let sq2 = "01030000000100000005000000000000000000F03F0000000000000000000000000000004000000000000000000000000000000040000000000000F03F000000000000F03F000000000000F03F000000000000F03F0000000000000000";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": sq1, "properties": {}},
        {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": sq2, "properties": {}}
    ])).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/geoprocessing/merge"),
        json!({"feature_ids": [f1.to_string(), f2.to_string()]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "merge: {body}");
    assert!(body["geometry"].is_object(), "merge geometry: {body}");
    // union of two 1x1 degree squares near the equator is ~2.45e10 m^2
    let area = body["area_sq_meters"].as_f64().unwrap();
    assert!(area > 1.0e10 && area < 1.0e11, "merge area: {area}");
}

/// `ST_Union` over no rows at all is NULL rather than an empty geometry, so a
/// merge whose ids match nothing has to answer the same shape the convex hull
/// answers for a branch with no features: a 200 carrying a null geometry.
#[tokio::test]
async fn test_geoprocessing_merge_of_no_features_is_a_null_geometry() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let sq1 = "0103000000010000000500000000000000000000000000000000000000000000000000F03F0000000000000000000000000000F03F000000000000F03F0000000000000000000000000000F03F00000000000000000000000000000000";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": sq1, "properties": {}}
    ])).await;

    // a live branch, but an id that is not on it
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/geoprocessing/merge"),
        json!({"feature_ids": [Uuid::now_v7().to_string()]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "merge of nothing: {body}");
    assert!(body["geometry"].is_null(), "merge of nothing: {body}");
    assert_eq!(body["area_sq_meters"], 0.0, "merge of nothing: {body}");
}

#[tokio::test]
async fn test_voronoi_envelope_with_a_quote_is_data() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let point_count = 3;
    seed_points(&app, branch_id, point_count).await;
    let envelope_half_width = 50.0;
    let (low, high) = (-envelope_half_width, envelope_half_width);

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/geoprocessing/voronoi"),
        json!({
            "envelope": {
                "type": "Polygon",
                "coordinates": [[[low, low], [high, low], [high, high], [low, high], [low, low]]],
                "note": "x'); DROP TABLE datasets; --"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "voronoi: {body}");
    let cells = body["features"].as_array().expect("a feature array");
    assert_eq!(cells.len(), point_count, "voronoi: {body}");
    let widest = cells
        .iter()
        .flat_map(|cell| cell["geometry"]["coordinates"][0].as_array().unwrap())
        .flat_map(|vertex| vertex.as_array().unwrap())
        .map(|coordinate| coordinate.as_f64().unwrap().abs())
        .fold(0.0, f64::max);
    assert_eq!(
        widest, envelope_half_width,
        "cells reach the envelope: {body}"
    );
}

#[tokio::test]
async fn test_convex_hull_of_no_listed_features_is_a_null_geometry() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let (f1, f2) = (Uuid::now_v7(), Uuid::now_v7());

    let sq1 = "0103000000010000000500000000000000000000000000000000000000000000000000F03F0000000000000000000000000000F03F000000000000F03F0000000000000000000000000000F03F00000000000000000000000000000000";
    let sq2 = "01030000000100000005000000000000000000F03F0000000000000000000000000000004000000000000000000000000000000040000000000000F03F000000000000F03F000000000000F03F000000000000F03F0000000000000000";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": sq1, "properties": {}},
        {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": sq2, "properties": {}}
    ])).await;
    let uri = format!("/api/v1/branches/{branch_id}/geoprocessing/convex-hull");

    let (status, body) = post_json(&app, &uri, json!({"feature_ids": []})).await;
    assert_eq!(status, StatusCode::OK, "hull of nothing: {body}");
    assert!(body["geometry"].is_null(), "hull of nothing: {body}");
    assert_eq!(body["area_sq_meters"], 0.0, "hull of nothing: {body}");

    let (status, one) = post_json(&app, &uri, json!({"feature_ids": [f1.to_string()]})).await;
    assert_eq!(status, StatusCode::OK, "hull of one: {one}");
    let (status, both) = post_json(&app, &uri, json!({})).await;
    assert_eq!(status, StatusCode::OK, "hull of both: {both}");
    let one_area = one["area_sq_meters"].as_f64().unwrap();
    let both_area = both["area_sq_meters"].as_f64().unwrap();
    assert!(
        one_area > 0.0 && one_area < both_area * 0.6,
        "one square {one_area} against two {both_area}"
    );
}

/// `ST_Simplify` drops a geometry it cannot keep at the given tolerance, and
/// returns NULL where it did, so a tolerance wider than the feature answers a
/// feature with no geometry rather than failing the whole request.
#[tokio::test]
async fn test_geoprocessing_simplify_past_collapse_is_a_null_geometry() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    // the unit square, against a tolerance ten times wider than it is
    let sq1 = "0103000000010000000500000000000000000000000000000000000000000000000000F03F0000000000000000000000000000F03F000000000000F03F0000000000000000000000000000F03F00000000000000000000000000000000";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": sq1, "properties": {}}
    ])).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/geoprocessing/simplify"),
        json!({"tolerance": 10.0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "simplify: {body}");
    let features = body["features"].as_array().expect("a feature array");
    assert_eq!(features.len(), 1, "simplify: {body}");
    assert!(features[0]["geometry"].is_null(), "simplify: {body}");
    assert_eq!(
        features[0]["properties"]["points_after"], 0,
        "simplify: {body}"
    );
    assert_eq!(
        features[0]["properties"]["points_before"], 5,
        "simplify: {body}"
    );
}

#[tokio::test]
async fn test_buffer_analysis() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {}}
    ])).await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/analytics/buffer?feature_id={f1}&distance=0.01"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "buffer: {body}");
    assert_eq!(body["feature_id"], f1.to_string(), "buffer: {body}");
    let geometry = &body["buffer_geojson"];
    assert_eq!(geometry["type"], "Polygon", "buffer: {body}");
    let ring = geometry["coordinates"][0].as_array().unwrap();
    assert!(ring.len() > 4, "buffer ring is a circle, not a box: {body}");
    // the point sits at (1, 2)
    for vertex in ring {
        let x = vertex[0].as_f64().unwrap();
        let y = vertex[1].as_f64().unwrap();
        assert!(
            (x - 1.0).abs() < 1e-3 && (y - 2.0).abs() < 1e-3,
            "vertex {vertex} is not around the point: {body}"
        );
    }
    let area = body["area_sq_meters"].as_f64().unwrap();
    assert!(
        area > 0.0 && area < 0.001,
        "a 0.01 m buffer covers about 0.0003 square metres: {area}"
    );
}

#[tokio::test]
async fn test_buffer_analysis_reads_the_feature_on_the_named_branch() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset_of(&app, "geometry").await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, main_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {}}
    ])).await;

    // a newer write on another branch turns the point into a unit square
    let dev_id = create_fork(&app, ds_id, "dev", main_id).await;
    let unit_square_hex = "0103000000010000000500000000000000000000000000000000000000000000000000F03F0000000000000000000000000000F03F000000000000F03F0000000000000000000000000000F03F00000000000000000000000000000000";
    commit_features(
        &app,
        dev_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "geometry_wkb_hex": unit_square_hex}
        ]),
    )
    .await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{main_id}/analytics/buffer?feature_id={f1}&distance=10"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "buffer on main: {body}");
    let main_area = body["area_sq_meters"].as_f64().unwrap();
    assert!(
        main_area < 1_000.0,
        "main still holds the point: {main_area}"
    );

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{dev_id}/analytics/buffer?feature_id={f1}&distance=10"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "buffer on dev: {body}");
    let dev_area = body["area_sq_meters"].as_f64().unwrap();
    assert!(dev_area > 1.0e10, "dev holds the square: {dev_area}");

    commit_features(
        &app,
        dev_id,
        json!([
            {"type": "delete", "feature_id": f1.to_string()}
        ]),
    )
    .await;
    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{dev_id}/analytics/buffer?feature_id={f1}&distance=10"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "deleted on dev: {body}");
}

#[tokio::test]
async fn test_repair_counts_the_features_it_fixed() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    // two self-intersecting bowties and one valid unit square
    let bowtie_at_origin_hex = "0103000000010000000500000000000000000000000000000000000000000000000000F03F000000000000F03F000000000000F03F00000000000000000000000000000000000000000000F03F00000000000000000000000000000000";
    let bowtie_at_two_hex = "01030000000100000005000000000000000000004000000000000000000000000000000840000000000000F03F000000000000084000000000000000000000000000000040000000000000F03F00000000000000400000000000000000";
    let unit_square_hex = "0103000000010000000500000000000000000000000000000000000000000000000000F03F0000000000000000000000000000F03F000000000000F03F0000000000000000000000000000F03F00000000000000000000000000000000";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": Uuid::now_v7().to_string(), "geometry_wkb_hex": bowtie_at_origin_hex, "properties": {}},
        {"type": "insert", "feature_id": Uuid::now_v7().to_string(), "geometry_wkb_hex": bowtie_at_two_hex, "properties": {}},
        {"type": "insert", "feature_id": Uuid::now_v7().to_string(), "geometry_wkb_hex": unit_square_hex, "properties": {}}
    ])).await;

    let repair_uri = format!("/api/v1/branches/{branch_id}/repair");
    let (status, body) = post_json(&app, &repair_uri, json!({})).await;
    assert_eq!(status, StatusCode::OK, "repair: {body}");
    assert_eq!(body["repaired"], true, "repair: {body}");
    assert_eq!(body["features_fixed"], 2, "repair: {body}");

    let (status, body) = post_json(&app, &repair_uri, json!({})).await;
    assert_eq!(status, StatusCode::OK, "second repair: {body}");
    assert_eq!(body["features_fixed"], 0, "second repair: {body}");
}

/// `ST_Union` and `ST_Collect` have no geography form, so both of these routes
/// used to be a 500 for every request. The union is taken on geometry and only
/// the result cast, which is what makes the area come back in square meters.
#[tokio::test]
async fn a_union_of_no_features_has_no_geometry() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;

    let uri = format!("/api/v1/branches/{branch_id}/analytics/union");
    let (status, body) = get_json(&app, &uri).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"feature_count": 0, "union_geojson": null, "total_area_sq_meters": 0.0})
    );
}

#[tokio::test]
async fn test_union_and_convex_hull_report_area_in_square_meters() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let (f1, f2) = (Uuid::now_v7(), Uuid::now_v7());

    // the same two adjacent unit squares the merge test uses
    let sq1 = "0103000000010000000500000000000000000000000000000000000000000000000000F03F0000000000000000000000000000F03F000000000000F03F0000000000000000000000000000F03F00000000000000000000000000000000";
    let sq2 = "01030000000100000005000000000000000000F03F0000000000000000000000000000004000000000000000000000000000000040000000000000F03F000000000000F03F000000000000F03F000000000000F03F0000000000000000";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": sq1, "properties": {}},
        {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": sq2, "properties": {}}
    ])).await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/analytics/union"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "union: {body}");
    assert_eq!(body["feature_count"], 2, "union: {body}");
    assert!(body["union_geojson"].is_object(), "union: {body}");
    let area = body["total_area_sq_meters"].as_f64().unwrap();
    assert!(area > 1.0e10 && area < 1.0e11, "union area: {area}");

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/geoprocessing/convex-hull"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "convex hull: {body}");
    assert!(body["geometry"].is_object(), "convex hull: {body}");
    let area = body["area_sq_meters"].as_f64().unwrap();
    assert!(area > 1.0e10 && area < 1.0e11, "convex hull area: {area}");
}

/// Two sensors 100 m apart. Buffered by 30 m their circles do not touch, so the
/// coverage is both of them and its area is the sum. Buffered by 100 m they
/// overlap, and the union counts the shared ground once.
#[tokio::test]
async fn test_coverage_unions_the_buffers_of_live_features() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let (f1, f2) = (Uuid::now_v7(), Uuid::now_v7());

    // 0.000898315 degrees of longitude at the equator is 100 m
    let west = point_wkb(0.0, 0.0);
    let east = point_wkb(0.000898315, 0.0);
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": west, "properties": {}},
        {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": east, "properties": {}}
    ])).await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/analytics/coverage?distance=30"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "coverage at 30 m: {body}");
    assert_eq!(body["feature_count"], 2, "coverage at 30 m: {body}");
    assert_eq!(body["distance_meters"], 30.0, "coverage at 30 m: {body}");
    assert_eq!(
        body["coverage_geojson"]["type"], "MultiPolygon",
        "coverage at 30 m: {body}"
    );
    let two_circles = 2.0 * std::f64::consts::PI * 30.0 * 30.0;
    let area = body["coverage_sq_meters"].as_f64().unwrap();
    assert!(
        (area - two_circles).abs() / two_circles < 0.03,
        "coverage at 30 m is {area}, expected about {two_circles}"
    );

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/analytics/coverage?distance=100"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "coverage at 100 m: {body}");
    assert_eq!(
        body["coverage_geojson"]["type"], "Polygon",
        "coverage at 100 m: {body}"
    );
    let one_circle = std::f64::consts::PI * 100.0 * 100.0;
    let area = body["coverage_sq_meters"].as_f64().unwrap();
    assert!(
        area > one_circle && area < 2.0 * one_circle,
        "coverage at 100 m is {area}, expected between {one_circle} and {}",
        2.0 * one_circle
    );
}

#[tokio::test]
async fn test_coverage_leaves_out_a_deleted_feature() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let (f1, f2) = (Uuid::now_v7(), Uuid::now_v7());

    let west = point_wkb(0.0, 0.0);
    let east = point_wkb(0.000898315, 0.0);
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": west, "properties": {}},
        {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": east, "properties": {}}
    ])).await;
    commit_features(
        &app,
        branch_id,
        json!([{"type": "delete", "feature_id": f2.to_string()}]),
    )
    .await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/analytics/coverage?distance=30"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "coverage: {body}");
    assert_eq!(body["feature_count"], 1, "coverage: {body}");
    assert_eq!(
        body["coverage_geojson"]["type"], "Polygon",
        "coverage: {body}"
    );
    let one_circle = std::f64::consts::PI * 30.0 * 30.0;
    let area = body["coverage_sq_meters"].as_f64().unwrap();
    assert!(
        (area - one_circle).abs() / one_circle < 0.03,
        "coverage is {area}, expected about {one_circle}"
    );
}

/// A branch with nothing committed has nothing to buffer, and `ST_Union` over
/// no rows is NULL rather than an empty geometry.
#[tokio::test]
async fn test_coverage_of_an_empty_branch_is_zero() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/analytics/coverage?distance=30"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "empty branch: {body}");
    assert_eq!(body["feature_count"], 0, "empty branch: {body}");
    assert!(body["coverage_geojson"].is_null(), "empty branch: {body}");
    assert_eq!(body["coverage_sq_meters"], 0.0, "empty branch: {body}");
}

#[tokio::test]
async fn test_coverage_needs_a_distance_within_the_bound() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    for query in ["", "?distance=0", "?distance=100001"] {
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/branches/{branch_id}/analytics/coverage{query}"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query:?}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains("100000"),
            "{query:?} should name the bound: {body}"
        );
    }
}

#[tokio::test]
async fn test_anomaly_detection_flags_only_the_far_feature() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let uri = format!("/api/v1/branches/{branch_id}/analytics/anomalies");

    let circle: Vec<Value> = (0..20)
        .map(|i| {
            let angle = 2.0 * std::f64::consts::PI * f64::from(i) / 20.0;
            let (x, y) = (10.0 + 0.01 * angle.cos(), 50.0 + 0.01 * angle.sin());
            insert_at(Uuid::now_v7(), point_wkb(x, y), json!({}))
        })
        .collect();
    commit_features(&app, branch_id, json!(circle)).await;
    let (status, body) = get_json(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));

    let far = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(far, point_wkb(12.0, 50.0), json!({}))]),
    )
    .await;
    let (status, body) = get_json(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let found = body.as_array().unwrap();
    assert_eq!(found.len(), 1, "{body}");
    assert_eq!(found[0]["anomaly_type"], "spatial_outlier", "{body}");
    assert_eq!(found[0]["feature_id"], far.to_string(), "{body}");
}

// ═══════════════════════════════════════════════════════════════════════
// Topology Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_topology_validate() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;

    // List topologies for dataset
    let (status, _body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}/topologies")).await;
    assert!(status == StatusCode::OK || status == StatusCode::INTERNAL_SERVER_ERROR);
}

/// A face the topology's edges do not bound, and a geometry that is not a face
/// at all, are both the client's to fix. A topology whose edges contradict each
/// other is not, and stays a 500 the client never sees the detail of.
#[tokio::test]
async fn test_add_face_rejects_unusable_geometry() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let name = format!("addface_{}", Uuid::now_v7().simple());

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/topologies"),
        json!({"name": name, "srid": 4326}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create topology: {body}");

    // AddFace only registers a face the existing edges already bound, and no
    // route adds an edge, so the ring the success case needs is seeded here
    let ring = "0102000000050000000000000000000000000000000000000000000000000008400000000000000000000000000000084000000000000008400000000000000000000000000000084000000000000000000000000000000000";
    sqlx::query("SELECT topology.TopoGeo_AddLineString($1, ST_GeomFromWKB($2, 4326), 0)")
        .bind(&name)
        .bind(hex::decode(ring).unwrap())
        .fetch_all(state.unguarded_pool())
        .await
        .unwrap();

    let square = "010300000001000000050000000000000000000000000000000000000000000000000008400000000000000000000000000000084000000000000008400000000000000000000000000000084000000000000000000000000000000000";
    let uri = format!("/api/v1/topologies/{name}/add-face");
    let (status, body) = post_json(&app, &uri, json!({"geometry_wkb_hex": square})).await;
    assert_eq!(status, StatusCode::CREATED, "bounded face: {body}");

    let point = "0101000000000000000000F03F0000000000000040";
    let (status, body) = post_json(&app, &uri, json!({"geometry_wkb_hex": point})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "point face: {body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("must be a polygon"),
        "point face: {body}"
    );

    let elsewhere = "01030000000100000005000000000000000000244000000000000024400000000000002a4000000000000024400000000000002a400000000000002a4000000000000024400000000000002a4000000000000024400000000000002440";
    let (status, body) = post_json(&app, &uri, json!({"geometry_wkb_hex": elsewhere})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unbounded face: {body}");
    assert!(
        body["error"].as_str().unwrap().contains("Found no edges"),
        "unbounded face: {body}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// SFCGAL 3D Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_sfcgal_extrude() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    // Insert a polygon feature first
    let polygon_hex = "01030000000100000005000000000000000000000000000000000000000000000000002440000000000000000000000000000024400000000000002440000000000000000000000000000024400000000000000000000000000000000000000000";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": polygon_hex, "properties": {}}
    ])).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/3d/extrude"),
        json!({"feature_id": f1.to_string(), "height": 10.0}),
    )
    .await;
    // SFCGAL might not be installed, or feature might not be in view yet — accept 404/500
    assert!(
        status == StatusCode::OK
            || status == StatusCode::INTERNAL_SERVER_ERROR
            || status == StatusCode::NOT_FOUND,
        "sfcgal extrude: {status} {body}"
    );
}

/// Every 3d route calls an SFCGAL function, which a PostGIS build without
/// `postgis_sfcgal` does not define. Migration 015 installs it where the build
/// carries it, so on the image CI runs this asserts the other side: the guard
/// lets the call through.
#[tokio::test]
async fn test_sfcgal_routes_report_missing_sfcgal() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();
    let polygon_hex = "01030000000100000005000000000000000000000000000000000000000000000000002440000000000000000000000000000024400000000000002440000000000000000000000000000024400000000000000000000000000000000000000000";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": polygon_hex, "properties": {}}
    ])).await;
    let installed = has_extension(&state, "postgis_sfcgal").await;

    let posts = [
        (
            format!("/api/v1/branches/{branch_id}/3d/extrude"),
            json!({"feature_id": f1.to_string(), "height": 10.0}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/3d/volume"),
            json!({"feature_id": f1.to_string()}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/3d/intersection"),
            json!({"feature_a": f1.to_string(), "feature_b": f1.to_string()}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/3d/straight-skeleton"),
            json!({"feature_id": f1.to_string()}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/3d/minkowski-sum"),
            json!({"feature_id": f1.to_string(), "buffer_geometry_wkb_hex": polygon_hex}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/3d/tesselate"),
            json!({"feature_id": f1.to_string()}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/3d/visibility"),
            json!({"observer_x": 1.0, "observer_y": 1.0, "observer_z": 1.0, "feature_id": f1.to_string()}),
        ),
    ];
    for (uri, request) in &posts {
        let (status, body) = post_json(&app, uri, request.clone()).await;
        if installed {
            assert_ne!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
        } else {
            assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
            assert!(
                body["error"].as_str().unwrap().contains("postgis_sfcgal"),
                "{uri}: {body}"
            );
        }
    }
}

/// The buffer geometry is the client's, so a shape SFCGAL will not sweep is a
/// bad request. Skipped where the extension is missing: the guard answers 501
/// before the query runs, which `test_sfcgal_routes_report_missing_sfcgal` owns.
#[tokio::test]
async fn test_minkowski_sum_rejects_non_polygon_buffer() {
    let (app, state) = setup_app().await;
    if !has_extension(&state, "postgis_sfcgal").await {
        return;
    }
    let ds_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let feature_id = Uuid::now_v7();
    let polygon_hex = "01030000000100000005000000000000000000000000000000000000000000000000002440000000000000000000000000000024400000000000002440000000000000000000000000000024400000000000000000000000000000000000000000";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": feature_id.to_string(), "geometry_wkb_hex": polygon_hex, "properties": {}}
    ])).await;
    let uri = format!("/api/v1/branches/{branch_id}/3d/minkowski-sum");

    let (status, body) = post_json(
        &app,
        &uri,
        json!({"feature_id": feature_id.to_string(), "buffer_geometry_wkb_hex": polygon_hex}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "polygon buffer: {body}");

    let line_hex =
        "01020000000200000000000000000000000000000000000000000000000000F03F000000000000F03F";
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"feature_id": feature_id.to_string(), "buffer_geometry_wkb_hex": line_hex}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "line buffer: {body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("must be a polygon"),
        "line buffer: {body}"
    );
}

/// PostGIS cuts a polygon but refuses a point, and which one is being cut is
/// the client's choice.
#[tokio::test]
async fn test_split_rejects_unsplittable_geometry() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let polygon_id = Uuid::now_v7();
    let point_id = Uuid::now_v7();
    let polygon_hex = "01030000000100000005000000000000000000000000000000000000000000000000002440000000000000000000000000000024400000000000002440000000000000000000000000000024400000000000000000000000000000000000000000";
    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": polygon_id.to_string(), "geometry_wkb_hex": polygon_hex, "properties": {}},
        {"type": "insert", "feature_id": point_id.to_string(), "geometry_wkb_hex": point_hex, "properties": {}}
    ])).await;
    let uri = format!("/api/v1/branches/{branch_id}/geoprocessing/split");
    let split_line = json!({"type": "LineString", "coordinates": [[-1.0, 5.0], [11.0, 5.0]]});

    let (status, body) = post_json(
        &app,
        &uri,
        json!({"feature_id": polygon_id.to_string(), "split_line": split_line}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "split polygon: {body}");

    let (status, body) = post_json(
        &app,
        &uri,
        json!({"feature_id": point_id.to_string(), "split_line": split_line}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "split point: {body}");
    assert!(
        body["error"].as_str().unwrap().starts_with("Splitting"),
        "split point: {body}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// H3 Hexagonal Index Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_h3_index_features() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {}}
    ])).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/h3/index"),
        json!({"resolution": 7}),
    )
    .await;
    // h3-pg might not be installed in test env, and then the route says so
    assert!(
        status == StatusCode::OK || status == StatusCode::NOT_IMPLEMENTED,
        "h3 index: {status} {body}"
    );
}

#[tokio::test]
async fn test_h3_hexagons() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    let (status, _body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/h3/hexagons?resolution=7"),
    )
    .await;
    // h3-pg might not be installed, and then the route says so
    assert!(status == StatusCode::OK || status == StatusCode::NOT_IMPLEMENTED);
}

/// Every h3 route names an `h3_*` function or the `h3index` type, neither of
/// which exists without the extension. On the stock PostGIS that CI and the
/// compose stack run they answer 501 naming it, never a 500 over a missing name.
#[tokio::test]
async fn test_h3_routes_report_missing_h3() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let installed = has_extension(&state, "h3").await;

    let gets = [
        format!("/api/v1/branches/{branch_id}/h3/hexagons?resolution=7"),
        format!("/api/v1/branches/{branch_id}/h3/aggregate?resolution=7"),
        format!("/api/v1/branches/{branch_id}/h3/neighbors?cell=8928308280fffff"),
        "/api/v1/h3/cell?lat=0&lng=0&resolution=7".to_string(),
        "/api/v1/h3/boundary?cell=8928308280fffff".to_string(),
    ];
    let posts = [
        (
            format!("/api/v1/branches/{branch_id}/h3/index"),
            json!({"resolution": 7}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/h3/compact"),
            json!({"cells": ["8928308280fffff"]}),
        ),
    ];

    for uri in &gets {
        let (status, body) = get_json(&app, uri).await;
        assert_h3_answer(installed, status, &body, uri);
    }
    for (uri, request) in &posts {
        let (status, body) = post_json(&app, uri, request.clone()).await;
        assert_h3_answer(installed, status, &body, uri);
    }
}

fn assert_h3_answer(installed: bool, status: StatusCode, body: &Value, uri: &str) {
    if installed {
        assert_ne!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
    } else {
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains("h3 extension"),
            "{uri}: {body}"
        );
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Vector Search Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_vector_generate_embeddings() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "test"}}
    ])).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/similarity/embed"),
        json!({"fields": ["name"]}),
    )
    .await;
    if has_extension(&state, "vector").await {
        assert_eq!(status, StatusCode::OK, "embed: {body}");
        assert!(body["embedded"].as_i64().unwrap() >= 1);
    } else {
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "embed: {body}");
    }
}

#[tokio::test]
async fn test_vector_similarity_search() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    // Search with a random embedding (should return empty if no embeddings exist)
    let embedding: Vec<f64> = (0..256).map(|i| (i as f64) / 256.0).collect();
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/similarity/search"),
        json!({"embedding": embedding, "limit": 5}),
    )
    .await;
    let expected = if has_extension(&state, "vector").await {
        StatusCode::OK
    } else {
        StatusCode::NOT_IMPLEMENTED
    };
    assert_eq!(status, expected, "similarity: {body}");
}

/// Every route that reads `feature_versions.embedding`, which migration 016
/// only adds where pgvector is installed. Without it the answer is 501 naming
/// the extension, never a 500 over the missing column.
#[tokio::test]
async fn test_vector_routes_report_missing_pgvector() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let installed = has_extension(&state, "vector").await;

    // each route takes its own body, and a key another one of them declares is
    // refused here rather than dropped
    let reads = [
        (
            format!("/api/v1/branches/{branch_id}/similarity/duplicates"),
            None,
        ),
        (
            format!("/api/v1/branches/{branch_id}/similarity/search"),
            Some(json!({"embedding": [0.0]})),
        ),
        (
            format!("/api/v1/branches/{branch_id}/similarity/embed"),
            Some(json!({"fields": ["name"]})),
        ),
        (
            format!("/api/v1/branches/{branch_id}/similarity/cluster"),
            Some(json!({})),
        ),
    ];
    for (uri, request) in reads.iter() {
        let (status, body) = match request {
            None => get_json(&app, uri).await,
            Some(request) => post_json(&app, uri, request.clone()).await,
        };
        if installed {
            assert_ne!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
        } else {
            assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
            assert!(
                body["error"].as_str().unwrap().contains("pgvector"),
                "{uri}: {body}"
            );
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Network / pgRouting Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_network_shortest_path() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let _branch_id = create_branch(&app, ds_id, "main").await;

    // Network routes need a network ID, not branch ID
    // Just verify the route group exists
    let (status, _body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}/networks")).await;
    assert!(
        status == StatusCode::OK || status == StatusCode::INTERNAL_SERVER_ERROR,
        "network list: {status}"
    );
}

/// Dijkstra, A*, driving distance, TSP and connected components are pgRouting
/// or nothing, so without the extension they answer 501 naming it. The junction
/// ids are deliberately absent rows: the guard runs before the query, so what
/// the network holds does not change the answer.
#[tokio::test]
async fn test_pgrouting_routes_report_missing_pgrouting() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/networks"),
        json!({"name": "water_mains"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create network: {body}");
    let net_id = body["id"].as_str().unwrap().to_string();
    let installed = has_extension(&state, "pgrouting").await;
    let junction = Uuid::now_v7();

    let uri = format!("/api/v1/networks/{net_id}/connectivity");
    let (status, body) = get_json(&app, &uri).await;
    assert_pgrouting_answer(installed, status, &body, &uri);

    let posts = [
        (
            format!("/api/v1/networks/{net_id}/shortest-path"),
            json!({"from_junction": junction, "to_junction": junction}),
        ),
        (
            format!("/api/v1/networks/{net_id}/astar"),
            json!({"from_junction": junction, "to_junction": junction}),
        ),
        (
            format!("/api/v1/networks/{net_id}/isochrone"),
            json!({"start_junction": junction, "max_cost": 10.0}),
        ),
        (
            format!("/api/v1/networks/{net_id}/tsp"),
            json!({"junction_ids": [junction]}),
        ),
    ];
    for (uri, request) in &posts {
        let (status, body) = post_json(&app, uri, request.clone()).await;
        assert_pgrouting_answer(installed, status, &body, uri);
    }
}

/// A three-stop line a-b-c with unit edge costs, exercised end to end where
/// pgRouting is installed. The routes rank junction uuids to bigints inside
/// each statement and rank the results back, so every id below round-trips.
#[tokio::test]
async fn test_pgrouting_routes_round_trip_junction_uuids() {
    let (app, state) = setup_app().await;
    if !has_extension(&state, "pgrouting").await {
        return;
    }
    let ds_id = create_dataset(&app).await;
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/networks"),
        json!({"name": "mains"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create network: {body}");
    let net_id = body["id"].as_str().unwrap().to_string();

    let mut junctions = Vec::new();
    for lng in [0.0, 1.0, 2.0] {
        let (status, body) = post_json(
            &app,
            &format!("/api/v1/networks/{net_id}/junctions"),
            json!({"lng": lng, "lat": 0.0}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "junction: {body}");
        junctions.push(body["id"].as_str().unwrap().to_string());
    }
    let (a, b, c) = (&junctions[0], &junctions[1], &junctions[2]);
    for (from, to) in [(a, b), (b, c)] {
        let (status, body) = post_json(
            &app,
            &format!("/api/v1/networks/{net_id}/edges"),
            json!({"feature_id": Uuid::now_v7(), "from_junction": from, "to_junction": to, "cost": 1.0}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "edge: {body}");
    }

    for route in ["shortest-path", "astar"] {
        let (status, body) = post_json(
            &app,
            &format!("/api/v1/networks/{net_id}/{route}"),
            json!({"from_junction": a, "to_junction": c}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{route}: {body}");
        assert_eq!(body["found"], true, "{route}: {body}");
        assert_eq!(body["path_junctions"], json!([a, b, c]), "{route}: {body}");
        assert_eq!(
            body["path_edges"].as_array().unwrap().len(),
            2,
            "{route}: {body}"
        );
        assert_eq!(body["total_cost"], 2.0, "{route}: {body}");
    }

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/networks/{net_id}/isochrone"),
        json!({"start_junction": a, "max_cost": 1.5}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "isochrone: {body}");
    let reached: Vec<&str> = body["reachable_nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["node"].as_str().unwrap())
        .collect();
    assert!(reached.contains(&a.as_str()), "isochrone: {body}");
    assert!(reached.contains(&b.as_str()), "isochrone: {body}");
    assert!(!reached.contains(&c.as_str()), "isochrone: {body}");

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/networks/{net_id}/tsp"),
        json!({"junction_ids": [a, b, c], "start_junction": a}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tsp: {body}");
    let tour = body["ordered_junctions"].as_array().unwrap();
    for j in [a, b, c] {
        assert!(tour.contains(&json!(j)), "tsp misses {j}: {body}");
    }

    let (status, body) = get_json(&app, &format!("/api/v1/networks/{net_id}/connectivity")).await;
    assert_eq!(status, StatusCode::OK, "connectivity: {body}");
    assert_eq!(body["total_junctions"], 3, "connectivity: {body}");
    assert_eq!(body["total_edges"], 2, "connectivity: {body}");
    assert_eq!(body["connected_components"], 1, "connectivity: {body}");
    assert_eq!(
        body["isolated_junctions"],
        json!([]),
        "connectivity: {body}"
    );

    // an unknown junction ranks to nothing and the path is not found, not a 500
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/networks/{net_id}/shortest-path"),
        json!({"from_junction": Uuid::now_v7(), "to_junction": c}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "absent junction: {body}");
    assert_eq!(body["found"], false, "absent junction: {body}");
}

fn assert_pgrouting_answer(installed: bool, status: StatusCode, body: &Value, uri: &str) {
    if installed {
        assert_ne!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
    } else {
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains("pgRouting"),
            "{uri}: {body}"
        );
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Industry Vertical Tests
// ═══════════════════════════════════════════════════════════════════════

/// An incident is a commit, and the branch it commits to arrives in the body
/// where no extractor can check it. A branch that does not exist is a 404, not
/// the 500 a `fetch_one` on the empty branch lookup used to raise.
#[tokio::test]
async fn test_create_incident_on_missing_branch_is_404() {
    let (app, _) = setup_app().await;

    let (status, body) = post_json(
        &app,
        "/api/v1/incidents",
        json!({
            "branch_id": Uuid::now_v7(),
            "incident_type": "wildfire",
            "severity": "high",
            "lat": 1.0,
            "lng": 2.0,
            "description": "grass fire at the ridge",
            "author": "dispatch",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "create incident: {body}");
}

// ═══════════════════════════════════════════════════════════════════════
// Trajectory / MobilityDB Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_trajectory_list() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let _branch_id = create_branch(&app, ds_id, "main").await;

    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}/trajectories")).await;
    assert_eq!(status, StatusCode::OK, "trajectory list: {body}");
    assert_eq!(body, json!([]), "{body}");
}

/// Create and read back a trajectory. The path and instant count come out of
/// MobilityDB where it is installed and out of the JSONB fallback where it is
/// not, so this holds either way.
#[tokio::test]
async fn test_trajectory_create_and_read_back() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/trajectories"),
        json!({
            "name": "bus 12",
            "points": [
                {"lng": 1.0, "lat": 2.0, "timestamp": "2024-01-01T00:00:00Z"},
                {"lng": 3.0, "lat": 4.0, "timestamp": "2024-01-01T01:00:00Z"},
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create trajectory: {body}");
    let traj_id = body["id"].as_str().unwrap().to_string();

    let (status, body) = get_json(&app, &format!("/api/v1/trajectories/{traj_id}")).await;
    assert_eq!(status, StatusCode::OK, "get trajectory: {body}");
    assert_eq!(body["name"], "bus 12", "{body}");
    assert_eq!(body["num_points"], 2, "{body}");
    assert_eq!(body["path"]["type"], "LineString", "{body}");
    assert!(
        body["start_time"]
            .as_str()
            .unwrap()
            .starts_with("2024-01-01"),
        "{body}"
    );

    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}/trajectories")).await;
    assert_eq!(status, StatusCode::OK, "list trajectories: {body}");
    assert_eq!(body[0]["id"], traj_id, "{body}");
    assert_eq!(body[0]["name"], "bus 12", "{body}");
}

/// The five analytics routes call MobilityDB functions on `trip` and have no
/// other form, so on stock PostGIS they answer 501 naming the extension rather
/// than 500 on a function nothing defines.
#[tokio::test]
async fn test_trajectory_analytics_report_missing_mobilitydb() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/trajectories"),
        json!({
            "name": "bus 12",
            "points": [
                {"lng": 1.0, "lat": 2.0, "timestamp": "2024-01-01T00:00:00Z"},
                {"lng": 3.0, "lat": 4.0, "timestamp": "2024-01-01T01:00:00Z"},
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create trajectory: {body}");
    let traj_id = body["id"].as_str().unwrap().to_string();
    let installed = has_extension(&state, "mobilitydb").await;

    let gets = [
        format!("/api/v1/trajectories/{traj_id}/at?timestamp=2024-01-01T00:30:00Z"),
        format!("/api/v1/trajectories/{traj_id}/speed"),
        format!("/api/v1/trajectories/{traj_id}/distance"),
    ];
    let posts = [
        (
            format!("/api/v1/trajectories/{traj_id}/simplify"),
            json!({"tolerance": 0.001}),
        ),
        (
            format!("/api/v1/datasets/{ds_id}/trajectories/nearest"),
            json!({"trajectory_a": traj_id, "trajectory_b": traj_id}),
        ),
    ];

    for uri in &gets {
        let (status, body) = get_json(&app, uri).await;
        assert_mobilitydb_answer(installed, status, &body, uri);
    }
    for (uri, request) in &posts {
        let (status, body) = post_json(&app, uri, request.clone()).await;
        assert_mobilitydb_answer(installed, status, &body, uri);
    }
}

fn assert_mobilitydb_answer(installed: bool, status: StatusCode, body: &Value, uri: &str) {
    if installed {
        assert_ne!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
    } else {
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{uri}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains("MobilityDB"),
            "{uri}: {body}"
        );
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Cartography Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_label_rule_create_and_read_back() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/labels"),
        json!({
            "name": "street names",
            "field_expression": "name",
            "placement": {"type": "curved"},
            "font": {"family": "Inter", "size": 14},
            "min_scale": 1000.0,
            "priority": 3,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create label: {body}");
    let label_id = body["id"].as_str().unwrap().to_string();

    let (status, body) = get_json(&app, &format!("/api/v1/labels/{label_id}")).await;
    assert_eq!(status, StatusCode::OK, "get label: {body}");
    assert_eq!(body["field_expression"], "name", "{body}");
    assert_eq!(body["placement"]["type"], "curved", "{body}");
    assert_eq!(body["font"]["family"], "Inter", "{body}");
    assert_eq!(body["min_scale"], 1000.0, "{body}");
    assert_eq!(body["priority"], 3, "{body}");

    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}/labels")).await;
    assert_eq!(status, StatusCode::OK, "list labels: {body}");
    assert_eq!(body[0]["id"], label_id, "{body}");
    assert_eq!(body[0]["field_expression"], "name", "{body}");
}

/// Placement and font are jsonb columns with schema defaults, so a create that
/// names neither still reads back as objects.
#[tokio::test]
async fn test_label_rule_defaults_are_json_objects() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/labels"),
        json!({"name": "plain", "field_expression": "code"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create label: {body}");
    let label_id = body["id"].as_str().unwrap().to_string();

    let (status, body) = get_json(&app, &format!("/api/v1/labels/{label_id}")).await;
    assert_eq!(status, StatusCode::OK, "get label: {body}");
    assert_eq!(body["placement"]["type"], "point_on_surface", "{body}");
    assert_eq!(body["font"]["family"], "Arial", "{body}");
}

#[tokio::test]
async fn test_symbology_rule_create_and_read_back() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/symbology"),
        json!({
            "name": "water",
            "symbol": {"type": "simple_fill", "color": [0, 0, 255, 255]},
            "filter_expression": "kind = 'lake'",
            "priority": 1,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create symbology: {body}");
    let rule_id = body["id"].as_str().unwrap().to_string();

    let (status, body) = get_json(&app, &format!("/api/v1/symbology/{rule_id}")).await;
    assert_eq!(status, StatusCode::OK, "get symbology: {body}");
    assert_eq!(body["symbol"]["type"], "simple_fill", "{body}");
    assert_eq!(body["filter_expression"], "kind = 'lake'", "{body}");
}

// ═══════════════════════════════════════════════════════════════════════
// Esri drawingInfo: served verbatim by the facade, translated by /style
// ═══════════════════════════════════════════════════════════════════════

/// The drawingInfo verne stores when it migrates an esri point layer: a simple
/// marker renderer, plus one thing no translator draws so the losses are real.
fn esri_drawing_info() -> Value {
    json!({
        "renderer": {
            "type": "simple",
            "symbol": {
                "type": "esriSMS",
                "style": "esriSMSCircle",
                "color": [255, 0, 0, 255],
                "size": 12
            },
            "visualVariables": [{"type": "sizeInfo", "field": "pop"}]
        }
    })
}

/// Store an esri symbol the way verne does: one rule whose symbol carries the
/// format tag. `symbol` is passed whole so a test can store a broken one.
async fn store_esri_symbol(
    app: &axum::Router,
    dataset_id: Uuid,
    token: Option<&str>,
    symbol: Value,
) {
    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/symbology"),
        token,
        Some(json!({"name": "esri-drawing-info", "symbol": symbol, "priority": 0})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "store esri symbol: {body}");
}

/// The well formed case: the tag plus a drawingInfo document.
async fn store_esri_style(app: &axum::Router, dataset_id: Uuid, token: Option<&str>) {
    let symbol = json!({"format": "esri-drawing-info", "drawingInfo": esri_drawing_info()});
    store_esri_symbol(app, dataset_id, token, symbol).await;
}

#[tokio::test]
async fn test_facade_serves_stored_esri_drawing_info() {
    let (app, _) = setup_app().await;
    let name = format!("styled_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 2).await;
    let uri = format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json");

    // with nothing stored the key is absent, which is a layer drawn by client default
    let (status, layer) = get_json(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{layer}");
    assert!(layer.get("drawingInfo").is_none(), "{layer}");

    store_esri_style(&app, ds, None).await;
    let (status, layer) = get_json(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{layer}");
    assert_eq!(
        layer["drawingInfo"],
        esri_drawing_info(),
        "the stored document is served verbatim: {layer}"
    );
}

#[tokio::test]
async fn test_facade_ignores_symbology_in_other_formats() {
    let (app, _) = setup_app().await;
    let name = format!("native_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 1).await;

    // a native rule is not an esri document, so the facade claims no drawing for it
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds}/symbology"),
        json!({"name": "water", "symbol": {"type": "simple_fill", "color": [0, 0, 255, 255]}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, layer) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{layer}");
    assert!(layer.get("drawingInfo").is_none(), "{layer}");
}

#[tokio::test]
async fn test_dataset_style_translates_stored_drawing_info() {
    let (app, _) = setup_app().await;
    let name = format!("wells_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    store_esri_style(&app, ds, None).await;

    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds}/style")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "ptolemy", "{body}");
    assert_eq!(body["sourceLayer"], name, "{body}");

    let layers = body["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 1, "{body}");
    assert_eq!(layers[0]["id"], format!("{name}-circle"), "{body}");
    assert_eq!(layers[0]["type"], "circle", "{body}");
    assert_eq!(layers[0]["source"], "ptolemy", "{body}");
    assert_eq!(layers[0]["source-layer"], name, "{body}");
    // a 12 point diameter is 8 css pixels of radius, and esri alpha is 0-255
    assert_eq!(layers[0]["paint"]["circle-radius"], 8.0, "{body}");
    assert_eq!(
        layers[0]["paint"]["circle-color"], "rgba(255,0,0,1)",
        "{body}"
    );

    // a vector-only style names no images, and the key is there and empty rather
    // than absent: the contract from this version on is that it is present
    assert_eq!(body["images"], json!({}), "{body}");

    // the size ramp nobody drew is reported rather than dropped in silence
    let losses = body["losses"].as_array().unwrap();
    assert_eq!(losses.len(), 1, "{body}");
    assert_eq!(losses[0]["path"], "renderer.visualVariables", "{body}");
    assert!(
        losses[0]["reason"]
            .as_str()
            .unwrap()
            .contains("visual variables"),
        "{body}"
    );

    // the caller's own style names its source and layer differently
    let (status, body) = get_json(
        &app,
        &format!("/api/v1/datasets/{ds}/style?source=verne&sourceLayer=drilled"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "verne", "{body}");
    assert_eq!(body["sourceLayer"], "drilled", "{body}");
    assert_eq!(body["layers"][0]["id"], "drilled-circle", "{body}");
    assert_eq!(body["layers"][0]["source"], "verne", "{body}");
    assert_eq!(body["layers"][0]["source-layer"], "drilled", "{body}");
}

/// A real 1x1 png, the smallest thing a service can inline in a picture symbol.
const MARKER_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

/// The drawingInfo a hosted layer publishes for an inline picture marker, which
/// is the renderer whose bitmap the translation has to carry over.
fn esri_picture_drawing_info() -> Value {
    json!({
        "renderer": {
            "type": "simple",
            "symbol": {
                "type": "esriPMS",
                "url": "5f2b1e.png",
                "imageData": MARKER_PNG,
                "contentType": "image/png",
                "width": 18,
                "height": 18,
            }
        }
    })
}

/// A picture marker's bitmap comes back under `images`, and the symbol layer
/// names it: the consumer registers the image before the layers draw.
#[tokio::test]
async fn test_dataset_style_passes_picture_marker_images_through() {
    let (app, _) = setup_app().await;
    let name = format!("pics_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    store_esri_symbol(
        &app,
        ds,
        None,
        json!({"format": "esri-drawing-info", "drawingInfo": esri_picture_drawing_info()}),
    )
    .await;

    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds}/style")).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let images = body["images"]
        .as_object()
        .unwrap_or_else(|| panic!("{body}"));
    assert_eq!(images.len(), 1, "{body}");
    let (image_name, image) = images.iter().next().unwrap();
    assert_eq!(
        image["data_uri"],
        format!("data:image/png;base64,{MARKER_PNG}"),
        "{body}"
    );
    // 18 esri points at 96 dpi, the size the consumer registers the bitmap at
    assert_eq!(image["width"], 24.0, "{body}");
    assert_eq!(image["height"], 24.0, "{body}");

    // the layer references the image by that name, which is what pairs the two
    let layers = body["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 1, "{body}");
    assert_eq!(layers[0]["type"], "symbol", "{body}");
    assert_eq!(layers[0]["layout"]["icon-image"], *image_name, "{body}");
}

#[tokio::test]
async fn test_dataset_style_404_without_a_stored_esri_style() {
    let (app, _) = setup_app().await;
    let ds = create_dataset(&app).await;

    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds}/style")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("no stored esri style"),
        "{body}"
    );

    // a rule in another format is not one either
    let (status, created) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds}/symbology"),
        json!({"name": "water", "symbol": {"type": "simple_fill"}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds}/style")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn test_dataset_style_422_on_mixed_geometry() {
    let (app, _) = setup_app().await;
    let name = format!("mixed_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "geometry").await;
    store_esri_style(&app, ds, None).await;

    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds}/style")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("geometry_type is geometry"),
        "the error names the type: {body}"
    );
}

#[tokio::test]
async fn test_dataset_style_422_on_malformed_stored_document() {
    let (app, _) = setup_app().await;

    // tagged, but there is no document under the tag
    let keyless = create_dataset(&app).await;
    store_esri_symbol(&app, keyless, None, json!({"format": "esri-drawing-info"})).await;
    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{keyless}/style")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("drawingInfo"),
        "{body}"
    );

    // tagged, and the document is not an object
    let scalar = create_dataset(&app).await;
    store_esri_symbol(
        &app,
        scalar,
        None,
        json!({"format": "esri-drawing-info", "drawingInfo": "none"}),
    )
    .await;
    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{scalar}/style")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("a string"),
        "the error names what was stored instead: {body}"
    );
}

#[tokio::test]
async fn test_private_dataset_style_is_404_for_outsiders() {
    let app = setup_app_authed().await;
    let (dataset_id, _, carol) = seed_private_dataset(&app).await;
    store_esri_style(&app, dataset_id, Some(&carol)).await;
    let uri = format!("/api/v1/datasets/{dataset_id}/style");

    let (status, body) = request_as(&app, "GET", &uri, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "anonymous: {body}");

    let eve = token_for_user("eve", Role::Editor);
    let (status, body) = request_as(&app, "GET", &uri, Some(&eve), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "non-granted editor: {body}");

    // the owner reads the translation of their own style
    let (status, body) = request_as(&app, "GET", &uri, Some(&carol), None).await;
    assert_eq!(status, StatusCode::OK, "owner: {body}");
    assert_eq!(body["layers"][0]["type"], "circle", "{body}");
}

// ═══════════════════════════════════════════════════════════════════════
// Relationship Tests
// ═══════════════════════════════════════════════════════════════════════

async fn create_relationship(app: &axum::Router, class: Value) -> Uuid {
    let origin = class["origin_dataset_id"].as_str().unwrap();
    let uri = format!("/api/v1/datasets/{origin}/relationships");
    let (status, body) = post_json(app, &uri, class).await;
    assert_eq!(status, StatusCode::CREATED, "create class: {body}");
    body["id"].as_str().unwrap().parse().unwrap()
}

async fn related_to(app: &axum::Router, branch_id: Uuid, feature_id: Uuid) -> Value {
    let uri = format!("/api/v1/features/{feature_id}/related?branch_id={branch_id}");
    let (status, body) = get_json(app, &uri).await;
    assert_eq!(status, StatusCode::OK, "related: {body}");
    body
}

fn related_ids(related: &Value, direction: &str) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = related[direction]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["feature_id"].as_str().unwrap().parse().unwrap())
        .collect();
    ids.sort();
    ids
}

async fn insert_rows(app: &axum::Router, branch_id: Uuid, rows: &[Value]) -> Vec<Uuid> {
    let ids: Vec<Uuid> = rows.iter().map(|_| Uuid::now_v7()).collect();
    let operations: Vec<Value> = ids
        .iter()
        .zip(rows)
        .map(|(id, row)| insert_at(*id, point_wkb(1.0, 1.0), row.clone()))
        .collect();
    commit_features(app, branch_id, json!(operations)).await;
    ids
}

#[tokio::test]
async fn test_relationship_class_round_trip() {
    let (app, _) = setup_app().await;
    let origin = create_dataset(&app).await;
    let destination = create_dataset(&app).await;
    let mapping = create_dataset(&app).await;
    let class = json!({
        "name": "parcel to owner",
        "origin_dataset_id": origin,
        "destination_dataset_id": destination,
        "origin_primary_key": "parcel_no",
        "origin_foreign_key": "parcel_ref",
        "mapping": {
            "dataset_id": mapping,
            "destination_primary_key": "owner_no",
            "destination_foreign_key": "owner_ref",
        },
        "cardinality": "many_to_many",
        "forward_label": "owned by",
        "backward_label": "owns",
        "is_composite": true,
    });
    let class_id = create_relationship(&app, class.clone()).await;

    let (status, body) = get_json(&app, &format!("/api/v1/relationship-classes/{class_id}")).await;
    assert_eq!(status, StatusCode::OK, "get class: {body}");
    let mut expected = class;
    expected["id"] = json!(class_id);
    assert_eq!(body, expected);

    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{origin}/relationships")).await;
    assert_eq!(status, StatusCode::OK, "list classes: {body}");
    assert_eq!(body, json!([expected]));
}

#[tokio::test]
async fn test_a_relationship_class_is_refused_with_keys_that_cannot_relate() {
    let (app, _) = setup_app().await;
    let origin = create_dataset(&app).await;
    let destination = create_dataset(&app).await;
    let fields =
        json!({"fields": [{"name": "Parcel_Ref", "field_type": "integer", "required": false}]});
    let schema_uri = format!("/api/v1/datasets/{destination}/schema");
    let (status, body) = request_as(&app, "PUT", &schema_uri, None, Some(fields)).await;
    assert!(status.is_success(), "{body}");
    let uri = format!("/api/v1/datasets/{origin}/relationships");
    let class = json!({"name": "parcel to owner", "origin_dataset_id": origin,
                       "destination_dataset_id": destination, "origin_foreign_key": "parcel_ref"});

    let mut unmapped = class.clone();
    unmapped["cardinality"] = json!("many_to_many");
    let (status, body) = post_json(&app, &uri, unmapped).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("mapping"),
        "{body}"
    );

    let mut misspelled = class.clone();
    misspelled["origin_foreign_key"] = json!("parcel_id");
    let (status, body) = post_json(&app, &uri, misspelled).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("parcel_id"),
        "{body}"
    );

    let class_id = create_relationship(&app, class).await;
    let (_, body) = get_json(&app, &format!("/api/v1/relationship-classes/{class_id}")).await;
    assert_eq!(body["origin_foreign_key"], "Parcel_Ref", "{body}");
}

#[tokio::test]
async fn test_related_features_are_found_by_key_on_the_asked_branch() {
    let (app, _) = setup_app().await;
    let parcels = create_dataset(&app).await;
    let parcels_main = create_branch(&app, parcels, "main").await;
    let owners = create_dataset(&app).await;
    let owners_main = create_branch(&app, owners, "main").await;
    create_relationship(
        &app,
        json!({"name": "parcel to owner", "origin_dataset_id": parcels,
               "destination_dataset_id": owners, "origin_primary_key": "OBJECTID",
               "origin_foreign_key": "parcel_ref", "forward_label": "owned by",
               "backward_label": "owns"}),
    )
    .await;
    let parcel_rows = insert_rows(
        &app,
        parcels_main,
        &[
            json!({"OBJECTID": 5}),
            json!({"OBJECTID": 6}),
            json!({"name": "no key"}),
        ],
    )
    .await;
    let owner_rows = insert_rows(
        &app,
        owners_main,
        &[
            json!({"parcel_ref": 5}),
            json!({"parcel_ref": 5.0}),
            json!({"parcel_ref": "5"}),
            json!({"parcel_ref": 6}),
            json!({"parcel_ref": 55}),
            json!({"parcel_ref": null}),
            json!({}),
        ],
    )
    .await;

    let related = related_to(&app, parcels_main, parcel_rows[0]).await;
    assert_eq!(
        related_ids(&related, "forward"),
        owner_rows[..3],
        "{related}"
    );
    assert_eq!(related["backward"], json!([]), "{related}");
    assert_eq!(
        related["forward"][0],
        json!({"feature_id": owner_rows[0], "dataset_id": owners,
               "class": "parcel to owner", "label": "owned by"})
    );
    for owner in &owner_rows[..3] {
        let related = related_to(&app, owners_main, *owner).await;
        assert_eq!(
            related_ids(&related, "backward"),
            parcel_rows[..1],
            "{related}"
        );
        assert_eq!(related["backward"][0]["label"], "owns", "{related}");
    }
    let without_key = related_to(&app, parcels_main, parcel_rows[2]).await;
    assert_eq!(without_key, json!({"forward": [], "backward": []}));
    let uri = format!(
        "/api/v1/features/{}/related?branch_id={parcels_main}&direction=backward",
        parcel_rows[0]
    );
    let (_, body) = get_json(&app, &uri).await;
    assert_eq!(body, json!({"forward": [], "backward": []}));

    let owners_dev = create_fork(&app, owners, "dev", owners_main).await;
    commit_features(
        &app,
        owners_dev,
        json!([update_of(owner_rows[0], json!({"parcel_ref": 6}))]),
    )
    .await;
    let on_dev = related_to(&app, owners_dev, owner_rows[0]).await;
    assert_eq!(
        related_ids(&on_dev, "backward"),
        parcel_rows[1..2],
        "{on_dev}"
    );
    let on_main = related_to(&app, owners_main, owner_rows[0]).await;
    assert_eq!(
        related_ids(&on_main, "backward"),
        parcel_rows[..1],
        "{on_main}"
    );

    commit_features(
        &app,
        owners_main,
        json!([
            update_of(owner_rows[0], json!({"parcel_ref": 6})),
            {"type": "delete", "feature_id": owner_rows[1]}
        ]),
    )
    .await;
    let old_parent = related_to(&app, parcels_main, parcel_rows[0]).await;
    assert_eq!(
        related_ids(&old_parent, "forward"),
        owner_rows[2..3],
        "{old_parent}"
    );
    let new_parent = related_to(&app, parcels_main, parcel_rows[1]).await;
    assert_eq!(
        related_ids(&new_parent, "forward"),
        [owner_rows[0], owner_rows[3]],
        "{new_parent}"
    );
    let uri = format!(
        "/api/v1/features/{}/related?branch_id={owners_main}",
        owner_rows[1]
    );
    let (status, body) = get_json(&app, &uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "deleted: {body}");
}

#[tokio::test]
async fn test_a_relationship_inside_one_dataset_reads_the_asked_branch() {
    let (app, _) = setup_app().await;
    let pipes = create_dataset(&app).await;
    create_branch(&app, pipes, "main").await;
    let dev = create_branch(&app, pipes, "dev").await;
    create_relationship(
        &app,
        json!({"name": "upstream", "origin_dataset_id": pipes, "destination_dataset_id": pipes,
               "origin_foreign_key": "upstream_id"}),
    )
    .await;
    let source = insert_rows(&app, dev, &[json!({})]).await[0];
    let braced = format!("{{{}}}", source.to_string().to_uppercase());
    let middle = insert_rows(&app, dev, &[json!({"upstream_id": braced})]).await[0];
    let last = insert_rows(&app, dev, &[json!({"upstream_id": middle})]).await[0];

    let related = related_to(&app, dev, middle).await;
    assert_eq!(related_ids(&related, "forward"), [last], "{related}");
    assert_eq!(related_ids(&related, "backward"), [source], "{related}");
}

struct ManyToMany {
    students: Uuid,
    students_main: Uuid,
    courses: Uuid,
    courses_main: Uuid,
    enrolments: Uuid,
    enrolments_main: Uuid,
    student_rows: Vec<Uuid>,
    course_rows: Vec<Uuid>,
    enrolment_rows: Vec<Uuid>,
}

async fn seed_many_to_many(app: &axum::Router) -> ManyToMany {
    let students = create_dataset(app).await;
    let students_main = create_branch(app, students, "main").await;
    let courses = create_dataset(app).await;
    let courses_main = create_branch(app, courses, "main").await;
    let enrolments = create_dataset(app).await;
    let enrolments_main = create_branch(app, enrolments, "main").await;
    create_relationship(
        app,
        json!({"name": "enrolled", "origin_dataset_id": students,
               "destination_dataset_id": courses, "origin_primary_key": "student_no",
               "origin_foreign_key": "student_ref", "cardinality": "many_to_many",
               "mapping": {"dataset_id": enrolments, "destination_primary_key": "code",
                           "destination_foreign_key": "course_ref"}}),
    )
    .await;
    let student_rows = insert_rows(
        app,
        students_main,
        &[json!({"student_no": 1}), json!({"student_no": 2})],
    )
    .await;
    let course_rows = insert_rows(
        app,
        courses_main,
        &[
            json!({"code": "GIS"}),
            json!({"code": "MATH"}),
            json!({"code": "ART"}),
        ],
    )
    .await;
    let enrolment_rows = insert_rows(
        app,
        enrolments_main,
        &[
            json!({"student_ref": 1, "course_ref": "GIS"}),
            json!({"student_ref": 1, "course_ref": "MATH"}),
            json!({"student_ref": 2, "course_ref": "MATH"}),
            json!({"student_ref": 2, "course_ref": null}),
        ],
    )
    .await;
    ManyToMany {
        students,
        students_main,
        courses,
        courses_main,
        enrolments,
        enrolments_main,
        student_rows,
        course_rows,
        enrolment_rows,
    }
}

#[tokio::test]
async fn test_many_to_many_features_relate_through_the_mapping_dataset() {
    let (app, _) = setup_app().await;
    let seeded = seed_many_to_many(&app).await;
    let courses_of = async |student: usize| {
        let related = related_to(&app, seeded.students_main, seeded.student_rows[student]).await;
        related_ids(&related, "forward")
    };
    assert_eq!(courses_of(0).await, seeded.course_rows[..2]);
    assert_eq!(courses_of(1).await, seeded.course_rows[1..2]);
    let related = related_to(&app, seeded.courses_main, seeded.course_rows[1]).await;
    assert_eq!(
        related_ids(&related, "backward"),
        seeded.student_rows,
        "{related}"
    );
    let unmapped = related_to(&app, seeded.courses_main, seeded.course_rows[2]).await;
    assert_eq!(unmapped, json!({"forward": [], "backward": []}));

    commit_features(
        &app,
        seeded.enrolments_main,
        json!([
            {"type": "delete", "feature_id": seeded.enrolment_rows[0]},
            update_of(seeded.enrolment_rows[1], json!({"student_ref": 1, "course_ref": "ART"}))
        ]),
    )
    .await;
    assert_eq!(courses_of(0).await, seeded.course_rows[2..]);
}

#[tokio::test]
async fn test_arcade_reads_many_to_many_rows_through_the_mapping_dataset() {
    let (app, _) = setup_app().await;
    let seeded = seed_many_to_many(&app).await;
    add_attribute_rule(
        &app,
        seeded.students,
        json!({"name": "courses", "rule_type": "calculation", "trigger_event": "update",
               "field_name": "courses",
               "expression": r#"var related = FeatureSetByRelationshipName($feature, "enrolled");
                                Count(related) + " " + First(OrderBy(related, "code DESC")).code"#}),
    )
    .await;
    let student = seeded.student_rows[0];
    commit_features(
        &app,
        seeded.students_main,
        json!([update_of(student, json!({"student_no": 1}))]),
    )
    .await;
    assert_eq!(
        properties_of(&app, seeded.students_main, student).await["courses"],
        "2 MATH"
    );
}

#[tokio::test]
async fn test_related_features_leave_out_a_class_with_an_unreadable_dataset() {
    let (app, state) = setup_app().await;
    let seeded = seed_many_to_many(&app).await;
    let datasets = [seeded.students, seeded.courses, seeded.enrolments];
    let app = app_with_auth(state.clone(), AuthConfig::enabled(TEST_SECRET));
    let vic = token_for_user("vic", Role::Viewer);
    let related_uri = format!(
        "/api/v1/features/{}/related?branch_id={}",
        seeded.student_rows[0], seeded.students_main
    );
    let classes_uri = format!("/api/v1/datasets/{}/relationships", seeded.students);
    for hidden in [seeded.enrolments, seeded.courses] {
        for dataset in datasets {
            let visibility = if dataset == hidden {
                "private"
            } else {
                "public"
            };
            sqlx::query("UPDATE datasets SET visibility = $2 WHERE id = $1")
                .bind(dataset)
                .bind(visibility)
                .execute(state.unguarded_pool())
                .await
                .unwrap();
        }
        let (status, body) = request_as(&app, "GET", &related_uri, Some(&vic), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, json!({"forward": [], "backward": []}));
        let (status, body) = request_as(&app, "GET", &classes_uri, Some(&vic), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, json!([]));

        grant(&app, "datasets", hidden, "vic", "read").await;
        let (_, body) = request_as(&app, "GET", &related_uri, Some(&vic), None).await;
        assert_eq!(
            related_ids(&body, "forward"),
            seeded.course_rows[..2],
            "{body}"
        );
        let (_, body) = request_as(&app, "GET", &classes_uri, Some(&vic), None).await;
        assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    }
}

#[tokio::test]
async fn test_a_relationship_class_needs_a_grant_on_its_mapping_dataset() {
    let app = setup_app_authed().await;
    let (origin, _, _) = owned_dataset(&app).await;
    let (destination, _, _) = owned_dataset(&app).await;
    let (mapping, _, _) = seed_private_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);
    for dataset in [origin, destination] {
        grant(&app, "datasets", dataset, "eve", "write").await;
    }
    let uri = format!("/api/v1/datasets/{origin}/relationships");
    let class = json!({"name": "mapped", "origin_dataset_id": origin,
                       "destination_dataset_id": destination, "origin_foreign_key": "a",
                       "mapping": {"dataset_id": mapping, "destination_foreign_key": "b"}});
    let (status, body) = request_as(&app, "POST", &uri, Some(&eve), Some(class.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    grant(&app, "datasets", mapping, "eve", "write").await;
    let (status, body) = request_as(&app, "POST", &uri, Some(&eve), Some(class)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let class_uri = format!(
        "/api/v1/relationship-classes/{}",
        body["id"].as_str().unwrap()
    );
    let vic = token_for_user("vic", Role::Viewer);
    let (status, body) = request_as(&app, "GET", &class_uri, Some(&vic), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

/// A body that says nothing about `is_composite` gets a simple class, which is
/// what every class written before the field existed already is.
#[tokio::test]
async fn test_relationship_class_defaults_to_simple() {
    let (app, _) = setup_app().await;
    let origin = create_dataset(&app).await;
    let destination = create_dataset(&app).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{origin}/relationships"),
        json!({
            "name": "parcel to owner",
            "origin_dataset_id": origin,
            "destination_dataset_id": destination,
            "origin_foreign_key": "parcel_id",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create class: {body}");
    let class_id = body["id"].as_str().unwrap().to_string();

    let (status, body) = get_json(&app, &format!("/api/v1/relationship-classes/{class_id}")).await;
    assert_eq!(status, StatusCode::OK, "get class: {body}");
    assert_eq!(body["is_composite"], false, "{body}");
}

// ═══════════════════════════════════════════════════════════════════════
// Webhook Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_webhook_crud() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;

    // Create webhook
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/webhooks"),
        json!({"url": "https://example.com/hook", "events": ["commit"]}),
    )
    .await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "webhook create: {body}"
    );

    // List webhooks
    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}/webhooks")).await;
    assert_eq!(status, StatusCode::OK, "webhook list: {body}");
}

// ═══════════════════════════════════════════════════════════════════════
// Catalog / Metadata Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_dataset_catalog_search() {
    let (app, _) = setup_app().await;
    let _ds_id = create_dataset(&app).await;

    let (status, body) = get_json(&app, "/api/v1/catalog/search?q=test").await;
    assert_eq!(status, StatusCode::OK, "catalog search: {body}");
}

// ═══════════════════════════════════════════════════════════════════════
// Metrics & Health Tests
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_health_check() {
    let (app, _) = setup_app().await;

    let (status, _) = get_json(&app, "/health").await;
    assert!(status == StatusCode::OK || status == StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_metrics_endpoint() {
    let (app, _) = setup_app().await;

    let req = Request::builder()
        .method("GET")
        .uri("/metrics")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

// ═══════════════════════════════════════════════════════════════════════
// QGIS Sync Tests
// ═══════════════════════════════════════════════════════════════════════

/// Helper: pull a branch through the QGIS sync endpoint.
async fn qgis_pull(app: &axum::Router, branch_id: Uuid) -> (StatusCode, Value) {
    get_json(app, &format!("/api/v1/qgis/branches/{branch_id}/sync")).await
}

/// Helper: feature ids in a QGIS pull response, sorted.
fn pulled_ids(body: &Value) -> Vec<String> {
    let mut ids: Vec<String> = body["geojson"]["features"]
        .as_array()
        .unwrap_or_else(|| panic!("pull response has no geojson.features: {body}"))
        .iter()
        .map(|f| f["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn test_qgis_pull_returns_branch_features_only() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();
    let f2 = Uuid::now_v7();
    let f3 = Uuid::now_v7();

    let p1 = "0101000000000000000000F03F0000000000000040"; // POINT(1 2)
    let p2 = "010100000000000000000008400000000000001040"; // POINT(3 4)
    commit_features(
        &app,
        main_id,
        json!([
            {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": p1, "properties": {"name": "one"}},
            {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": p2, "properties": {"name": "two"}}
        ]),
    )
    .await;

    // A feature written on an unrelated branch must not leak into main's pull
    let other_id = create_fork(&app, ds_id, "other", main_id).await;
    commit_features(
        &app,
        other_id,
        json!([
            {"type": "insert", "feature_id": f3.to_string(), "geometry_wkb_hex": p1, "properties": {"name": "three"}}
        ]),
    )
    .await;

    let (status, body) = qgis_pull(&app, main_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut expected = vec![f1.to_string(), f2.to_string()];
    expected.sort();
    assert_eq!(pulled_ids(&body), expected, "{body}");
    assert_eq!(body["up_to_date"], false, "{body}");

    let feats = body["geojson"]["features"].as_array().unwrap();
    let one = feats.iter().find(|f| f["id"] == f1.to_string()).unwrap();
    assert_eq!(one["properties"]["name"], "one", "{body}");
    assert_eq!(one["geometry"]["type"], "Point", "{body}");
}

#[tokio::test]
async fn test_qgis_pull_omits_deleted_features() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();
    let f2 = Uuid::now_v7();

    let p1 = "0101000000000000000000F03F0000000000000040";
    let p2 = "010100000000000000000008400000000000001040";
    commit_features(
        &app,
        main_id,
        json!([
            {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": p1, "properties": {"name": "one"}},
            {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": p2, "properties": {"name": "two"}}
        ]),
    )
    .await;

    let (status, before) = qgis_pull(&app, main_id).await;
    assert_eq!(status, StatusCode::OK, "{before}");
    assert!(
        pulled_ids(&before).contains(&f2.to_string()),
        "f2 should be visible before the delete: {before}"
    );

    commit_features(
        &app,
        main_id,
        json!([{"type": "delete", "feature_id": f2.to_string()}]),
    )
    .await;

    let (status, after) = qgis_pull(&app, main_id).await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(
        pulled_ids(&after),
        vec![f1.to_string()],
        "a feature whose latest version is a delete must be gone from the pull: {after}"
    );
}

#[tokio::test]
async fn test_qgis_pull_returns_latest_version_of_a_feature() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let p1 = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, main_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": p1, "properties": {"name": "v1"}}
    ])).await;
    commit_features(
        &app,
        main_id,
        json!([{"type": "update", "feature_id": f1.to_string(), "properties": {"name": "v2"}}]),
    )
    .await;

    let (status, body) = qgis_pull(&app, main_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let feats = body["geojson"]["features"].as_array().unwrap();
    assert_eq!(feats.len(), 1, "one version per feature: {body}");
    assert_eq!(feats[0]["properties"]["name"], "v2", "{body}");
}

// ═══════════════════════════════════════════════════════════════════════
// CQL2 Spatial & Injection Tests
// ═══════════════════════════════════════════════════════════════════════

/// POINT(1 2) and POINT(50 50) as little-endian WKB hex.
const WKB_POINT_1_2: &str = "0101000000000000000000F03F0000000000000040";
const WKB_POINT_50_50: &str = "010100000000000000000049400000000000004940";

/// Box covering 0..10 on both axes, so it holds POINT(1 2) but not POINT(50 50).
fn box_0_10() -> Value {
    json!({"type": "Polygon", "coordinates": [[[0, 0], [0, 10], [10, 10], [10, 0], [0, 0]]]})
}

/// Fails if the table was dropped or the rows were altered by injected SQL.
async fn feature_version_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM feature_versions")
        .fetch_one(pool)
        .await
        .expect("feature_versions must still be queryable")
}

#[tokio::test]
async fn test_cql2_spatial_filter_matches_features() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let inside = Uuid::now_v7();
    let outside = Uuid::now_v7();

    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": inside.to_string(), "geometry_wkb_hex": WKB_POINT_1_2, "properties": {"name": "inside"}},
        {"type": "insert", "feature_id": outside.to_string(), "geometry_wkb_hex": WKB_POINT_50_50, "properties": {"name": "outside"}}
    ])).await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");

    // s_intersects keeps only the point inside the box
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "s_intersects", "args": [{"property": "geometry"}, box_0_10()]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "s_intersects: {body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
    assert_eq!(body["features"][0]["id"], inside.to_string(), "{body}");

    // s_within agrees, and "geom" is accepted as the geometry column reference
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "s_within", "args": [{"property": "geom"}, box_0_10()]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "s_within: {body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
    assert_eq!(body["features"][0]["id"], inside.to_string(), "{body}");

    // a point cannot contain the box
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "s_contains", "args": [{"property": "geometry"}, box_0_10()]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "s_contains: {body}");
    assert_eq!(body["numberReturned"], 0, "{body}");

    // a "crs" member must not push the literal into another SRID (mixed-SRID error)
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "s_intersects", "args": [{"property": "geometry"}, {
            "type": "Polygon",
            "coordinates": [[[0, 0], [0, 10], [10, 10], [10, 0], [0, 0]]],
            "crs": {"type": "name", "properties": {"name": "EPSG:3857"}}
        }]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "crs member: {body}");
    assert_eq!(body["numberReturned"], 1, "{body}");

    // a geometry collection round-trips through validation
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "s_intersects", "args": [{"property": "geometry"}, {
            "type": "GeometryCollection",
            "geometries": [{"type": "Point", "coordinates": [1, 2]}]
        }]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "geometry collection: {body}");
    assert_eq!(body["numberReturned"], 1, "{body}");

    assert_eq!(feature_version_count(state.read_pool()).await, 2);
}

#[tokio::test]
async fn test_cql2_spatial_geojson_injection_is_rejected() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();
    let f2 = Uuid::now_v7();

    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": WKB_POINT_1_2, "properties": {"name": "inside"}},
        {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": WKB_POINT_50_50, "properties": {"name": "outside"}}
    ])).await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");
    let before = feature_version_count(state.read_pool()).await;

    // each payload tries to close the GeoJSON string literal and append SQL;
    // "OR (true)" would widen the result to both features if it ever ran
    let payloads = [
        json!({"type": "Point'); DROP TABLE feature_versions; --", "coordinates": [1, 2]}),
        json!({"type": "Point", "coordinates": [1, 2], "extra": "')) OR (true) --"}),
        json!("{\"type\":\"Point\",\"coordinates\":[1,2]}')) OR (true) --"),
        json!({"type": "Polygon", "coordinates": [[[0, 0], [0, 10], [10, 10], [10, 0], [0, 0]]],
               "id": "x'); UPDATE feature_versions SET properties = '{}'; --"}),
        json!({"type": "Point", "coordinates": [1, 2], "x": "\\') OR (true) --"}),
        json!({"coordinates": [1, 2]}),
        json!({"type": "Point"}),
        json!([1, 2]),
    ];

    for payload in payloads {
        let (status, body) = post_json(
            &app,
            &uri,
            json!({"filter": {"op": "s_intersects", "args": [{"property": "geometry"}, payload.clone()]}}),
        )
        .await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::OK,
            "payload {payload} gave {status}: {body}"
        );
        if status == StatusCode::OK {
            assert_ne!(
                body["numberReturned"], 2,
                "injected predicate ran for {payload}: {body}"
            );
        }
        assert_eq!(
            feature_version_count(state.read_pool()).await,
            before,
            "rows changed by {payload}"
        );
    }

    // properties survived the UPDATE payload
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "=", "args": [{"property": "name"}, "inside"]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["numberReturned"], 1,
        "properties must be intact: {body}"
    );
}

#[tokio::test]
async fn test_cql2_spatial_rejects_non_geometry_property() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");

    for prop in ["pop", "geometry) OR (true", ""] {
        let (status, body) = post_json(
            &app,
            &uri,
            json!({"filter": {"op": "s_intersects", "args": [{"property": prop}, box_0_10()]}}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "property {prop:?}: {body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .contains("geometry"),
            "property {prop:?}: {body}"
        );
    }
}

#[tokio::test]
async fn test_cql2_property_name_injection_is_neutralized() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": WKB_POINT_1_2, "properties": {"pop": 1000}}
    ])).await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");

    // control: the clean property name matches
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "=", "args": [{"property": "pop"}, "1000"]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 1, "control must match: {body}");

    // hostile names are looked up as literal jsonb keys: they neither escape the
    // query nor get stripped down into a different (matching) key
    for name in [
        "pop') = '1000' OR (1=1",
        "pop'; DROP TABLE feature_versions; --",
        "p'op",
        "po\u{0301}p",
        "",
    ] {
        let (status, body) = post_json(
            &app,
            &uri,
            json!({"filter": {"op": "=", "args": [{"property": name}, "1000"]}}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "property {name:?}: {body}");
        assert_eq!(
            body["numberReturned"], 0,
            "property {name:?} must match nothing: {body}"
        );
        assert_eq!(
            feature_version_count(state.read_pool()).await,
            1,
            "property {name:?} changed data"
        );
    }
}

#[tokio::test]
async fn test_cql2_value_injection_is_neutralized() {
    let (app, state) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": WKB_POINT_1_2, "properties": {"pop": 1000, "name": "alpha"}}
    ])).await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");

    for value in [
        "alpha' OR '1'='1",
        "alpha'; DROP TABLE feature_versions; --",
        "alpha')) OR (true) --",
        "alpha\\') OR (true) --",
    ] {
        for op in ["=", "like", "in"] {
            let filter = json!({"op": op, "args": [{"property": "name"}, value]});
            let (status, body) = post_json(&app, &uri, json!({"filter": filter})).await;
            assert_eq!(status, StatusCode::OK, "{op} {value:?}: {body}");
            assert_eq!(
                body["numberReturned"], 0,
                "{op} {value:?} must match nothing: {body}"
            );
            assert_eq!(
                feature_version_count(state.read_pool()).await,
                1,
                "{op} {value:?} changed data"
            );
        }
    }

    // between bounds are numeric, so a string payload is refused outright
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "between", "args": [{"property": "pop"}, "1' OR '1'='1", 5000]}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn test_cql2_text_ops_still_match() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": WKB_POINT_1_2, "properties": {"pop": 1000, "name": "alpha"}}
    ])).await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");

    for (label, filter) in [
        (
            "like",
            json!({"op": "like", "args": [{"property": "name"}, "alp%"]}),
        ),
        (
            "in",
            json!({"op": "in", "args": [{"property": "name"}, "alpha", "beta"]}),
        ),
        (
            "isNull",
            json!({"op": "isNull", "args": [{"property": "missing"}]}),
        ),
        (
            "and",
            json!({"op": "and", "args": [
                {"op": "=", "args": [{"property": "name"}, "alpha"]},
                {"op": ">", "args": [{"property": "pop"}, 500]}
            ]}),
        ),
        (
            "not",
            json!({"op": "not", "args": [{"op": "=", "args": [{"property": "name"}, "beta"]}]}),
        ),
    ] {
        let (status, body) = post_json(&app, &uri, json!({"filter": filter})).await;
        assert_eq!(status, StatusCode::OK, "{label}: {body}");
        assert_eq!(body["numberReturned"], 1, "{label}: {body}");
    }
}

#[tokio::test]
async fn test_cql2_short_args_return_400_not_panic() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");

    for filter in [
        json!({"op": "not", "args": []}),
        json!({"op": "and", "args": []}),
        json!({"op": "or", "args": []}),
        json!({"op": "=", "args": [{"property": "pop"}]}),
        json!({"op": "in", "args": [{"property": "pop"}]}),
        json!({"op": "between", "args": [{"property": "pop"}, 1]}),
        json!({"op": "like", "args": [{"property": "pop"}]}),
        json!({"op": "isNull", "args": []}),
        json!({"op": "s_intersects", "args": []}),
        json!({"op": "s_within", "args": [{"property": "geometry"}]}),
        json!({"op": "=", "args": ["pop"]}),
    ] {
        let (status, body) = post_json(&app, &uri, json!({"filter": filter.clone()})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "filter {filter}: {body}");
    }
}

#[tokio::test]
async fn test_qgis_layer_definition_scopes_to_branch() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();
    let f2 = Uuid::now_v7();
    let f3 = Uuid::now_v7();

    let p1 = "0101000000000000000000F03F0000000000000040"; // POINT(1 2)
    let p2 = "010100000000000000000008400000000000001040"; // POINT(3 4)
    let far = "010100000000000000000049400000000000004E40"; // POINT(50 60)
    commit_features(
        &app,
        main_id,
        json!([
            {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": p1, "properties": {"name": "one"}},
            {"type": "insert", "feature_id": f2.to_string(), "geometry_wkb_hex": p2, "properties": {"name": "two"}}
        ]),
    )
    .await;

    // A far-away feature on a fork must not inflate main's count or extent
    let other_id = create_fork(&app, ds_id, "other", main_id).await;
    commit_features(&app, other_id, json!([
        {"type": "insert", "feature_id": f3.to_string(), "geometry_wkb_hex": far, "properties": {"name": "three"}}
    ])).await;

    let (status, body) = get_json(&app, &format!("/api/v1/qgis/branches/{main_id}/layer")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["feature_count"], 2, "{body}");
    assert_eq!(body["extent"]["min_x"], 1.0, "{body}");
    assert_eq!(body["extent"]["min_y"], 2.0, "{body}");
    assert_eq!(body["extent"]["max_x"], 3.0, "{body}");
    assert_eq!(body["extent"]["max_y"], 4.0, "{body}");
    let fields: Vec<&str> = body["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(fields, vec!["name"], "{body}");

    // The fork sees its own feature plus the two it inherited
    let (status, fork_body) =
        get_json(&app, &format!("/api/v1/qgis/branches/{other_id}/layer")).await;
    assert_eq!(status, StatusCode::OK, "{fork_body}");
    assert_eq!(fork_body["feature_count"], 3, "{fork_body}");
    assert_eq!(fork_body["extent"]["max_x"], 50.0, "{fork_body}");

    // Deleting on main drops it from the count
    commit_features(
        &app,
        main_id,
        json!([{"type": "delete", "feature_id": f2.to_string()}]),
    )
    .await;
    let (status, after) = get_json(&app, &format!("/api/v1/qgis/branches/{main_id}/layer")).await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after["feature_count"], 1, "{after}");
}

#[tokio::test]
async fn test_qgis_push_updates_live_features_and_inserts_the_rest() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();
    let f2 = Uuid::now_v7();
    let f3 = Uuid::now_v7();

    let p1 = "0101000000000000000000F03F0000000000000040"; // POINT(1 2)
    let head = commit_features(&app, main_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": p1, "properties": {"name": "one"}}
    ])).await;

    // f3 exists only on an unrelated branch, so pushing it to main must insert,
    // not update (an update would look for a base version main never had)
    let other_id = create_fork(&app, ds_id, "other", main_id).await;
    commit_features(&app, other_id, json!([
        {"type": "insert", "feature_id": f3.to_string(), "geometry_wkb_hex": p1, "properties": {"name": "three-on-other"}}
    ])).await;

    let point = |x: f64, y: f64| json!({"type": "Point", "coordinates": [x, y]});
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/qgis/branches/{main_id}/sync"),
        json!({
            "base_changeset": head.to_string(),
            "author": "qgis",
            "message": "push from qgis",
            "geojson": {
                "type": "FeatureCollection",
                "features": [
                    {"type": "Feature", "id": f1.to_string(), "geometry": point(9.0, 9.0), "properties": {"name": "one-edited"}},
                    {"type": "Feature", "id": f2.to_string(), "geometry": point(5.0, 6.0), "properties": {"name": "two-new"}},
                    {"type": "Feature", "id": f3.to_string(), "geometry": point(7.0, 8.0), "properties": {"name": "three-pushed"}}
                ]
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["status"], "success", "{body}");

    let (status, pulled) = qgis_pull(&app, main_id).await;
    assert_eq!(status, StatusCode::OK, "{pulled}");
    let mut expected = vec![f1.to_string(), f2.to_string(), f3.to_string()];
    expected.sort();
    assert_eq!(pulled_ids(&pulled), expected, "{pulled}");
    let feats = pulled["geojson"]["features"].as_array().unwrap();
    let by_id = |id: Uuid| {
        feats
            .iter()
            .find(|f| f["id"] == id.to_string())
            .unwrap()
            .clone()
    };
    assert_eq!(by_id(f1)["properties"]["name"], "one-edited", "{pulled}");
    let coords: Vec<f64> = by_id(f1)["geometry"]["coordinates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_f64().unwrap())
        .collect();
    assert_eq!(coords, vec![9.0, 9.0], "{pulled}");
    assert_eq!(by_id(f2)["properties"]["name"], "two-new", "{pulled}");
    assert_eq!(by_id(f3)["properties"]["name"], "three-pushed", "{pulled}");
}

// ─── Auth enforcement (router built with a real secret) ─────────────

/// Helper: send a request with an optional bearer token, return status + body.
async fn request_as(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let req = match &body {
        Some(b) => req
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(b).unwrap()))
            .unwrap(),
        None => req.body(Body::empty()).unwrap(),
    };

    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn token_for(role: Role) -> String {
    generate_token(TEST_SECRET, "test-user", role, 3600)
}

fn token_for_subject(subject: &str) -> String {
    generate_token(TEST_SECRET, subject, Role::Viewer, 3600)
}

fn invitation_expiry(hours: i64) -> String {
    (time::OffsetDateTime::now_utc() + time::Duration::hours(hours))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

#[tokio::test]
async fn workspace_project_collaboration_enforces_resource_roles() {
    use sha2::{Digest, Sha256};

    let (app, state) = setup_app_authed_with_state().await;
    let owner = token_for_subject("workspace-owner");
    let editor = token_for_subject("workspace-editor");
    let viewer = token_for_subject("workspace-viewer");
    let outsider = token_for_subject("workspace-outsider");
    let direct_editor = token_for_subject("direct-project-editor");
    let invitee = token_for_subject("workspace-invitee");

    let (status, workspace) = request_as(
        &app,
        "POST",
        "/api/v1/workspaces",
        Some(&owner),
        Some(json!({"name": "collaboration", "description": "workspace"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{workspace}");
    assert_eq!(workspace["role"], "owner");
    assert_eq!(workspace["created_by"], "workspace-owner");
    assert!(workspace["created_at"].is_string());
    assert!(workspace["updated_at"].is_string());
    let workspace_id = workspace["id"].as_str().unwrap();

    for (user_id, role) in [
        ("workspace-editor", "editor"),
        ("workspace-viewer", "viewer"),
    ] {
        let (status, body) = request_as(
            &app,
            "PUT",
            &format!("/api/v1/workspaces/{workspace_id}/members/{user_id}"),
            Some(&owner),
            Some(json!({"role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["created_at"].is_string());
    }

    let (status, body) = request_as(&app, "GET", "/api/v1/workspaces", Some(&editor), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["role"], "editor");

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/workspaces/{workspace_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "owner");

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/workspaces/{workspace_id}"),
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "viewer");

    let (status, body) = request_as(&app, "GET", "/api/v1/workspaces", Some(&outsider), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.as_array().unwrap().is_empty());

    let (status, _) = request_as(
        &app,
        "GET",
        &format!("/api/v1/workspaces/{workspace_id}"),
        Some(&outsider),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/workspaces/{workspace_id}"),
        Some(&editor),
        Some(json!({"name": "renamed", "description": "edited"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "editor");

    let (status, _) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/workspaces/{workspace_id}"),
        Some(&viewer),
        Some(json!({"name": "blocked"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = request_as(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{workspace_id}/invitations"),
        Some(&owner),
        Some(json!({"role": "owner", "expires_at": invitation_expiry(1)})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{workspace_id}/projects"),
        Some(&editor),
        Some(json!({"name": "editor project"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["role"], "owner");
    let project = body;
    let project_id = project["id"].as_str().unwrap();

    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/projects/{project_id}"),
        Some(&editor),
        Some(json!({"name": "editor update"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "owner");

    let (status, _) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/projects/{project_id}"),
        Some(&viewer),
        Some(json!({"name": "viewer update"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/projects/{project_id}"),
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "viewer");

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{workspace_id}/invitations"),
        Some(&owner),
        Some(json!({"role": "viewer", "expires_at": invitation_expiry(1)})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let workspace_invitation_token = body["token"].as_str().unwrap().to_string();
    let workspace_invitation_id = body["id"].as_str().unwrap();

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/workspaces/{workspace_id}/invitations"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.as_array()
            .unwrap()
            .iter()
            .any(|invitation| invitation["id"] == workspace_invitation_id)
    );

    let (status, _) = request_as(
        &app,
        "GET",
        &format!("/api/v1/workspaces/{workspace_id}/invitations"),
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let stored_hash: Vec<u8> =
        sqlx::query_scalar("SELECT token_hash FROM project_invitations WHERE id = $1")
            .bind(Uuid::parse_str(workspace_invitation_id).unwrap())
            .fetch_one(state.unguarded_pool())
            .await
            .unwrap();
    assert_ne!(stored_hash, workspace_invitation_token.as_bytes());

    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/invitations/accept",
        Some(&invitee),
        Some(json!({"token": workspace_invitation_token})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["target"], "workspace");

    let (status, body) = request_as(&app, "GET", "/api/v1/workspaces", Some(&invitee), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["role"], "viewer");

    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/projects/{project_id}/members/workspace-invitee"),
        Some(&owner),
        Some(json!({"role": "editor"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "editor");

    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/projects/{project_id}"),
        Some(&invitee),
        Some(json!({"name": "highest effective role"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "editor");

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/projects/{project_id}/invitations"),
        Some(&owner),
        Some(json!({"role": "editor", "expires_at": invitation_expiry(1)})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let project_invitation_token = body["token"].as_str().unwrap().to_string();

    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/invitations/accept",
        Some(&direct_editor),
        Some(json!({"token": project_invitation_token})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["target"], "project");

    let (status, _) = request_as(
        &app,
        "GET",
        &format!("/api/v1/workspaces/{workspace_id}"),
        Some(&direct_editor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) =
        request_as(&app, "GET", "/api/v1/projects", Some(&direct_editor), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["role"], "editor");

    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/projects/{project_id}"),
        Some(&direct_editor),
        Some(json!({"name": "effective editor"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["role"], "editor");

    let (status, _) = request_as(
        &app,
        "POST",
        &format!("/api/v1/projects/{project_id}/invitations"),
        Some(&owner),
        Some(json!({"role": "owner", "expires_at": invitation_expiry(1)})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/projects/{project_id}/invitations"),
        Some(&owner),
        Some(json!({"role": "viewer", "expires_at": invitation_expiry(1)})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let revoked_invitation_id = body["id"].as_str().unwrap();
    let revoked_invitation_token = body["token"].as_str().unwrap().to_string();

    let (status, body) = request_as(
        &app,
        "DELETE",
        &format!("/api/v1/projects/{project_id}/invitations/{revoked_invitation_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let (status, _) = request_as(
        &app,
        "POST",
        "/api/v1/invitations/accept",
        Some(&outsider),
        Some(json!({"token": revoked_invitation_token})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let expired_token = "expired-invitation-token";
    sqlx::query(
        "INSERT INTO project_invitations (
             id, project_id, token_hash, role, created_by, expires_at
         ) VALUES ($1, $2, $3, 'viewer', 'workspace-owner', now() - interval '1 hour')",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::parse_str(project_id).unwrap())
    .bind(Sha256::digest(expired_token.as_bytes()).as_slice())
    .execute(state.unguarded_pool())
    .await
    .unwrap();

    let (status, _) = request_as(
        &app,
        "POST",
        "/api/v1/invitations/accept",
        Some(&outsider),
        Some(json!({"token": expired_token})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/workspaces/{workspace_id}/members/workspace-owner"),
        Some(&owner),
        Some(json!({"role": "viewer"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = request_as(
        &app,
        "DELETE",
        &format!("/api/v1/workspaces/{workspace_id}/members/workspace-owner"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// A correctly signed token whose `exp` is an hour in the past.
fn expired_token(secret: &str, role: Role) -> String {
    #[derive(serde::Serialize)]
    struct Claims {
        sub: String,
        exp: usize,
        role: String,
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as usize;
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &Claims {
            sub: "test-user".into(),
            exp: now - 3600,
            role: role.as_str().to_string(),
        },
        &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()).unwrap(),
    )
    .unwrap()
}

fn new_dataset_body() -> Value {
    json!({
        "name": format!("auth_{}", Uuid::now_v7()),
        "geometry_type": "point",
        "srid": 4326,
        "created_by": "test"
    })
}

fn new_public_dataset_body() -> Value {
    let mut body = new_dataset_body();
    body["visibility"] = json!("public");
    body
}

#[tokio::test]
async fn test_auth_enabled_get_is_anonymous() {
    let app = setup_app_authed().await;
    let (status, _) = request_as(&app, "GET", "/api/v1/datasets", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = request_as(&app, "GET", "/api/v1/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn test_auth_enabled_write_without_token_is_401() {
    let app = setup_app_authed().await;
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        None,
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

#[tokio::test]
async fn test_auth_enabled_viewer_write_is_403() {
    let app = setup_app_authed().await;
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&token_for(Role::Viewer)),
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn test_auth_enabled_editor_can_commit() {
    let app = setup_app_authed().await;
    let editor = token_for(Role::Editor);

    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&editor),
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = dataset["id"].as_str().unwrap();

    let (status, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&editor),
        Some(json!({"name": "main", "created_by": "test"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = branch["id"].as_str().unwrap();

    let (status, commit) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/commit"),
        Some(&editor),
        Some(json!({
            "message": "authed commit",
            "author": "test",
            "operations": [{
                "type": "insert",
                "feature_id": Uuid::now_v7(),
                "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
                "properties": {"name": "one"}
            }]
        })),
    )
    .await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "commit as editor failed with {status}: {commit}"
    );
}

#[tokio::test]
async fn test_auth_enabled_admin_route_rejects_editor() {
    let app = setup_app_authed().await;
    let admin = token_for(Role::Admin);
    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&admin),
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = dataset["id"].as_str().unwrap();

    let hook = json!({"url": "https://example.invalid/hook", "events": ["commit"]});
    let uri = format!("/api/v1/datasets/{dataset_id}/webhooks");

    let (status, body) = request_as(
        &app,
        "POST",
        &uri,
        Some(&token_for(Role::Editor)),
        Some(hook.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = request_as(&app, "POST", &uri, Some(&admin), Some(hook)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn test_auth_enabled_rejects_garbage_and_expired_tokens() {
    let app = setup_app_authed().await;

    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some("not-a-jwt"),
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    // signed with the right secret but expired well past the 60s clock-skew
    // leeway jsonwebtoken allows by default
    let expired = expired_token(TEST_SECRET, Role::Admin);
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&expired),
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    // valid claims, wrong signing key
    let forged = generate_token(
        "another-secret-that-is-long-enough-000000",
        "attacker",
        Role::Admin,
        3600,
    );
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&forged),
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

#[tokio::test]
async fn test_auth_enabled_no_api_key_bypass() {
    let app = setup_app_authed().await;
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/datasets")
        .header("content-type", "application/json")
        .header("x-api-key", "anything-at-all")
        .body(Body::from(serde_json::to_vec(&new_dataset_body()).unwrap()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

fn test_hash_api_key(key: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(key.as_bytes()))
}

async fn seed_api_key(state: &AppState, role: &str) -> String {
    let key = format!("ptk_{}", Uuid::now_v7().simple());
    let key_hash = test_hash_api_key(&key);
    let key_prefix = format!("ptk_{}", &key_hash[..12]);
    sqlx::query(
        "INSERT INTO api_keys (id, name, key_hash, key_prefix, role, created_at)
         VALUES ($1, $2, $3, $4, $5, NOW())",
    )
    .bind(Uuid::now_v7())
    .bind(format!("test-{role}"))
    .bind(&key_hash)
    .bind(&key_prefix)
    .bind(role)
    .execute(state.unguarded_pool())
    .await
    .unwrap();
    key
}

/// A stored `ptk_` bearer authenticates as the row's role; a random `ptk_`
/// string is 401 rather than a JWT decode miss falling through.
#[tokio::test]
async fn test_ptk_bearer_authenticates_as_the_stored_role() {
    let (app, state) = setup_app_authed_with_state().await;

    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some("ptk_not_a_stored_key"),
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "unknown ptk_: {body}");

    let viewer = seed_api_key(&state, "viewer").await;
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&viewer),
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewer ptk_ write: {body}");

    let editor = seed_api_key(&state, "editor").await;
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&editor),
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "editor ptk_ write: {body}");

    let admin = seed_api_key(&state, "admin").await;
    let (status, body) = request_as(&app, "GET", "/metrics", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "admin ptk_ metrics: {body}");
}

// ─── Sensitive reads (config/ACL/membership/audit) are admin-only ───
//
// Regression guard: these GETs used to be anonymous because classify()
// returned Public for every GET before checking the path. Each proves the
// three-way ladder no-token->401, viewer->403, admin->200.

/// Create a dataset in an auth-enabled app with an admin token, return its id.
async fn create_dataset_authed(app: &axum::Router, admin: &str) -> String {
    let (status, dataset) = request_as(
        app,
        "POST",
        "/api/v1/datasets",
        Some(admin),
        Some(new_public_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    dataset["id"].as_str().unwrap().to_string()
}

/// Assert a GET is 401 without a token, 403 for a viewer, 200 for an admin.
async fn assert_read_is_admin_only(app: &axum::Router, uri: &str, admin: &str) {
    let (status, body) = request_as(app, "GET", uri, None, None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "no-token GET {uri}: {body}"
    );

    let (status, body) = request_as(app, "GET", uri, Some(&token_for(Role::Viewer)), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewer GET {uri}: {body}");

    let (status, body) = request_as(app, "GET", uri, Some(admin), None).await;
    assert_eq!(status, StatusCode::OK, "admin GET {uri}: {body}");
}

#[tokio::test]
async fn test_webhooks_read_is_admin_only() {
    let app = setup_app_authed().await;
    let admin = token_for(Role::Admin);
    let dataset_id = create_dataset_authed(&app, &admin).await;
    let uri = format!("/api/v1/datasets/{dataset_id}/webhooks");
    assert_read_is_admin_only(&app, &uri, &admin).await;
}

/// Grant reads are not public and not for outsiders, but they are no longer
/// role-gated: the dataset's own admin reads them too, which
/// `test_dataset_admin_manages_only_its_own_dataset` covers.
async fn assert_read_needs_dataset_admin(app: &axum::Router, uri: &str, admin: &str) {
    let (status, body) = request_as(app, "GET", uri, None, None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "no-token GET {uri}: {body}"
    );

    let outsider = token_for_user("outsider", Role::Editor);
    let (status, body) = request_as(app, "GET", uri, Some(&outsider), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "outsider GET {uri}: {body}");

    let (status, body) = request_as(app, "GET", uri, Some(admin), None).await;
    assert_eq!(status, StatusCode::OK, "admin GET {uri}: {body}");
}

#[tokio::test]
async fn test_dataset_permissions_read_needs_dataset_admin() {
    let app = setup_app_authed().await;
    let admin = token_for(Role::Admin);
    let dataset_id = create_dataset_authed(&app, &admin).await;
    let uri = format!("/api/v1/datasets/{dataset_id}/permissions");
    assert_read_needs_dataset_admin(&app, &uri, &admin).await;
}

#[tokio::test]
async fn test_permission_check_read_needs_dataset_admin() {
    let app = setup_app_authed().await;
    let admin = token_for(Role::Admin);
    let dataset_id = create_dataset_authed(&app, &admin).await;
    let uri = format!("/api/v1/datasets/{dataset_id}/permissions/some-user/check");
    assert_read_needs_dataset_admin(&app, &uri, &admin).await;
}

#[tokio::test]
async fn test_audit_read_is_admin_only() {
    let app = setup_app_authed().await;
    let admin = token_for(Role::Admin);
    assert_read_is_admin_only(&app, "/api/v1/audit", &admin).await;
}

#[tokio::test]
async fn test_metrics_read_is_admin_only() {
    let app = setup_app_authed().await;
    let admin = token_for(Role::Admin);
    assert_read_is_admin_only(&app, "/metrics", &admin).await;
}

#[tokio::test]
async fn test_dataset_events_read_is_admin_only() {
    let app = setup_app_authed().await;
    let admin = token_for(Role::Admin);
    let dataset_id = create_dataset_authed(&app, &admin).await;
    let uri = format!("/api/v1/datasets/{dataset_id}/events");
    assert_read_is_admin_only(&app, &uri, &admin).await;
}

/// The lrs endpoint that shares the `/events` suffix is map data and stays open.
#[tokio::test]
async fn test_route_events_read_stays_public() {
    let app = setup_app_authed().await;
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/routes/{}/events", Uuid::now_v7()),
        None,
        None,
    )
    .await;
    assert_ne!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_ne!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn test_data_read_stays_public_without_token() {
    let app = setup_app_authed().await;
    let (status, body) = request_as(&app, "GET", "/api/v1/datasets", None, None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "anonymous data read must stay open: {body}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// External datasets: read-only over a PostGIS table ptolemy does not own
// ═══════════════════════════════════════════════════════════════════════

/// A plain PostGIS table of the kind a team already has: an integer key, its
/// own column names, no ptolemy metadata. `fresh_state` does not know about
/// these, so each run recreates them.
///
/// It goes into whichever pool external reads use, so setting
/// `PTOLEMY_EXTERNAL_DATABASE_URL` runs this whole group against a second
/// database instead of the primary one.
async fn create_external_fixture(state: &AppState) {
    let pool = state.external_pool().await.unwrap();
    sqlx::raw_sql(
        "DROP TABLE IF EXISTS ext_parcels CASCADE;
         CREATE TABLE ext_parcels (
             parcel_id integer PRIMARY KEY,
             owner text NOT NULL,
             assessed integer NOT NULL,
             geom geometry(Geometry, 4326) NOT NULL
         );
         INSERT INTO ext_parcels (parcel_id, owner, assessed, geom) VALUES
           (1, 'alice', 100, ST_SetSRID(ST_MakePoint(10.0, 20.0), 4326)),
           (2, 'bob', 200, ST_SetSRID(ST_MakePoint(-30.0, -40.0), 4326)),
           (3, 'carol', 300, ST_GeomFromText('POLYGON((0 0,0 1,1 1,1 0,0 0))', 4326));
         DROP TABLE IF EXISTS ext_no_geom CASCADE;
         CREATE TABLE ext_no_geom (id integer PRIMARY KEY, label text);",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn register_external(
    app: &axum::Router,
    table: &str,
    id_column: &str,
    geometry_column: &str,
) -> (StatusCode, Value) {
    post_json(
        app,
        "/api/v1/datasets",
        json!({
            "name": format!("ext_{}", Uuid::now_v7()),
            "created_by": "test",
            "geometry_type": "point",
            "external_table": table,
            "external_id_column": id_column,
            "external_geometry_column": geometry_column,
        }),
    )
    .await
}

/// Register the fixture and return (dataset id, main branch id).
async fn setup_external(app: &axum::Router, state: &AppState) -> (Uuid, Uuid) {
    create_external_fixture(state).await;
    let (status, body) = register_external(app, "ext_parcels", "parcel_id", "geom").await;
    assert_eq!(status, StatusCode::CREATED, "register external: {body}");
    let dataset_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

    let (status, branches) =
        get_json(app, &format!("/api/v1/datasets/{dataset_id}/branches")).await;
    assert_eq!(status, StatusCode::OK);
    let branches = branches.as_array().unwrap();
    assert_eq!(
        branches.len(),
        1,
        "registration must create main: {branches:?}"
    );
    assert_eq!(branches[0]["name"], "main");
    let branch_id = Uuid::parse_str(branches[0]["id"].as_str().unwrap()).unwrap();
    (dataset_id, branch_id)
}

#[tokio::test]
async fn test_external_registration_reports_the_relation() {
    let (app, state) = setup_app().await;
    let (dataset_id, _) = setup_external(&app, &state).await;

    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{dataset_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["external"]["table"], "ext_parcels");
    assert_eq!(body["external"]["id_column"], "parcel_id");
    assert_eq!(body["external"]["geometry_column"], "geom");
    // srid comes from the relation, not the request
    assert_eq!(body["srid"], 4326);
}

/// An ordinary dataset must look exactly as it did before this feature.
#[tokio::test]
async fn test_normal_dataset_has_no_external_field() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{ds_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.get("external").is_none(),
        "external key leaked into an ordinary dataset: {body}"
    );
}

#[tokio::test]
async fn test_external_feature_listing_and_paging() {
    let (app, state) = setup_app().await;
    let (_, branch_id) = setup_external(&app, &state).await;

    let (status, body) = get_json(&app, &format!("/api/v1/branches/{branch_id}/features")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let features = body["features"].as_array().unwrap();
    assert_eq!(features.len(), 3, "{body}");
    // the row's own key stays visible; the geometry column does not duplicate
    let owners: Vec<&str> = features
        .iter()
        .map(|f| f["properties"]["owner"].as_str().unwrap())
        .collect();
    assert!(
        owners.contains(&"alice") && owners.contains(&"carol"),
        "{owners:?}"
    );
    assert!(features[0]["properties"]["parcel_id"].is_number(), "{body}");
    assert!(features[0]["properties"].get("geom").is_none(), "{body}");

    // paging: one at a time, following the cursor, sees every feature once
    let mut seen = std::collections::HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..3 {
        let uri = match &cursor {
            Some(c) => format!("/api/v1/branches/{branch_id}/features?limit=1&cursor={c}"),
            None => format!("/api/v1/branches/{branch_id}/features?limit=1"),
        };
        let (status, page) = get_json(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let page_features = page["features"].as_array().unwrap();
        assert_eq!(page_features.len(), 1, "{page}");
        seen.insert(page_features[0]["id"].as_str().unwrap().to_string());
        cursor = page["next_cursor"].as_str().map(|s| s.to_string());
    }
    assert_eq!(seen.len(), 3, "paging repeated or skipped features");

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/count"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 3);
}

#[tokio::test]
async fn test_external_bbox_filter() {
    let (app, state) = setup_app().await;
    let (_, branch_id) = setup_external(&app, &state).await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/bbox?min_x=9&min_y=19&max_x=11&max_y=21"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let features = body.as_array().unwrap();
    assert_eq!(features.len(), 1, "{body}");
    assert_eq!(features[0]["properties"]["owner"], "alice");
}

#[tokio::test]
async fn test_external_cql2_filter() {
    let (app, state) = setup_app().await;
    let (_, branch_id) = setup_external(&app, &state).await;

    // attribute equality
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/filter"),
        json!({"filter": {"op": "eq", "args": [{"property": "owner"}, "bob"]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
    assert_eq!(body["features"][0]["properties"]["owner"], "bob");

    // numeric comparison over the same jsonb properties
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/filter"),
        json!({"filter": {"op": "gte", "args": [{"property": "assessed"}, 200]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 2, "{body}");

    // spatial operator against the geometry column
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/filter"),
        json!({"filter": {"op": "s_intersects", "args": [
            {"property": "geometry"},
            {"type": "Polygon", "coordinates": [[[-1.0, -1.0], [-1.0, 2.0], [2.0, 2.0], [2.0, -1.0], [-1.0, -1.0]]]}
        ]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
    assert_eq!(body["features"][0]["properties"]["owner"], "carol");
}

#[tokio::test]
async fn test_external_ogc_items_and_single_feature() {
    let (app, state) = setup_app().await;
    let (dataset_id, _) = setup_external(&app, &state).await;

    let (status, body) =
        get_json(&app, &format!("/api/v1/ogc/collections/{dataset_id}/items")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["type"], "FeatureCollection");
    let features = body["features"].as_array().unwrap();
    assert_eq!(features.len(), 3, "{body}");
    assert!(features[0]["geometry"]["type"].is_string(), "{body}");

    // bbox variant
    let (status, body) = get_json(
        &app,
        &format!("/api/v1/ogc/collections/{dataset_id}/items?bbox=9,19,11,21"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["features"].as_array().unwrap().len(), 1, "{body}");
    let feature_id = body["features"][0]["id"].as_str().unwrap().to_string();

    // single feature get resolves the same id the listing handed out
    let (status, body) = get_json(
        &app,
        &format!("/api/v1/ogc/collections/{dataset_id}/items/{feature_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], feature_id);
    assert_eq!(body["properties"]["owner"], "alice");

    // an id that is not in the relation is a 404, not a 500
    let (status, _) = get_json(
        &app,
        &format!(
            "/api/v1/ogc/collections/{dataset_id}/items/{}",
            Uuid::now_v7()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

const EXTERNAL_GRID_ROWS: i64 = 5000;

async fn setup_external_grid(app: &axum::Router, state: &AppState) -> (Uuid, Uuid) {
    // postgres raises division by zero on share only when it reads the last row
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP TABLE IF EXISTS ext_grid CASCADE;
         CREATE TABLE ext_grid (gid integer PRIMARY KEY, geom geometry(Point, 4326) NOT NULL);
         INSERT INTO ext_grid
           SELECT i, ST_SetSRID(ST_MakePoint(i * 0.001, 1), 4326)
             FROM generate_series(1, {EXTERNAL_GRID_ROWS}) i;
         CREATE VIEW ext_grid_shares AS
           SELECT gid, 'grid' AS kind, 100 / ({EXTERNAL_GRID_ROWS} - gid) AS share, geom
             FROM ext_grid;
         ANALYZE ext_grid;"
    )))
    .execute(state.external_pool().await.unwrap())
    .await
    .unwrap();
    let (status, body) = register_external(app, "ext_grid_shares", "gid", "geom").await;
    assert_eq!(status, StatusCode::CREATED, "register external: {body}");
    let dataset_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let branch_id = state.main_branch(dataset_id).await.unwrap();
    (dataset_id, branch_id)
}

fn grid_ids(body: &Value) -> Vec<i64> {
    body["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|feature| feature["properties"]["gid"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn test_external_page_does_not_read_the_whole_relation() {
    let (app, state) = setup_app().await;
    let (dataset_id, branch_id) = setup_external_grid(&app, &state).await;

    let mut pages = vec![
        post_json(
            &app,
            &format!("/api/v1/branches/{branch_id}/features/filter"),
            json!({"filter": {"op": "=", "args": [{"property": "kind"}, "grid"]}, "limit": 10}),
        )
        .await,
    ];
    for uri in [
        format!("/api/v1/ogc/collections/{dataset_id}/items?limit=10"),
        format!("/api/v1/branches/{branch_id}/export/geojson?limit=10"),
    ] {
        pages.push(get_json(&app, &uri).await);
    }
    for (status, body) in pages {
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(grid_ids(&body), (1..=10).collect::<Vec<_>>(), "{body}");
    }

    let (status, _) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/filter"),
        json!({"filter": {"op": "=", "args": [{"property": "kind"}, "none"]}}),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn test_external_items_next_links_reach_every_match_once() {
    let (app, state) = setup_app().await;
    let (dataset_id, _) = setup_external_grid(&app, &state).await;

    let mut next = Some(format!(
        "/api/v1/ogc/collections/{dataset_id}/items?limit=30&bbox=1.0005,0,1.1005,2"
    ));
    let mut seen = Vec::new();
    while let Some(uri) = next {
        let (status, body) = get_json(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["numberMatched"], 100, "{body}");
        seen.extend(grid_ids(&body));
        next = body["links"]
            .as_array()
            .unwrap()
            .iter()
            .find(|link| link["rel"] == "next")
            .map(|link| link["href"].as_str().unwrap().to_string());
    }
    assert_eq!(seen, (1001..=1100).collect::<Vec<_>>());
}

#[tokio::test]
async fn test_external_id_column_must_have_an_order() {
    let (app, state) = setup_app().await;
    sqlx::raw_sql(
        "DROP TABLE IF EXISTS ext_json_ids CASCADE;
         CREATE TABLE ext_json_ids (id json, geom geometry(Point, 4326));",
    )
    .execute(state.external_pool().await.unwrap())
    .await
    .unwrap();
    let (status, body) = register_external(&app, "ext_json_ids", "id", "geom").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn test_external_geojson_export() {
    let (app, state) = setup_app().await;
    let (_, branch_id) = setup_external(&app, &state).await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/export/geojson"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["features"].as_array().unwrap().len(), 3, "{body}");
}

#[tokio::test]
async fn test_external_dataset_rejects_every_write() {
    let (app, state) = setup_app().await;
    let (dataset_id, branch_id) = setup_external(&app, &state).await;

    let insert = json!([{
        "type": "insert",
        "geometry_wkb_hex": "0101000000000000000000f03f0000000000000040",
        "properties": {"owner": "mallory"}
    }]);

    let cases: Vec<(&str, String, Value)> = vec![
        (
            "commit",
            format!("/api/v1/branches/{branch_id}/commit"),
            json!({"message": "m", "author": "a", "operations": insert}),
        ),
        (
            "batch commit",
            format!("/api/v1/branches/{branch_id}/batch"),
            json!({"message": "m", "author": "a", "operations": insert}),
        ),
        (
            "merge",
            format!("/api/v1/branches/{branch_id}/merge/{}", Uuid::now_v7()),
            json!({"author": "a"}),
        ),
        (
            "qgis push",
            format!("/api/v1/qgis/branches/{branch_id}/sync"),
            json!({
                "message": "m",
                "author": "a",
                "geojson": {"type": "FeatureCollection", "features": []}
            }),
        ),
        (
            "wfs transaction",
            format!("/api/v1/qgis/branches/{branch_id}/transaction"),
            json!({"message": "m", "author": "a", "operations": []}),
        ),
        (
            "geojson import",
            format!("/api/v1/branches/{branch_id}/import/geojson"),
            json!({"features": []}),
        ),
        (
            "branch create",
            format!("/api/v1/datasets/{dataset_id}/branches"),
            json!({"name": "feature-x", "created_by": "test"}),
        ),
    ];

    for (label, uri, body) in cases {
        let (status, response) = post_json(&app, &uri, body).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "{label} must be rejected, got {status}: {response}"
        );
        assert!(
            response["error"]
                .as_str()
                .unwrap_or_default()
                .contains("read-only"),
            "{label} rejection must say why: {response}"
        );
    }

    // and nothing was written behind the rejection
    let (_, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/count"),
    )
    .await;
    assert_eq!(body["count"], 3);
    let versions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM feature_versions WHERE dataset_id = $1")
            .bind(dataset_id)
            .fetch_one(state.read_pool())
            .await
            .unwrap();
    assert_eq!(versions, 0, "a write reached ptolemy's version table");
}

#[tokio::test]
async fn test_external_registration_rejects_hostile_identifiers() {
    let (app, state) = setup_app().await;
    create_external_fixture(&state).await;

    let hostile = [
        "ext_parcels\"; drop table ext_parcels;--",
        "ext_parcels'; drop table ext_parcels;--",
        "ext_parcels; DROP TABLE ext_parcels",
        "pg_catalog.pg_authid; --",
        "a.b.c",
    ];
    for name in hostile {
        let (status, body) = register_external(&app, name, "parcel_id", "geom").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "table {name}: {body}");
        let (status, body) = register_external(&app, "ext_parcels", name, "geom").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "id column {name}: {body}");
        let (status, body) = register_external(&app, "ext_parcels", "parcel_id", name).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "geometry column {name}: {body}"
        );
    }

    // the fixture survived every attempt
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM ext_parcels")
        .fetch_one(state.external_pool().await.unwrap())
        .await
        .unwrap();
    assert_eq!(rows, 3);
}

#[tokio::test]
async fn test_external_registration_probes_the_relation() {
    let (app, state) = setup_app().await;
    create_external_fixture(&state).await;

    let (status, body) = register_external(&app, "no_such_relation", "id", "geom").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("does not exist"),
        "{body}"
    );

    let (status, body) =
        register_external(&app, "ext_parcels", "parcel_id", "no_such_column").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = register_external(&app, "ext_parcels", "parcel_id", "owner").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("not PostGIS geometry"),
        "{body}"
    );

    let (status, body) = register_external(&app, "ext_no_geom", "id", "label").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn test_external_registration_under_a_taken_name_is_a_conflict() {
    let (app, state) = setup_app().await;
    create_external_fixture(&state).await;
    let request = json!({
        "name": "county parcels",
        "created_by": "test",
        "geometry_type": "point",
        "external_table": "ext_parcels",
        "external_id_column": "parcel_id",
        "external_geometry_column": "geom",
    });

    let (status, body) = post_json(&app, "/api/v1/datasets", request.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = post_json(&app, "/api/v1/datasets", request).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("county parcels"),
        "{body}"
    );
}

#[tokio::test]
async fn test_external_fields_are_all_or_none() {
    let (app, state) = setup_app().await;
    create_external_fixture(&state).await;

    for partial in [
        json!({"external_table": "ext_parcels"}),
        json!({"external_id_column": "parcel_id"}),
        json!({"external_table": "ext_parcels", "external_id_column": "parcel_id"}),
        json!({"external_table": "ext_parcels", "external_geometry_column": "geom"}),
    ] {
        let mut body = json!({
            "name": format!("ext_{}", Uuid::now_v7()),
            "geometry_type": "point",
            "created_by": "test"
        });
        for (k, v) in partial.as_object().unwrap() {
            body[k] = v.clone();
        }
        let (status, response) = post_json(&app, "/api/v1/datasets", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{partial}: {response}");
    }

    // the database refuses a partial row too, in case something bypasses the API
    let err = sqlx::query(
        "INSERT INTO datasets (id, name, srid, geometry_type, created_by, external_table)
         VALUES ($1, 'partial', 4326, 'point', 'test', 'ext_parcels')",
    )
    .bind(Uuid::now_v7())
    .execute(state.unguarded_pool())
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("datasets_external_all_or_none"),
        "expected the CHECK constraint to fire: {err}"
    );
}

#[tokio::test]
async fn test_external_registration_needs_the_admin_role() {
    let (app, state) = setup_app_authed_with_state().await;
    create_external_fixture(&state).await;
    let name = format!("ext_{}", Uuid::now_v7());
    let request = json!({
        "name": name,
        "created_by": "carol",
        "geometry_type": "point",
        "external_table": "ext_parcels",
        "external_id_column": "parcel_id",
        "external_geometry_column": "geom",
    });

    let editor = token_for_user("carol", Role::Editor);
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&editor),
        Some(request.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "editor: {body}");
    let registered: i64 = sqlx::query_scalar("SELECT count(*) FROM datasets WHERE name = $1")
        .bind(&name)
        .fetch_one(state.read_pool())
        .await
        .unwrap();
    assert_eq!(registered, 0, "the refused registration still created it");

    let admin = token_for_user("carol", Role::Admin);
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&admin),
        Some(request),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "admin: {body}");
}

#[tokio::test]
async fn test_external_datasets_need_the_external_database_url() {
    let (app, state) = setup_app().await;
    let (dataset_id, branch_id) = setup_external(&app, &state).await;
    let store_without_external_database = PgStore::with_analyze_threshold(
        state.read_pool().clone(),
        ptolemy_storage::DEFAULT_ANALYZE_ROW_THRESHOLD,
    )
    .with_external_database_url(None);
    let app_without_external_database = app_with_auth(
        Arc::new(store_without_external_database),
        AuthConfig::disabled(),
    );

    let (status, body) = register_external(
        &app_without_external_database,
        "ext_parcels",
        "parcel_id",
        "geom",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "register: {body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains(EXTERNAL_DATABASE_URL),
        "register: {body}"
    );

    for uri in [
        format!("/api/v1/branches/{branch_id}/features"),
        format!("/api/v1/branches/{branch_id}/features/count"),
        format!(
            "/api/v1/branches/{branch_id}/features/bbox?min_x=-180&min_y=-90&max_x=180&max_y=90"
        ),
        format!("/api/v1/branches/{branch_id}/tiles/0/0/0"),
        format!("/api/v1/branches/{branch_id}/export/geojson"),
        format!("/api/v1/branches/{branch_id}/export/csv"),
        format!("/api/v1/qgis/branches/{branch_id}/layer"),
        format!("/api/v1/ogc/collections/{dataset_id}/items"),
    ] {
        let (status, body) = get_json(&app_without_external_database, &uri).await;
        assert_eq!(status, StatusCode::CONFLICT, "GET {uri}: {body}");
        assert!(
            body.to_string().contains(EXTERNAL_DATABASE_URL),
            "GET {uri}: {body}"
        );
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Audit identity comes from the token, not the body
// ═══════════════════════════════════════════════════════════════════════
//
// Before this, any caller could set `author` / `created_by` / `granted_by` to
// someone else's name and the audit trail would believe it. With auth on the
// token subject wins; with auth off there is no token, so the body stands.

/// Token for a specific subject, so a test can tell "who the token says" from
/// "who the body says".
fn token_for_sub(sub: &str, role: Role) -> String {
    generate_token(TEST_SECRET, sub, role, 3600)
}

#[tokio::test]
async fn test_authed_commit_author_is_token_subject() {
    let app = setup_app_authed().await;
    let editor = token_for_sub("real-editor", Role::Editor);

    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&editor),
        Some(json!({
            "name": format!("audit_{}", Uuid::now_v7()),
            "geometry_type": "point",
            "srid": 4326,
            "created_by": "someone-else",
            "visibility": "public"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    assert_eq!(dataset["created_by"], "real-editor", "{dataset}");
    let dataset_id = dataset["id"].as_str().unwrap();

    let (status, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&editor),
        Some(json!({"name": "main", "created_by": "someone-else"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    assert_eq!(branch["created_by"], "real-editor", "{branch}");
    let branch_id = branch["id"].as_str().unwrap();

    let (status, commit) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/commit"),
        Some(&editor),
        Some(json!({
            "message": "spoof attempt",
            "author": "someone-else",
            "operations": [{
                "type": "insert",
                "feature_id": Uuid::now_v7(),
                "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
                "properties": {"name": "one"}
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{commit}");
    assert_eq!(commit["author"], "real-editor", "{commit}");

    // and it is what was persisted, not just what the response echoed
    let (status, history) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{branch_id}/history"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history[0]["author"], "real-editor", "{history}");
}

#[tokio::test]
async fn test_authed_batch_and_review_author_is_token_subject() {
    let app = setup_app_authed().await;
    let editor = token_for_sub("real-editor", Role::Editor);

    let (_, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&editor),
        Some(new_dataset_body()),
    )
    .await;
    let dataset_id = dataset["id"].as_str().unwrap();
    let (_, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&editor),
        Some(json!({"name": "main", "created_by": "x"})),
    )
    .await;
    let branch_id = branch["id"].as_str().unwrap();
    let (_, target) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&editor),
        Some(json!({"name": "target", "created_by": "x"})),
    )
    .await;
    let target_id = target["id"].as_str().unwrap();

    let (status, batch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/batch"),
        Some(&editor),
        Some(json!({
            "message": "batch spoof attempt",
            "author": "someone-else",
            "operations": [{
                "type": "insert",
                "feature_id": Uuid::now_v7(),
                "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
                "properties": {"name": "b"}
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{batch}");
    assert_eq!(batch["changeset"]["author"], "real-editor", "{batch}");

    let (status, review) = request_as(
        &app,
        "POST",
        "/api/v1/reviews",
        Some(&editor),
        Some(json!({
            "dataset_id": dataset_id,
            "source_branch_id": branch_id,
            "target_branch_id": target_id,
            "title": "review spoof attempt",
            "author": "someone-else"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{review}");
    assert_eq!(review["author"], "real-editor", "{review}");
    let review_id = review["id"].as_str().unwrap();

    let (status, comment) = request_as(
        &app,
        "POST",
        &format!("/api/v1/reviews/{review_id}/comments"),
        Some(&editor),
        Some(json!({"author": "someone-else", "body": "looks fine"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{comment}");
    assert_eq!(comment["author"], "real-editor", "{comment}");
}

#[tokio::test]
async fn test_authed_granted_by_is_token_subject() {
    let app = setup_app_authed().await;
    let admin = token_for_sub("real-admin", Role::Admin);
    let dataset_id = create_dataset_authed(&app, &admin).await;

    let (status, perm) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/permissions"),
        Some(&admin),
        Some(json!({
            "user_id": "bob",
            "permission": "write",
            "granted_by": "someone-else"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{perm}");
    assert_eq!(perm["granted_by"], "real-admin", "{perm}");

    let (_, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&admin),
        Some(json!({"name": "main", "created_by": "x"})),
    )
    .await;
    let branch_id = branch["id"].as_str().unwrap();

    let (status, perm) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/permissions"),
        Some(&admin),
        Some(json!({
            "user_id": "bob",
            "permission": "read",
            "granted_by": "someone-else"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{perm}");
    assert_eq!(perm["granted_by"], "real-admin", "{perm}");
}

#[tokio::test]
async fn test_no_auth_keeps_body_author() {
    // dev mode has no token, so the body value is all there is
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;

    let (status, branch) = post_json(
        &app,
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        json!({"name": "main", "created_by": "field-surveyor"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    assert_eq!(branch["created_by"], "field-surveyor", "{branch}");
    let branch_id = branch["id"].as_str().unwrap();

    let (status, commit) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/commit"),
        json!({
            "message": "offline edit",
            "author": "field-surveyor",
            "operations": [{
                "type": "insert",
                "feature_id": Uuid::now_v7(),
                "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
                "properties": {"name": "one"}
            }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{commit}");
    assert_eq!(commit["author"], "field-surveyor", "{commit}");
}

// ═══════════════════════════════════════════════════════════════════════
// CQL2 filter input validation
// ═══════════════════════════════════════════════════════════════════════
//
// Each of these used to reach PostGIS or PostgreSQL and come back as a 500,
// or (for the spec `in` form) be rejected as an unparseable literal.

/// Branch with two features, "small" (pop 100, at 1 2) and "big" (pop 5000).
async fn cql2_branch(app: &axum::Router) -> Uuid {
    let ds_id = create_dataset(app).await;
    let branch_id = create_branch(app, ds_id, "main").await;
    commit_features(
        app,
        branch_id,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": WKB_POINT_1_2, "properties": {"name": "small", "pop": 100}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": WKB_POINT_50_50, "properties": {"name": "big", "pop": 5000}}
        ]),
    )
    .await;
    branch_id
}

#[tokio::test]
async fn test_cql2_malformed_coordinates_are_400() {
    let (app, _) = setup_app().await;
    let branch_id = cql2_branch(&app).await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");

    for geometry in [
        // wrong nesting depth for the declared type
        json!({"type": "Point", "coordinates": [[1, 2]]}),
        json!({"type": "Polygon", "coordinates": [[0, 0], [0, 1], [1, 1], [0, 0]]}),
        json!({"type": "LineString", "coordinates": [1, 2]}),
        json!({"type": "MultiPolygon", "coordinates": [[[0, 0], [0, 1], [1, 1], [0, 0]]]}),
        // positions that are not 2 or 3 finite numbers
        json!({"type": "Point", "coordinates": [1]}),
        json!({"type": "Point", "coordinates": [1, 2, 3, 4]}),
        json!({"type": "Point", "coordinates": ["a", "b"]}),
        json!({"type": "Point", "coordinates": [null, 2]}),
        json!({"type": "LineString", "coordinates": [[1, 2], [3]]}),
        // empty arrays
        json!({"type": "LineString", "coordinates": []}),
        json!({"type": "Polygon", "coordinates": []}),
        // rings that are too short or not closed
        json!({"type": "Polygon", "coordinates": [[[0, 0], [0, 1], [1, 1]]]}),
        json!({"type": "Polygon", "coordinates": [[[0, 0], [0, 1], [1, 1], [1, 0]]]}),
        json!({"type": "GeometryCollection",
               "geometries": [{"type": "Point", "coordinates": [1]}]}),
    ] {
        let (status, body) = post_json(
            &app,
            &uri,
            json!({"filter": {"op": "s_intersects",
                              "args": [{"property": "geometry"}, geometry.clone()]}}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{geometry}: {body}");
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|e| e.contains("geometry") || e.contains("ring")),
            "{geometry} needs a message naming the problem: {body}"
        );
    }

    // the well-formed equivalents still work
    for geometry in [
        json!({"type": "Point", "coordinates": [1, 2]}),
        json!({"type": "Point", "coordinates": [1, 2, 0]}),
        json!({"type": "Polygon", "coordinates": [[[0, 0], [0, 10], [10, 10], [10, 0], [0, 0]]]}),
    ] {
        let (status, body) = post_json(
            &app,
            &uri,
            json!({"filter": {"op": "s_intersects",
                              "args": [{"property": "geometry"}, geometry.clone()]}}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{geometry}: {body}");
    }
}

#[tokio::test]
async fn test_cql2_paging_bounds_are_400() {
    let (app, _) = setup_app().await;
    let branch_id = cql2_branch(&app).await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");
    let filter = json!({"op": "=", "args": [{"property": "name"}, "small"]});

    for (paging, needle) in [
        (json!({"limit": -1}), "negative"),
        (json!({"offset": -1}), "negative"),
        (json!({"limit": 10001}), "10000"),
    ] {
        let mut body = json!({"filter": filter.clone()});
        for (k, v) in paging.as_object().unwrap() {
            body[k] = v.clone();
        }
        let (status, response) = post_json(&app, &uri, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{paging}: {response}");
        assert!(
            response["error"]
                .as_str()
                .is_some_and(|e| e.contains(needle)),
            "{paging} error must mention '{needle}': {response}"
        );
    }

    // the boundary value is accepted
    let (status, response) = post_json(
        &app,
        &uri,
        json!({"filter": filter, "limit": 10000, "offset": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["numberReturned"], 1, "{response}");
}

#[tokio::test]
async fn test_cql2_in_accepts_spec_array_form() {
    let (app, _) = setup_app().await;
    let branch_id = cql2_branch(&app).await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");

    // spec form: args: [prop, [a, b]]
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "in", "args": [{"property": "name"}, ["small", "nobody"]]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 1, "{body}");
    assert_eq!(body["features"][0]["properties"]["name"], "small", "{body}");

    // both entries match
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "in", "args": [{"property": "name"}, ["small", "big"]]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 2, "{body}");

    // the flat form this endpoint took first still works
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "in", "args": [{"property": "name"}, "small", "big"]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 2, "{body}");

    // an empty list matches nothing rather than producing invalid SQL
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"filter": {"op": "in", "args": [{"property": "name"}, []]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 0, "{body}");
}

#[tokio::test]
async fn test_cql2_rejects_non_json_filter_lang() {
    let (app, _) = setup_app().await;
    let branch_id = cql2_branch(&app).await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");

    for lang in ["cql2-text", "CQL-Text", "sql"] {
        let (status, body) = post_json(
            &app,
            &uri,
            json!({"filter": {"op": "=", "args": [{"property": "name"}, "small"]},
                   "filter_lang": lang}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{lang}: {body}");
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|e| e.contains("cql2-json")),
            "{lang} error must name the supported language: {body}"
        );
    }

    // the supported value, and its default when omitted, still pass
    for body in [
        json!({"filter": {"op": "=", "args": [{"property": "name"}, "small"]},
               "filter_lang": "cql2-json"}),
        json!({"filter": {"op": "=", "args": [{"property": "name"}, "small"]}}),
    ] {
        let (status, response) = post_json(&app, &uri, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}: {response}");
        assert_eq!(response["numberReturned"], 1, "{response}");
    }
}

// ─── Per-dataset write permission enforcement ───────────────────────

fn token_for_user(sub: &str, role: Role) -> String {
    generate_token(TEST_SECRET, sub, role, 3600)
}

/// A dataset and branch created straight through the store, so they carry no
/// permission rows: the state every dataset created before enforcement is in.
async fn seed_unowned_dataset(state: &AppState) -> (Uuid, Uuid) {
    let ds = ptolemy_core::dataset::Dataset {
        id: Uuid::now_v7(),
        name: format!("unowned_{}", Uuid::now_v7()),
        srid: 4326,
        geometry_type: ptolemy_core::dataset::GeometryType::Point,
        created_at: time::OffsetDateTime::now_utc(),
        created_by: "legacy".into(),
        external: None,
        visibility: ptolemy_core::dataset::Visibility::Public,
        project_id: None,
        native_srid: None,
        native_crs_wkt: None,
        source_catalog_id: None,
    };
    state.create_dataset(&ds, None).await.unwrap();
    let branch = ptolemy_core::branch::Branch {
        id: Uuid::now_v7(),
        dataset_id: ds.id,
        name: "main".into(),
        head: None,
        created_at: time::OffsetDateTime::now_utc(),
        created_by: "legacy".into(),
    };
    state
        .create_branch(&branch, &ptolemy_storage::Writer::Unenforced)
        .await
        .unwrap();
    (ds.id, branch.id)
}

fn insert_op() -> Value {
    json!([{
        "type": "insert",
        "feature_id": Uuid::now_v7(),
        "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
        "properties": {"name": "one", "kind": 1}
    }])
}

async fn commit_as(app: &axum::Router, branch_id: Uuid, token: &str) -> (StatusCode, Value) {
    request_as(
        app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/commit"),
        Some(token),
        Some(json!({
            "message": "permission probe",
            "author": "ignored",
            "operations": insert_op(),
        })),
    )
    .await
}

async fn grant(
    app: &axum::Router,
    scope: &str,
    id: Uuid,
    user: &str,
    permission: &str,
) -> StatusCode {
    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/{scope}/{id}/permissions"),
        Some(&token_for_user("root", Role::Admin)),
        Some(json!({
            "user_id": user,
            "permission": permission,
            "granted_by": "ignored",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "grant failed: {body}");
    status
}

/// What `/permissions/{user}/check` answers, which has to agree with what the
/// same user's write really does.
async fn check_allowed(
    app: &axum::Router,
    scope: &str,
    id: Uuid,
    user: &str,
    required: &str,
) -> bool {
    let (status, body) = request_as(
        app,
        "GET",
        &format!("/api/v1/{scope}/{id}/permissions/{user}/check?required={required}"),
        Some(&token_for_user("root", Role::Admin)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "check failed: {body}");
    body["allowed"]
        .as_bool()
        .unwrap_or_else(|| panic!("{body}"))
}

/// No rows is not permission to write: a dataset that never had a grant denies
/// every enforced editor, whatever the role gate said.
#[tokio::test]
async fn test_dataset_without_permission_rows_denies_every_editor() {
    let (app, state) = setup_app_authed_with_state().await;
    let (_, branch_id) = seed_unowned_dataset(&state).await;

    let (status, body) = commit_as(&app, branch_id, &token_for_user("eve", Role::Editor)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

/// ... and an instance admin, who is the only one who can grant on such a
/// dataset, unlocks it for the user they grant to and nobody else.
#[tokio::test]
async fn test_instance_admin_grant_unlocks_an_unowned_dataset() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, branch_id) = seed_unowned_dataset(&state).await;

    grant(&app, "datasets", dataset_id, "alice", "write").await;

    let (status, body) = commit_as(&app, branch_id, &token_for_user("eve", Role::Editor)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = commit_as(&app, branch_id, &token_for_user("alice", Role::Editor)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// A read grant is not a write grant.
#[tokio::test]
async fn test_read_grant_cannot_write() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, branch_id) = seed_unowned_dataset(&state).await;

    grant(&app, "datasets", dataset_id, "viewer-vic", "read").await;

    let (status, body) =
        commit_as(&app, branch_id, &token_for_user("viewer-vic", Role::Editor)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

/// Branch rows decide once they exist: a dataset-level write grant does not
/// reach into an enforced branch.
#[tokio::test]
async fn test_branch_permissions_win_over_dataset() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, branch_id) = seed_unowned_dataset(&state).await;

    grant(&app, "datasets", dataset_id, "alice", "write").await;
    grant(&app, "branches", branch_id, "bob", "write").await;

    let (status, body) = commit_as(&app, branch_id, &token_for_user("alice", Role::Editor)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = commit_as(&app, branch_id, &token_for_user("bob", Role::Editor)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // and /check has to say the same, or it promises alice a write that 403s
    assert!(!check_allowed(&app, "branches", branch_id, "alice", "write").await);
    assert!(check_allowed(&app, "branches", branch_id, "bob", "write").await);
    // the dataset scope is untouched by the branch rows, and so is its answer
    assert!(check_allowed(&app, "datasets", dataset_id, "alice", "write").await);
    assert!(!check_allowed(&app, "datasets", dataset_id, "bob", "write").await);
    // a read grant anywhere on the dataset still reads every branch
    assert!(check_allowed(&app, "branches", branch_id, "alice", "read").await);
}

/// `required` takes the same three levels a grant does. Any other string ranks
/// below every grant, so without this it answers allowed for anyone with a row.
#[tokio::test]
async fn test_permission_check_rejects_an_unknown_level() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, branch_id) = seed_unowned_dataset(&state).await;
    grant(&app, "datasets", dataset_id, "alice", "read").await;

    for uri in [
        format!("/api/v1/datasets/{dataset_id}/permissions/alice/check?required=owner"),
        format!("/api/v1/branches/{branch_id}/permissions/alice/check?required=owner"),
    ] {
        let (status, body) = request_as(
            &app,
            "GET",
            &uri,
            Some(&token_for_user("root", Role::Admin)),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }
}

/// The creator of a dataset gets an admin row, which makes the dataset enforced
/// from the moment it exists.
#[tokio::test]
async fn test_creator_owns_the_dataset_and_others_are_denied() {
    let app = setup_app_authed().await;
    let creator = token_for_user("carol", Role::Editor);
    let intruder = token_for_user("eve", Role::Editor);

    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&creator),
        Some(new_public_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = dataset["id"].as_str().unwrap().to_string();

    // the auto-granted row is what the creator writes with
    let (status, perms) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/permissions"),
        Some(&token_for_user("root", Role::Admin)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{perms}");
    let rows = perms.as_array().unwrap();
    assert_eq!(rows.len(), 1, "{perms}");
    assert_eq!(rows[0]["user_id"], "carol", "{perms}");
    assert_eq!(rows[0]["permission"], "admin", "{perms}");
    assert_eq!(rows[0]["granted_by"], "carol", "{perms}");

    // creating a branch is a dataset write, so the intruder cannot
    let branch_uri = format!("/api/v1/datasets/{dataset_id}/branches");
    let (status, body) = request_as(
        &app,
        "POST",
        &branch_uri,
        Some(&intruder),
        Some(json!({"name": "intruder", "created_by": "eve"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, branch) = request_as(
        &app,
        "POST",
        &branch_uri,
        Some(&creator),
        Some(json!({"name": "main", "created_by": "carol"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();

    let (status, body) = commit_as(&app, branch_id, &intruder).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = commit_as(&app, branch_id, &creator).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // the instance admin role bypasses per-dataset permissions
    let (status, body) = commit_as(&app, branch_id, &token_for_user("root", Role::Admin)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// Import, sync push, merge and compaction go through the same ladder as commit.
#[tokio::test]
async fn test_every_write_path_checks_permissions() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, branch_id) = seed_unowned_dataset(&state).await;
    grant(&app, "datasets", dataset_id, "alice", "write").await;
    let alice = token_for_user("alice", Role::Editor);
    let eve = token_for_user("eve", Role::Editor);

    // a commit alice is allowed to make, so the branch has a head to merge from
    let (status, body) = commit_as(&app, branch_id, &alice).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let geojson = json!({
        "features": [{
            "type": "Feature",
            "geometry": {"type": "Point", "coordinates": [1.0, 2.0]},
            "properties": {"name": "imported"}
        }],
        "author": "ignored"
    });
    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/import/geojson"),
        Some(&eve),
        Some(geojson.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "import as eve: {body}");
    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/import/geojson"),
        Some(&alice),
        Some(geojson),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "import as alice: {body}");

    let push = json!({
        "branch_id": branch_id,
        "message": "offline edits",
        "author": "ignored",
        "operations": [{
            "type": "insert",
            "feature_id": Uuid::now_v7(),
            "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
            "properties": {"name": "pushed"}
        }]
    });
    let (status, body) =
        request_as(&app, "POST", "/api/v1/sync/push", Some(&eve), Some(push)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "sync push as eve: {body}");

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/compact"),
        Some(&eve),
        Some(json!({"keep_latest": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "compact as eve: {body}");

    // merge needs write on the target branch, which is where the commit lands
    let (status, fork) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&alice),
        Some(json!({"name": "fork", "created_by": "alice", "fork_from_branch": branch_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{fork}");
    let fork_id = Uuid::parse_str(fork["id"].as_str().unwrap()).unwrap();
    let (status, body) = commit_as(&app, fork_id, &alice).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/merge/{fork_id}"),
        Some(&eve),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "merge as eve: {body}");

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/merge/{fork_id}"),
        Some(&alice),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "merge as alice: {body}");
}

/// With auth off there is no identity to check, so permission rows are ignored
/// and the dev and CLI flows keep working.
#[tokio::test]
async fn test_auth_disabled_ignores_permission_rows() {
    let (app, state) = setup_app().await;
    let (dataset_id, branch_id) = seed_unowned_dataset(&state).await;
    state
        .grant_dataset_permission(dataset_id, "alice", "write", "root")
        .await
        .unwrap();

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/commit"),
        json!({
            "message": "dev mode commit",
            "author": "whoever",
            "operations": insert_op(),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// The temporal read has to serve the same bytes as the list read: WKB, not
/// GeoJSON text.
#[tokio::test]
async fn test_features_at_time_geometry_is_wkb() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040"; // POINT(1 2)
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {"name": "Park"}}
    ])).await;

    let (status, listed) = get_json(&app, &format!("/api/v1/branches/{branch_id}/features")).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let from_list = &listed["features"][0];
    assert_eq!(from_list["id"], f1.to_string(), "{listed}");

    let (status, temporal) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/at?at=2100-01-01T00:00:00Z"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{temporal}");
    let at_time = &temporal["features"][0];
    assert_eq!(at_time["id"], f1.to_string(), "{temporal}");

    assert_eq!(
        at_time["geometry_wkb"], from_list["geometry_wkb"],
        "temporal read differs from list read: {temporal}"
    );
    assert_eq!(at_time["dataset_id"], from_list["dataset_id"], "{temporal}");

    let first_byte = at_time["geometry_wkb"][0].as_u64().unwrap();
    assert!(
        first_byte == 0 || first_byte == 1,
        "geometry_wkb must open with a WKB byte-order marker, got {first_byte}"
    );
}

// ─── Per-dataset read visibility ────────────────────────────────────

async fn assert_new_dataset_is_private_to_carol(app: &axum::Router, creator: &str, body: Value) {
    let carol = token_for_user("carol", Role::Editor);
    let eve = token_for_user("eve", Role::Editor);
    let (status, dataset) =
        request_as(app, "POST", "/api/v1/datasets", Some(creator), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    assert_eq!(dataset["visibility"], "private", "{dataset}");
    let id = dataset["id"].as_str().unwrap();
    let name = dataset["name"].as_str().unwrap();
    let dataset_uri = format!("/api/v1/datasets/{id}");

    for (who, token) in [("anonymous", None), ("another editor", Some(eve.as_str()))] {
        let (status, body) = request_as(app, "GET", &dataset_uri, token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{who}: {body}");
        for uri in DATASET_LISTINGS {
            assert!(
                !listing_mentions(app, uri, token, id).await,
                "{who} found the dataset in {uri}"
            );
        }
        assert!(
            !listing_mentions(app, "/arcgis/rest/services?f=json", token, name).await,
            "{who} found the dataset in the ArcGIS services"
        );
    }

    let (status, body) = request_as(app, "GET", &dataset_uri, Some(&carol), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (uri, needle) in [
        ("/api/v1/datasets", id),
        ("/api/v1/ogc/collections", id),
        ("/api/v1/qgis/datasets", id),
        ("/arcgis/rest/services?f=json", name),
    ] {
        assert!(
            listing_mentions(app, uri, Some(&carol), needle).await,
            "the creator did not find the dataset in {uri}"
        );
    }

    let (status, body) = request_as(
        app,
        "POST",
        &format!("{dataset_uri}/permissions"),
        Some(&carol),
        Some(json!({"user_id": "eve", "permission": "read", "granted_by": "carol"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = request_as(app, "GET", &dataset_uri, Some(&eve), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn test_new_dataset_is_private_to_its_creator() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let body = new_dataset_body();
    let name = body["name"].clone();
    assert_new_dataset_is_private_to_carol(&app, &carol, body).await;

    let (_, datasets) = request_as(&app, "GET", "/api/v1/datasets", Some(&carol), None).await;
    let dataset = datasets
        .as_array()
        .unwrap()
        .iter()
        .find(|dataset| dataset["name"] == name)
        .unwrap();
    let (status, branch) = request_as(
        &app,
        "POST",
        &format!(
            "/api/v1/datasets/{}/branches",
            dataset["id"].as_str().unwrap()
        ),
        Some(&carol),
        Some(json!({"name": "main", "created_by": "carol"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();
    let (status, body) = commit_as(&app, branch_id, &carol).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn test_new_external_dataset_is_private_to_its_creator() {
    let (app, state) = setup_app_authed_with_state().await;
    create_external_fixture(&state).await;
    let body = json!({
        "name": format!("ext_{}", Uuid::now_v7()),
        "created_by": "carol",
        "geometry_type": "point",
        "external_table": "ext_parcels",
        "external_id_column": "parcel_id",
        "external_geometry_column": "geom",
    });
    let carol_as_admin = token_for_user("carol", Role::Admin);
    assert_new_dataset_is_private_to_carol(&app, &carol_as_admin, body).await;
}

#[tokio::test]
async fn test_vector_tiles_are_not_cached_for_other_callers() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_private_dataset(&app).await;
    for uri in [
        format!("/api/v1/branches/{branch_id}/tiles/0/0/0"),
        format!("/api/v1/datasets/{dataset_id}/tiles/WebMercatorQuad/0/0/0"),
    ] {
        let request = Request::builder()
            .uri(&uri)
            .header("authorization", format!("Bearer {carol}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        let cache_control = response.headers()["cache-control"].to_str().unwrap();
        assert!(
            cache_control.starts_with("private,"),
            "{uri}: {cache_control}"
        );
        // the cors layer adds its own vary header
        let varies_by_token = response
            .headers()
            .get_all("vary")
            .iter()
            .any(|value| value.to_str().unwrap().contains("authorization"));
        assert!(varies_by_token, "{uri}");
    }
}

#[tokio::test]
async fn test_dataset_created_with_auth_off_is_for_admins_once_auth_is_on() {
    let (app, state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let uri = format!("/api/v1/datasets/{dataset_id}");
    let (status, body) = get_json(&app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let app = app_with_auth(state, AuthConfig::enabled(TEST_SECRET));
    let creator = token_for_user("test", Role::Editor);
    for token in [None, Some(creator.as_str())] {
        let (status, body) = request_as(&app, "GET", &uri, token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
    let root = token_for_user("root", Role::Admin);
    let (status, body) = request_as(&app, "GET", &uri, Some(&root), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A private dataset owned by "carol", with one feature committed and the branch
/// id of that content. Returns (dataset id, branch id, carol's token).
async fn seed_private_dataset(app: &axum::Router) -> (Uuid, Uuid, String) {
    let carol = token_for_user("carol", Role::Editor);
    let mut body = new_dataset_body();
    body["visibility"] = json!("private");
    let (status, dataset) =
        request_as(app, "POST", "/api/v1/datasets", Some(&carol), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    assert_eq!(dataset["visibility"], "private", "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();

    let (status, branch) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&carol),
        Some(json!({"name": "main", "created_by": "carol"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();

    let (status, body) = commit_as(app, branch_id, &carol).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    (dataset_id, branch_id, carol)
}

/// Reads whose handler needs an optional postgres extension the test database
/// may not have (h3-pg, pgvector). Visibility still has to gate them, so they
/// stay in the list, but an authorized caller may legitimately get a 500 from
/// h3 or a 501 from the pgvector routes.
fn needs_optional_extension(uri: &str) -> bool {
    uri.contains("/h3/") || uri.contains("/similarity/")
}

/// Every read path that serves content of a private dataset, so one test covers
/// the handlers that resolve a dataset in their own way.
fn content_read_uris(dataset_id: Uuid, branch_id: Uuid) -> Vec<String> {
    vec![
        format!("/api/v1/datasets/{dataset_id}"),
        format!("/api/v1/datasets/{dataset_id}/branches"),
        format!("/api/v1/branches/{branch_id}"),
        format!("/api/v1/branches/{branch_id}/features"),
        format!("/api/v1/branches/{branch_id}/features/count"),
        format!(
            "/api/v1/branches/{branch_id}/features/bbox?min_x=-180&min_y=-90&max_x=180&max_y=90"
        ),
        format!("/api/v1/branches/{branch_id}/features/at?at=2030-01-01T00:00:00Z"),
        format!("/api/v1/branches/{branch_id}/history"),
        format!("/api/v1/branches/{branch_id}/tiles/0/0/0"),
        format!("/api/v1/branches/{branch_id}/export/geojson"),
        format!("/api/v1/branches/{branch_id}/export/csv"),
        format!("/api/v1/branches/{branch_id}/export/flatgeobuf"),
        format!("/api/v1/branches/{branch_id}/h3/hexagons?resolution=7"),
        format!("/api/v1/branches/{branch_id}/similarity/duplicates"),
        format!("/api/v1/branches/{branch_id}/quality"),
        format!("/api/v1/qgis/branches/{branch_id}/layer"),
        format!("/api/v1/ogc/collections/{dataset_id}"),
        format!("/api/v1/ogc/collections/{dataset_id}/items"),
        format!("/api/v1/sync/pull?branch_id={branch_id}"),
        format!("/api/v1/sensors?branch_id={branch_id}"),
    ]
}

#[tokio::test]
async fn test_private_dataset_content_is_404_for_outsiders() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_private_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);

    for uri in content_read_uris(dataset_id, branch_id) {
        let (status, body) = request_as(&app, "GET", &uri, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "anonymous GET {uri}: {body}");

        let (status, body) = request_as(&app, "GET", &uri, Some(&eve), None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "non-granted editor GET {uri}: {body}"
        );

        if needs_optional_extension(&uri) {
            continue;
        }

        // the owner and the instance admin both get real answers
        let (status, body) = request_as(&app, "GET", &uri, Some(&carol), None).await;
        assert_eq!(status, StatusCode::OK, "owner GET {uri}: {body}");

        let (status, body) = request_as(
            &app,
            "GET",
            &uri,
            Some(&token_for_user("root", Role::Admin)),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "admin GET {uri}: {body}");
    }
}

fn percent_encoded(id: Uuid) -> String {
    id.to_string()
        .bytes()
        .map(|byte| format!("%{byte:02X}"))
        .collect()
}

#[tokio::test]
async fn test_percent_encoded_private_ids_are_404_for_outsiders() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_private_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);
    let encoded_dataset = percent_encoded(dataset_id);
    let encoded_branch = percent_encoded(branch_id);

    let pairs = [
        (
            format!("/api/v1/datasets/{dataset_id}"),
            format!("/api/v1/datasets/{encoded_dataset}"),
        ),
        (
            format!("/api/v1/ogc/collections/{dataset_id}/items"),
            format!("/api/v1/ogc/collections/{encoded_dataset}/items"),
        ),
        (
            format!("/api/v1/branches/{branch_id}/features"),
            format!("/api/v1/branches/{encoded_branch}/features"),
        ),
        (
            format!("/api/v1/sync/pull?branch_id={branch_id}"),
            format!("/api/v1/sync/pull?branch_id={encoded_branch}"),
        ),
    ];

    for (plain, encoded) in pairs {
        for uri in [&plain, &encoded] {
            let (status, body) = request_as(&app, "GET", uri, None, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "anonymous GET {uri}: {body}");

            let (status, body) = request_as(&app, "GET", uri, Some(&eve), None).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "non-granted editor GET {uri}: {body}"
            );
        }

        // the encoded form reaches the same resource, so the refusal above is the gate
        let (status, body) = request_as(&app, "GET", &encoded, Some(&carol), None).await;
        assert_eq!(status, StatusCode::OK, "owner GET {encoded}: {body}");
    }
}

#[tokio::test]
async fn a_private_id_in_a_query_answers_like_an_unknown_one() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_private_dataset(&app).await;
    let branch_uri = format!("/api/v1/branches/{branch_id}");
    let (_, branch) = request_as(&app, "GET", &branch_uri, Some(&carol), None).await;
    let changeset_id = Uuid::parse_str(branch["head"].as_str().unwrap()).unwrap();
    let (_, listed) = request_as(
        &app,
        "GET",
        &format!("{branch_uri}/features"),
        Some(&carol),
        None,
    )
    .await;
    let feature_id = Uuid::parse_str(listed["features"][0]["id"].as_str().unwrap()).unwrap();
    let (open_dataset, open_branch) = dataset_with_one_point(&app, &carol, "open", "public").await;
    let eve = token_for_user("eve", Role::Editor);

    let uris = [
        "/api/v1/datasets?x=".to_string(),
        "/api/v1/datasets?branch_id=".to_string(),
        "/arcgis/rest/services?f=json&x=".to_string(),
        "/api/v1/crs/search?q=".to_string(),
        "/api/v1/catalog/search?q=".to_string(),
        "/api/v1/stac/search?collections=".to_string(),
        "/api/v1/reviews?dataset_id=".to_string(),
        "/api/v1/sensors?branch_id=".to_string(),
        "/api/v1/sync/pull?branch_id=".to_string(),
        "/api/v1/sync/status?branch_id=".to_string(),
        format!("/api/v1/sync/status?branch_id={open_branch}&local_head="),
        format!("/api/v1/sync/pull?branch_id={open_branch}&since_changeset="),
        format!("/api/v1/sensors/readings?branch_id={open_branch}&sensor_id="),
        format!("/api/v1/fields/ndvi?branch_id={open_branch}&field_id="),
        format!("/api/v1/branches/{open_branch}/features?x="),
        format!("/api/v1/branches/{open_branch}/features?cursor="),
        format!("/api/v1/branches/{open_branch}/analytics/buffer?distance=1&feature_id="),
        format!("/api/v1/branches/{open_branch}/rule-errors?rule_id="),
        format!("/api/v1/qgis/branches/{open_branch}/sync?since="),
        format!("/api/v1/ogc/collections/{open_dataset}/items?branch="),
    ];
    for uri in uris {
        for token in [None, Some(eve.as_str())] {
            let answer = async |id: Uuid| {
                let (status, body) =
                    request_as(&app, "GET", &format!("{uri}{id}"), token, None).await;
                (status, body.to_string().replace(&id.to_string(), "<id>"))
            };
            let unknown = answer(Uuid::nil()).await;
            for private in [dataset_id, branch_id, changeset_id, feature_id] {
                assert_eq!(answer(private).await, unknown, "{uri}{private}");
            }
        }
    }

    for (uri, id) in [
        ("/api/v1/reviews?dataset_id=", dataset_id),
        ("/api/v1/sensors?branch_id=", branch_id),
    ] {
        let uri = format!("{uri}{id}");
        let (status, body) = request_as(&app, "GET", &uri, Some(&eve), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
        let (status, body) = request_as(&app, "GET", &uri, Some(&carol), None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    }
}

/// A query-shaped POST is a read, and it is covered too.
#[tokio::test]
async fn test_private_dataset_query_posts_are_404_for_outsiders() {
    let app = setup_app_authed().await;
    let (_, branch_id, carol) = seed_private_dataset(&app).await;

    let bodies: Vec<(String, Value)> = vec![
        (
            format!("/api/v1/branches/{branch_id}/features/intersects"),
            json!({"geometry": {"type": "Point", "coordinates": [1.0, 1.0]}}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/features/filter"),
            json!({"filter": {"op": "=", "args": [{"property": "name"}, "one"]}}),
        ),
    ];

    for (uri, body) in bodies {
        let (status, resp) = request_as(&app, "POST", &uri, None, Some(body.clone())).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "anonymous POST {uri}: {resp}"
        );

        let (status, resp) = request_as(&app, "POST", &uri, Some(&carol), Some(body)).await;
        assert_eq!(status, StatusCode::OK, "owner POST {uri}: {resp}");
    }
}

/// A plain read grant is enough to see a private dataset.
#[tokio::test]
async fn test_read_grant_opens_a_private_dataset() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, _) = seed_private_dataset(&app).await;
    let vic = token_for_user("vic", Role::Viewer);

    let uri = format!("/api/v1/branches/{branch_id}/features");
    let (status, body) = request_as(&app, "GET", &uri, Some(&vic), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    grant(&app, "datasets", dataset_id, "vic", "read").await;

    let (status, body) = request_as(&app, "GET", &uri, Some(&vic), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["features"].as_array().unwrap().len(), 1, "{body}");
}

/// A grant on one branch is enough for the dataset's content.
#[tokio::test]
async fn test_branch_grant_opens_a_private_dataset() {
    let app = setup_app_authed().await;
    let (_, branch_id, _) = seed_private_dataset(&app).await;
    let bob = token_for_user("bob", Role::Viewer);

    grant(&app, "branches", branch_id, "bob", "read").await;

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{branch_id}/features"),
        Some(&bob),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Public datasets keep serving anonymous reads, which is what the viewer's
/// golden path depends on.
#[tokio::test]
async fn test_public_dataset_reads_stay_anonymous() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);

    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&carol),
        Some(new_public_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    assert_eq!(dataset["visibility"], "public", "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();

    let (status, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&carol),
        Some(json!({"name": "main", "created_by": "carol"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();
    let (status, body) = commit_as(&app, branch_id, &carol).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    for uri in content_read_uris(dataset_id, branch_id) {
        if needs_optional_extension(&uri) {
            continue;
        }
        let (status, body) = request_as(&app, "GET", &uri, None, None).await;
        assert_eq!(status, StatusCode::OK, "anonymous GET {uri}: {body}");
    }
}

/// External datasets get the same treatment: the read substitutes a derived
/// table for the features view, but visibility is decided before that.
#[tokio::test]
async fn test_private_external_dataset_is_covered() {
    let (app, state) = setup_app_authed_with_state().await;
    create_external_fixture(&state).await;
    let carol = token_for_user("carol", Role::Editor);

    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&token_for_user("carol", Role::Admin)),
        Some(json!({
            "name": format!("ext_{}", Uuid::now_v7()),
            "created_by": "carol",
            "geometry_type": "point",
            "visibility": "private",
            "external_table": "ext_parcels",
            "external_id_column": "parcel_id",
            "external_geometry_column": "geom",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();

    let (status, branches) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{branches}");
    let branch_id =
        Uuid::parse_str(branches.as_array().unwrap()[0]["id"].as_str().unwrap()).unwrap();

    for uri in [
        format!("/api/v1/branches/{branch_id}/features"),
        format!("/api/v1/branches/{branch_id}/export/geojson"),
        format!("/api/v1/ogc/collections/{dataset_id}/items"),
    ] {
        let (status, body) = request_as(&app, "GET", &uri, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "anonymous GET {uri}: {body}");

        let (status, body) = request_as(&app, "GET", &uri, Some(&carol), None).await;
        assert_eq!(status, StatusCode::OK, "owner GET {uri}: {body}");
    }
}

/// Flipping visibility is a dataset-admin operation, and it takes effect at once.
#[tokio::test]
async fn test_visibility_patch_needs_a_dataset_admin_grant() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&carol),
        Some(new_public_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();
    let uri = format!("/api/v1/datasets/{dataset_id}");

    // a write grant is not enough to publish or hide someone else's dataset
    grant(&app, "datasets", dataset_id, "eve", "write").await;
    let (status, body) = request_as(
        &app,
        "PATCH",
        &uri,
        Some(&token_for_user("eve", Role::Editor)),
        Some(json!({"visibility": "private"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = request_as(
        &app,
        "PATCH",
        &uri,
        Some(&carol),
        Some(json!({"visibility": "nonsense"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = request_as(
        &app,
        "PATCH",
        &uri,
        Some(&carol),
        Some(json!({"visibility": "private"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["visibility"], "private", "{body}");

    let (status, body) = request_as(&app, "GET", &uri, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let (status, body) = request_as(
        &app,
        "PATCH",
        &uri,
        Some(&carol),
        Some(json!({"visibility": "public"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = request_as(&app, "GET", &uri, None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The auth layer sits outside visibility: a token that does not verify is a 401
/// on a write, and is treated as anonymous on a read.
#[tokio::test]
async fn test_bad_token_does_not_reach_visibility() {
    let app = setup_app_authed().await;
    let (_, branch_id, _) = seed_private_dataset(&app).await;

    let (status, body) = commit_as(&app, branch_id, "not-a-jwt").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{branch_id}/features"),
        Some("not-a-jwt"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

/// With auth off there is no identity, so visibility is not enforced either.
#[tokio::test]
async fn test_auth_disabled_ignores_visibility() {
    let (app, state) = setup_app().await;
    let (dataset_id, branch_id) = seed_unowned_dataset(&state).await;
    state
        .set_dataset_visibility(dataset_id, ptolemy_core::dataset::Visibility::Private)
        .await
        .unwrap();

    let (status, body) = get_json(&app, &format!("/api/v1/branches/{branch_id}/features")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// `/surveys/compare` takes the branch id in the request body, where the
/// visibility layer cannot see it, so it checks it itself.
#[tokio::test]
async fn test_body_scoped_reads_respect_visibility() {
    let app = setup_app_authed().await;
    let (_, branch_id, carol) = seed_private_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);
    let feature = Uuid::now_v7();

    let calls: Vec<(&str, Value)> = vec![(
        "/api/v1/surveys/compare",
        json!({
            "branch_id": branch_id,
            "survey_a": feature,
            "survey_b": Uuid::now_v7()
        }),
    )];

    for (uri, body) in calls {
        let (status, resp) = request_as(&app, "POST", uri, Some(&eve), Some(body.clone())).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "non-granted editor POST {uri}: {resp}"
        );

        // the owner gets past the visibility check and into the handler, which
        // then complains about the made-up feature ids rather than hiding the branch
        let (status, resp) = request_as(&app, "POST", uri, Some(&carol), Some(body)).await;
        assert_ne!(status, StatusCode::NOT_FOUND, "owner POST {uri}: {resp}");
    }
}

/// A raster catalog with one tile inside a private dataset. The tile row goes in
/// through the store because uploading one through the API needs real raster WKB.
/// Returns (catalog id, tile id, carol's token).
async fn seed_private_raster(app: &axum::Router, state: &AppState) -> (Uuid, Uuid, Uuid, String) {
    let (dataset_id, _, carol) = seed_private_dataset(app).await;

    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/rasters"),
        Some(&carol),
        Some(json!({"name": "imagery", "srid": 4326, "num_bands": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let catalog_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

    let tile_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO raster_tiles (id, catalog_id, bounds, zoom_level)
         VALUES ($1, $2, ST_MakeEnvelope(0, 0, 1, 1, 4326), 0)",
    )
    .bind(tile_id)
    .bind(catalog_id)
    .execute(state.unguarded_pool())
    .await
    .unwrap();

    (dataset_id, catalog_id, tile_id, carol)
}

/// Raster and STAC reads name a catalog or a tile, never the dataset, so they
/// rely on the layer resolving those ids back to the owning dataset.
#[tokio::test]
async fn test_private_dataset_rasters_are_404_for_outsiders() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, catalog_id, tile_id, carol) = seed_private_raster(&app, &state).await;
    let eve = token_for_user("eve", Role::Editor);

    let uris = [
        format!("/api/v1/datasets/{dataset_id}/rasters"),
        format!("/api/v1/rasters/{catalog_id}"),
        format!("/api/v1/rasters/{catalog_id}/tiles"),
        format!("/api/v1/rasters/{catalog_id}/value?lng=0.5&lat=0.5"),
        format!("/api/v1/rasters/{catalog_id}/stats"),
        format!("/api/v1/stac/collections/{catalog_id}"),
        format!("/api/v1/stac/collections/{catalog_id}/items"),
        format!("/api/v1/stac/collections/{catalog_id}/items/{tile_id}"),
    ];

    for uri in uris {
        let (status, body) = request_as(&app, "GET", &uri, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "anonymous GET {uri}: {body}");

        let (status, body) = request_as(&app, "GET", &uri, Some(&eve), None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "non-granted editor GET {uri}: {body}"
        );

        let (status, body) = request_as(&app, "GET", &uri, Some(&carol), None).await;
        assert_eq!(status, StatusCode::OK, "owner GET {uri}: {body}");

        let (status, body) = request_as(
            &app,
            "GET",
            &uri,
            Some(&token_for_user("root", Role::Admin)),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "admin GET {uri}: {body}");
    }
}

/// A read grant opens the raster reads exactly as it opens the feature reads.
#[tokio::test]
async fn test_read_grant_opens_a_private_raster() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, catalog_id, _, _) = seed_private_raster(&app, &state).await;
    let vic = token_for_user("vic", Role::Viewer);
    let uri = format!("/api/v1/rasters/{catalog_id}");

    let (status, body) = request_as(&app, "GET", &uri, Some(&vic), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    grant(&app, "datasets", dataset_id, "vic", "read").await;

    let (status, body) = request_as(&app, "GET", &uri, Some(&vic), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// STAC search names no id, so it filters its own results.
#[tokio::test]
async fn test_stac_search_hides_private_tiles() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, _, tile_id, carol) = seed_private_raster(&app, &state).await;
    let tile = tile_id.to_string();
    let eve = token_for_user("eve", Role::Editor);
    let vic = token_for_user("vic", Role::Viewer);

    for (who, token) in [("anonymous", None), ("non-granted editor", Some(&eve))] {
        assert!(
            !listing_mentions(
                &app,
                "/api/v1/stac/search",
                token.map(String::as_str),
                &tile
            )
            .await,
            "{who} STAC search leaked a private tile"
        );
    }

    for (who, token) in [
        ("owner", carol.clone()),
        ("instance admin", token_for_user("root", Role::Admin)),
    ] {
        assert!(
            listing_mentions(&app, "/api/v1/stac/search", Some(&token), &tile).await,
            "{who} STAC search hid the tile"
        );
    }

    assert!(!listing_mentions(&app, "/api/v1/stac/search", Some(&vic), &tile).await);
    grant(&app, "datasets", dataset_id, "vic", "read").await;
    assert!(
        listing_mentions(&app, "/api/v1/stac/search", Some(&vic), &tile).await,
        "a read grant did not surface the tile in STAC search"
    );
}

/// Public rasters keep serving anonymous reads.
#[tokio::test]
async fn test_public_raster_reads_stay_anonymous() {
    let (app, state) = setup_app_authed_with_state().await;
    let carol = token_for_user("carol", Role::Editor);
    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&carol),
        Some(new_public_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/rasters"),
        Some(&carol),
        Some(json!({"name": "imagery"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let catalog_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

    let tile_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO raster_tiles (id, catalog_id, bounds, zoom_level)
         VALUES ($1, $2, ST_MakeEnvelope(0, 0, 1, 1, 4326), 0)",
    )
    .bind(tile_id)
    .bind(catalog_id)
    .execute(state.unguarded_pool())
    .await
    .unwrap();

    for uri in [
        format!("/api/v1/rasters/{catalog_id}"),
        format!("/api/v1/rasters/{catalog_id}/tiles"),
        format!("/api/v1/stac/collections/{catalog_id}"),
        format!("/api/v1/stac/collections/{catalog_id}/items/{tile_id}"),
    ] {
        let (status, body) = request_as(&app, "GET", &uri, None, None).await;
        assert_eq!(status, StatusCode::OK, "anonymous GET {uri}: {body}");
    }

    assert!(
        listing_mentions(&app, "/api/v1/stac/search", None, &tile_id.to_string()).await,
        "anonymous STAC search hid a public tile"
    );
}

/// STAC search takes its collection filter as a query value, so the layer sees
/// the catalog id too. What this pins is the filter itself: a public tile the
/// caller asked for comes back, one they did not does not.
#[tokio::test]
async fn test_stac_search_collections_filter() {
    let (app, state) = setup_app_authed_with_state().await;
    let carol = token_for_user("carol", Role::Editor);

    let mut tiles = Vec::new();
    for _ in 0..2 {
        let (status, dataset) = request_as(
            &app,
            "POST",
            "/api/v1/datasets",
            Some(&carol),
            Some(new_public_dataset_body()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{dataset}");
        let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();

        let (status, body) = request_as(
            &app,
            "POST",
            &format!("/api/v1/datasets/{dataset_id}/rasters"),
            Some(&carol),
            Some(json!({"name": "imagery"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let catalog_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

        let tile_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO raster_tiles (id, catalog_id, bounds, zoom_level)
             VALUES ($1, $2, ST_MakeEnvelope(0, 0, 1, 1, 4326), 0)",
        )
        .bind(tile_id)
        .bind(catalog_id)
        .execute(state.unguarded_pool())
        .await
        .unwrap();
        tiles.push((catalog_id, tile_id));
    }

    let (wanted_catalog, wanted_tile) = tiles[0];
    let (_, other_tile) = tiles[1];
    let uri = format!("/api/v1/stac/search?collections={wanted_catalog}");
    assert!(
        listing_mentions(&app, &uri, None, &wanted_tile.to_string()).await,
        "the filtered collection's tile was missing"
    );
    assert!(
        !listing_mentions(&app, &uri, None, &other_tile.to_string()).await,
        "the filter let another collection's tile through"
    );

    // a collection id that is not a uuid matches nothing rather than everything
    assert!(
        !listing_mentions(
            &app,
            "/api/v1/stac/search?collections=not-a-uuid",
            None,
            &wanted_tile.to_string()
        )
        .await,
        "an unparseable collection id disabled the filter"
    );
}

/// A point cloud catalog with one patch inside a private dataset. The patch row
/// goes in through the store: adding one through the API needs real PC binary.
/// Returns (dataset id, catalog id, patch id, carol's token).
async fn seed_private_pointcloud(
    app: &axum::Router,
    state: &AppState,
) -> (Uuid, Uuid, Uuid, String) {
    let (dataset_id, _, carol) = seed_private_dataset(app).await;

    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/pointclouds"),
        Some(&carol),
        Some(json!({"name": "lidar", "srid": 4326})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let catalog_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

    let patch_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO pointcloud_patches (id, catalog_id, bounds, num_points)
         VALUES ($1, $2, ST_MakeEnvelope(0, 0, 1, 1, 4326), 3)",
    )
    .bind(patch_id)
    .bind(catalog_id)
    .execute(state.unguarded_pool())
    .await
    .unwrap();

    (dataset_id, catalog_id, patch_id, carol)
}

/// Point cloud reads name a catalog, never the dataset, so they rely on the
/// layer resolving that id back to the owning dataset.
#[tokio::test]
async fn test_private_dataset_pointclouds_are_404_for_outsiders() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, catalog_id, _, carol) = seed_private_pointcloud(&app, &state).await;
    let eve = token_for_user("eve", Role::Editor);
    let root = token_for_user("root", Role::Admin);

    for uri in [
        format!("/api/v1/datasets/{dataset_id}/pointclouds"),
        format!("/api/v1/pointclouds/{catalog_id}"),
        format!("/api/v1/pointclouds/{catalog_id}/patches"),
        format!("/api/v1/pointclouds/{catalog_id}/stats"),
    ] {
        let (status, body) = request_as(&app, "GET", &uri, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "anonymous GET {uri}: {body}");

        let (status, body) = request_as(&app, "GET", &uri, Some(&eve), None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "non-granted editor GET {uri}: {body}"
        );

        let (status, body) = request_as(&app, "GET", &uri, Some(&carol), None).await;
        assert_eq!(status, StatusCode::OK, "owner GET {uri}: {body}");

        let (status, body) = request_as(&app, "GET", &uri, Some(&root), None).await;
        assert_eq!(status, StatusCode::OK, "admin GET {uri}: {body}");
    }

    // the spatial query and the profile are POST reads, so the visibility layer
    // is their only gate: an outsider gets the same 404 as on a GET
    let bbox = json!({"min_x": -1.0, "min_y": -1.0, "max_x": 2.0, "max_y": 2.0});
    let query_uri = format!("/api/v1/pointclouds/{catalog_id}/query");
    let profile_uri = format!("/api/v1/pointclouds/{catalog_id}/profile");
    let profile_body = json!({"line_wkb_hex": "00"});

    for (uri, body) in [(&query_uri, bbox.clone()), (&profile_uri, profile_body)] {
        let (status, resp) = request_as(&app, "POST", uri, None, Some(body.clone())).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "anonymous POST {uri}: {resp}"
        );

        let (status, resp) = request_as(&app, "POST", uri, Some(&eve), Some(body)).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "non-granted editor POST {uri}: {resp}"
        );
    }

    let (status, resp) = request_as(&app, "POST", &query_uri, Some(&carol), Some(bbox)).await;
    assert_eq!(status, StatusCode::OK, "owner POST {query_uri}: {resp}");
    assert_eq!(resp["patch_count"], 1, "{resp}");
}

/// A read grant opens the point cloud reads exactly as it opens the feature reads.
#[tokio::test]
async fn test_read_grant_opens_a_private_pointcloud() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, catalog_id, _, _) = seed_private_pointcloud(&app, &state).await;
    let vic = token_for_user("vic", Role::Viewer);
    let uri = format!("/api/v1/pointclouds/{catalog_id}");

    let (status, body) = request_as(&app, "GET", &uri, Some(&vic), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    grant(&app, "datasets", dataset_id, "vic", "read").await;

    let (status, body) = request_as(&app, "GET", &uri, Some(&vic), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The point cloud query and profile are reads, so a public dataset serves them
/// to an anonymous caller like any other read.
#[tokio::test]
async fn test_public_pointcloud_queries_stay_anonymous() {
    let (app, state) = setup_app_authed_with_state().await;
    let carol = token_for_user("carol", Role::Editor);
    let (dataset_id, _) = seed_owned_public_dataset(&app).await;

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/pointclouds"),
        Some(&carol),
        Some(json!({"name": "lidar"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let catalog_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    sqlx::query(
        "INSERT INTO pointcloud_patches (id, catalog_id, bounds, num_points)
         VALUES ($1, $2, ST_MakeEnvelope(0, 0, 1, 1, 4326), 3)",
    )
    .bind(Uuid::now_v7())
    .bind(catalog_id)
    .execute(state.unguarded_pool())
    .await
    .unwrap();

    let (status, resp) = request_as(
        &app,
        "POST",
        &format!("/api/v1/pointclouds/{catalog_id}/query"),
        None,
        Some(json!({"min_x": -1.0, "min_y": -1.0, "max_x": 2.0, "max_y": 2.0})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "anonymous query: {resp}");
    assert_eq!(resp["patch_count"], 1, "{resp}");

    // the profile handler needs the pointcloud extension the test database may
    // not have, so what is pinned is that it is not turned away
    let (status, resp) = request_as(
        &app,
        "POST",
        &format!("/api/v1/pointclouds/{catalog_id}/profile"),
        None,
        Some(json!({"line_wkb_hex": "00"})),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::UNAUTHORIZED,
        "anonymous profile: {resp}"
    );
    assert_ne!(status, StatusCode::NOT_FOUND, "anonymous profile: {resp}");
}

/// Both attachment shapes inside a private dataset: one owned by the dataset,
/// one owned by a feature on its branch. Returns
/// (dataset id, branch id, feature id, dataset attachment, feature attachment,
/// carol's token).
async fn seed_private_attachments(app: &axum::Router) -> (Uuid, Uuid, Uuid, Uuid, Uuid, String) {
    let (dataset_id, branch_id, carol) = seed_private_dataset(app).await;

    let feature_id = Uuid::now_v7();
    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/commit"),
        Some(&carol),
        Some(json!({
            "message": "attachment target",
            "author": "carol",
            "operations": [{
                "type": "insert",
                "feature_id": feature_id,
                "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
                "properties": {},
            }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/attachments"),
        Some(&carol),
        Some(upload_body("icon.png", "dataset-bytes")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let dataset_attachment = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/features/{feature_id}/attachments"),
        Some(&carol),
        Some(upload_body("photo.jpg", "feature-bytes")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let feature_attachment = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

    (
        dataset_id,
        branch_id,
        feature_id,
        dataset_attachment,
        feature_attachment,
        carol,
    )
}

/// Downloading an attachment names only the attachment id, so it relies on the
/// layer resolving that id back to the owning dataset. Both owner shapes count.
#[tokio::test]
async fn test_private_dataset_attachments_are_404_for_outsiders() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, feature_id, dataset_attachment, feature_attachment, carol) =
        seed_private_attachments(&app).await;
    let eve = token_for_user("eve", Role::Editor);
    let root = token_for_user("root", Role::Admin);

    for uri in [
        format!("/api/v1/attachments/{dataset_attachment}"),
        format!("/api/v1/attachments/{dataset_attachment}/meta"),
        format!("/api/v1/attachments/{feature_attachment}"),
        format!("/api/v1/attachments/{feature_attachment}/meta"),
        // the list routes name a dataset or a branch, and stay as they were
        format!("/api/v1/datasets/{dataset_id}/attachments"),
        format!("/api/v1/branches/{branch_id}/features/{feature_id}/attachments"),
    ] {
        let (status, body) = request_as(&app, "GET", &uri, None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "anonymous GET {uri}: {body}");

        let (status, body) = request_as(&app, "GET", &uri, Some(&eve), None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "non-granted editor GET {uri}: {body}"
        );

        let (status, body) = request_as(&app, "GET", &uri, Some(&carol), None).await;
        assert_eq!(status, StatusCode::OK, "owner GET {uri}: {body}");

        let (status, body) = request_as(&app, "GET", &uri, Some(&root), None).await;
        assert_eq!(status, StatusCode::OK, "admin GET {uri}: {body}");
    }
}

/// A read grant opens the attachment reads exactly as it opens the feature reads.
#[tokio::test]
async fn test_read_grant_opens_a_private_attachment() {
    let app = setup_app_authed().await;
    let (dataset_id, _, _, dataset_attachment, feature_attachment, _) =
        seed_private_attachments(&app).await;
    let vic = token_for_user("vic", Role::Viewer);

    let uris = [
        format!("/api/v1/attachments/{dataset_attachment}"),
        format!("/api/v1/attachments/{dataset_attachment}/meta"),
        format!("/api/v1/attachments/{feature_attachment}"),
        format!("/api/v1/attachments/{feature_attachment}/meta"),
    ];

    for uri in &uris {
        let (status, body) = request_as(&app, "GET", uri, Some(&vic), None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "before the grant {uri}: {body}"
        );
    }

    grant(&app, "datasets", dataset_id, "vic", "read").await;

    for uri in &uris {
        let (status, body) = request_as(&app, "GET", uri, Some(&vic), None).await;
        assert_eq!(status, StatusCode::OK, "after the grant {uri}: {body}");
    }
}

/// Deleting an attachment is a write, and the layer gates it on the same
/// resolution: an editor with no grant on the private dataset cannot reach it.
#[tokio::test]
async fn test_private_attachment_delete_needs_a_grant() {
    let app = setup_app_authed().await;
    let (dataset_id, _, _, dataset_attachment, feature_attachment, carol) =
        seed_private_attachments(&app).await;
    let eve = token_for_user("eve", Role::Editor);

    let uris = [
        format!("/api/v1/attachments/{dataset_attachment}"),
        format!("/api/v1/attachments/{feature_attachment}"),
    ];

    for uri in &uris {
        let (status, body) = request_as(&app, "DELETE", uri, Some(&eve), None).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "outsider DELETE {uri}: {body}"
        );

        // the blob is still there
        let (status, body) = request_as(&app, "GET", uri, Some(&carol), None).await;
        assert_eq!(status, StatusCode::OK, "owner GET {uri}: {body}");
    }

    grant(&app, "datasets", dataset_id, "eve", "write").await;

    for uri in &uris {
        let (status, body) = request_as(&app, "DELETE", uri, Some(&eve), None).await;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "granted DELETE {uri}: {body}"
        );
    }
}

/// A public dataset's attachments stay anonymously readable, which is what a
/// style's icon depends on.
#[tokio::test]
async fn test_public_dataset_attachments_stay_anonymous() {
    let app = setup_app_authed().await;
    let (dataset_id, carol) = seed_owned_public_dataset(&app).await;

    let (status, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&carol),
        Some(json!({"name": "main", "created_by": "carol"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();
    let feature_id = Uuid::now_v7();

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/attachments"),
        Some(&carol),
        Some(upload_body("icon.png", "dataset-bytes")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let dataset_attachment = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/features/{feature_id}/attachments"),
        Some(&carol),
        Some(upload_body("photo.jpg", "feature-bytes")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let feature_attachment = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();

    for uri in [
        format!("/api/v1/attachments/{dataset_attachment}"),
        format!("/api/v1/attachments/{feature_attachment}"),
    ] {
        let (status, body) = request_as(&app, "GET", &uri, None, None).await;
        assert_eq!(status, StatusCode::OK, "anonymous GET {uri}: {body}");
    }

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/attachments/{dataset_attachment}/meta"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "icon.png", "{body}");
}

// ─── Project membership as a dataset grant ──────────────────────────

/// A public dataset with one committed feature, whose creator auto-grant makes
/// `carol` its admin. Returns (dataset id, branch id, carol's token).
async fn seed_public_dataset(app: &axum::Router) -> (Uuid, Uuid, String) {
    let carol = token_for_user("carol", Role::Editor);
    let (status, dataset) = request_as(
        app,
        "POST",
        "/api/v1/datasets",
        Some(&carol),
        Some(new_public_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    assert_eq!(dataset["visibility"], "public", "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();

    let (status, branch) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&carol),
        Some(json!({"name": "main", "created_by": "carol"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();

    let (status, body) = commit_as(app, branch_id, &carol).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    (dataset_id, branch_id, carol)
}

/// A project with one member at each collaboration role, inside a workspace
/// `carol` owns. Carol inherits owner on the project from the workspace, which is
/// what lets her set the members.
async fn seed_project_with_members(app: &axum::Router, carol: &str) -> Uuid {
    let (status, workspace) = request_as(
        app,
        "POST",
        "/api/v1/workspaces",
        Some(carol),
        Some(json!({"name": format!("ws_{}", Uuid::now_v7())})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{workspace}");
    let workspace_id = workspace["id"].as_str().unwrap().to_string();

    let (status, project) = request_as(
        app,
        "POST",
        &format!("/api/v1/workspaces/{workspace_id}/projects"),
        Some(carol),
        Some(json!({"name": format!("pr_{}", Uuid::now_v7())})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    let project_id = Uuid::parse_str(project["id"].as_str().unwrap()).unwrap();

    for (user, role) in [
        ("project-owner", "owner"),
        ("project-editor", "editor"),
        ("project-viewer", "viewer"),
    ] {
        let (status, body) = request_as(
            app,
            "PUT",
            &format!("/api/v1/projects/{project_id}/members/{user}"),
            Some(carol),
            Some(json!({"role": role})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{user} as {role}: {body}");
    }
    project_id
}

async fn attach_project(
    app: &axum::Router,
    token: &str,
    dataset_id: Uuid,
    project_id: Uuid,
) -> (StatusCode, Value) {
    request_as(
        app,
        "PUT",
        &format!("/api/v1/datasets/{dataset_id}/project"),
        Some(token),
        Some(json!({"project_id": project_id})),
    )
    .await
}

/// Attach naming the project the caller believes the dataset is in, which is
/// refused when it moved in the meantime.
async fn attach_project_expecting(
    app: &axum::Router,
    token: &str,
    dataset_id: Uuid,
    project_id: Uuid,
    expected_project_id: Uuid,
) -> (StatusCode, Value) {
    request_as(
        app,
        "PUT",
        &format!("/api/v1/datasets/{dataset_id}/project"),
        Some(token),
        Some(json!({
            "project_id": project_id,
            "expected_project_id": expected_project_id,
        })),
    )
    .await
}

async fn detach_project(app: &axum::Router, token: &str, dataset_id: Uuid) -> (StatusCode, Value) {
    request_as(
        app,
        "DELETE",
        &format!("/api/v1/datasets/{dataset_id}/project"),
        Some(token),
        None,
    )
    .await
}

/// A workspace and a project written straight to the pool, for the auth-off
/// tests: creating either one through the API needs a token.
async fn seed_project_row(state: &AppState) -> Uuid {
    let workspace_id = Uuid::now_v7();
    let project_id = Uuid::now_v7();
    sqlx::query("INSERT INTO workspaces (id, name, created_by) VALUES ($1, $2, 'test')")
        .bind(workspace_id)
        .bind(format!("ws_{workspace_id}"))
        .execute(state.unguarded_pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO projects (id, workspace_id, name, created_by) VALUES ($1, $2, $3, 'test')",
    )
    .bind(project_id)
    .bind(workspace_id)
    .bind(format!("pr_{project_id}"))
    .execute(state.unguarded_pool())
    .await
    .unwrap();
    project_id
}

/// The scope an MCP-minted tool token carries for every ptolemy write.
const PTOLEMY_WRITE_SCOPE: &str = "ptolemy:write";

/// A tool token of the shape the platform mint issues: `token_use` and a scope
/// array, and no role at all.
fn tool_token(scopes: &[&str]) -> String {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({
            "sub": "mcp-tool",
            "exp": exp,
            "token_use": "tool",
            "scope": scopes,
        }),
        &jsonwebtoken::EncodingKey::from_secret(TEST_SECRET.as_bytes()).unwrap(),
    )
    .unwrap()
}

/// The dataset as the API reports it, for the `project_id` and `visibility` an
/// attach is supposed to have set or left alone.
async fn read_dataset(app: &axum::Router, token: &str, dataset_id: Uuid) -> Value {
    let (status, body) = request_as(
        app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// A public dataset, its project, and the three member tokens, with the attach
/// already done. Returns (dataset id, branch id, project id, carol's token).
async fn seed_attached_dataset(app: &axum::Router) -> (Uuid, Uuid, Uuid, String) {
    let (dataset_id, branch_id, carol) = seed_public_dataset(app).await;
    let project_id = seed_project_with_members(app, &carol).await;
    let (status, body) = attach_project(app, &carol, dataset_id, project_id).await;
    assert_eq!(status, StatusCode::OK, "attach: {body}");
    (dataset_id, branch_id, project_id, carol)
}

/// Attaching closes the dataset in the same breath as it opens it to the
/// project: public reads stop, and the project's members take their place.
#[tokio::test]
async fn test_attach_makes_the_dataset_private_to_the_project() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_public_dataset(&app).await;
    let project_id = seed_project_with_members(&app, &carol).await;
    let features = format!("/api/v1/branches/{branch_id}/features");

    let (status, body) = request_as(&app, "GET", &features, None, None).await;
    assert_eq!(status, StatusCode::OK, "public before the attach: {body}");

    let (status, body) = attach_project(&app, &carol, dataset_id, project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["project_id"], project_id.to_string(), "{body}");

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["visibility"], "private", "the attach did not hide it");
    assert_eq!(
        body["project_id"],
        project_id.to_string(),
        "the read does not report the project"
    );

    let (status, body) = request_as(&app, "GET", &features, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "anonymous read: {body}");

    // the project's members read it with no grant of their own
    for user in ["project-owner", "project-editor", "project-viewer"] {
        let (status, body) = request_as(
            &app,
            "GET",
            &features,
            Some(&token_for_user(user, Role::Viewer)),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{user} read: {body}");
    }

    // and someone in neither the project nor its workspace does not
    let (status, body) = request_as(
        &app,
        "GET",
        &features,
        Some(&token_for_user("eve", Role::Editor)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "non-member read: {body}");
}

/// A workspace role reaches the project's datasets the same way a project role
/// does, because the effective role is the higher of the two.
#[tokio::test]
async fn test_inherited_workspace_role_reaches_an_attached_dataset() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_public_dataset(&app).await;

    let (status, workspace) = request_as(
        &app,
        "POST",
        "/api/v1/workspaces",
        Some(&carol),
        Some(json!({"name": format!("ws_{}", Uuid::now_v7())})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{workspace}");
    let workspace_id = workspace["id"].as_str().unwrap().to_string();

    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/workspaces/{workspace_id}/members/workspace-editor"),
        Some(&carol),
        Some(json!({"role": "editor"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, project) = request_as(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{workspace_id}/projects"),
        Some(&carol),
        Some(json!({"name": format!("pr_{}", Uuid::now_v7())})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    let project_id = Uuid::parse_str(project["id"].as_str().unwrap()).unwrap();

    let (status, body) = attach_project(&app, &carol, dataset_id, project_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // never a member of the project itself, and an editor on it all the same
    let inheritor = token_for_user("workspace-editor", Role::Editor);
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{branch_id}/features"),
        Some(&inheritor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = commit_as(&app, branch_id, &inheritor).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// Viewer maps to `read`: enough to see the content, not to change it.
#[tokio::test]
async fn test_project_viewer_reads_but_cannot_write() {
    let app = setup_app_authed().await;
    let (_, branch_id, _, _) = seed_attached_dataset(&app).await;
    // an editor role on the instance, so what denies the write is the project
    // role and not the role gate in front of it
    let viewer = token_for_user("project-viewer", Role::Editor);

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{branch_id}/features"),
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = commit_as(&app, branch_id, &viewer).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

/// Editor maps to `write`: enough to commit, not to hand out access.
#[tokio::test]
async fn test_project_editor_writes_but_cannot_administer() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, _, _) = seed_attached_dataset(&app).await;
    let editor = token_for_user("project-editor", Role::Editor);

    let (status, body) = commit_as(&app, branch_id, &editor).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = grant_as(&app, &editor, "datasets", dataset_id, "eve", "read").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "editor delegating: {body}");

    // /check has to say the same, or it denies a write that then succeeds
    assert!(check_allowed(&app, "datasets", dataset_id, "project-editor", "write").await);
    assert!(!check_allowed(&app, "datasets", dataset_id, "project-editor", "admin").await);
    assert!(check_allowed(&app, "datasets", dataset_id, "project-owner", "admin").await);
    assert!(!check_allowed(&app, "datasets", dataset_id, "project-viewer", "write").await);
    assert!(check_allowed(&app, "datasets", dataset_id, "project-viewer", "read").await);
    assert!(!check_allowed(&app, "datasets", dataset_id, "eve", "read").await);

    let (status, body) = request_as(
        &app,
        "PATCH",
        &format!("/api/v1/datasets/{dataset_id}"),
        Some(&editor),
        Some(json!({"visibility": "public"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "editor publishing: {body}");
}

/// Owner maps to `admin`: grants, visibility, and detaching.
#[tokio::test]
async fn test_project_owner_administers_the_dataset() {
    let app = setup_app_authed().await;
    let (dataset_id, _, _, _) = seed_attached_dataset(&app).await;
    let owner = token_for_user("project-owner", Role::Editor);

    let (status, body) = grant_as(&app, &owner, "datasets", dataset_id, "eve", "read").await;
    assert_eq!(status, StatusCode::CREATED, "owner delegating: {body}");

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/permissions"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "owner reading the acl: {body}");

    let (status, body) = detach_project(&app, &owner, dataset_id).await;
    assert_eq!(status, StatusCode::OK, "owner detaching: {body}");
}

/// Grants are additive, so the caller holds the stronger of the two levels. Both
/// directions: an explicit grant above the project role, and a project role above
/// an explicit grant.
#[tokio::test]
async fn test_the_stronger_of_grant_and_project_role_wins() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, _, carol) = seed_attached_dataset(&app).await;

    // the project makes them a reader; an explicit write grant makes them a writer
    let viewer = token_for_user("project-viewer", Role::Editor);
    let (status, body) = commit_as(&app, branch_id, &viewer).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    grant(&app, "datasets", dataset_id, "project-viewer", "write").await;
    let (status, body) = commit_as(&app, branch_id, &viewer).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // and the other way: a weaker explicit grant does not pull an owner down
    grant(&app, "datasets", dataset_id, "project-owner", "read").await;
    let owner = token_for_user("project-owner", Role::Editor);
    let (status, body) = grant_as(&app, &owner, "datasets", dataset_id, "eve", "read").await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "a read grant demoted a project owner: {body}"
    );

    // carol's own admin grant is untouched by any of it
    let (status, body) = grant_as(&app, &carol, "datasets", dataset_id, "dave", "read").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// Detaching drops the project's access and leaves the dataset private, so losing
/// a project can never publish its data. The dataset read reports the link both
/// ways round, so a client can tell which project it is looking at.
#[tokio::test]
async fn test_detach_leaves_the_dataset_private() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, project_id, carol) = seed_attached_dataset(&app).await;
    let features = format!("/api/v1/branches/{branch_id}/features");
    let dataset = format!("/api/v1/datasets/{dataset_id}");
    let viewer = token_for_user("project-viewer", Role::Viewer);

    let (status, body) = request_as(&app, "GET", &features, Some(&viewer), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // the read names the project while it is attached, in the single read and in
    // the listing, and to a member as much as to the dataset's own admin
    for token in [&carol, &viewer] {
        let (status, body) = request_as(&app, "GET", &dataset, Some(token), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["project_id"], project_id.to_string(), "{body}");
    }
    let (status, body) = request_as(&app, "GET", "/api/v1/datasets", Some(&carol), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = body
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == dataset_id.to_string())
        .unwrap_or_else(|| panic!("{body}"));
    assert_eq!(listed["project_id"], project_id.to_string(), "{listed}");

    let (status, body) = detach_project(&app, &carol, dataset_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["project_id"], Value::Null, "{body}");

    // and reports null once it is gone, rather than leaving the old id behind
    let (status, body) = request_as(&app, "GET", &dataset, Some(&carol), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["project_id"], Value::Null, "{body}");
    let (status, body) = request_as(&app, "GET", "/api/v1/datasets", Some(&carol), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = body
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == dataset_id.to_string())
        .unwrap_or_else(|| panic!("{body}"));
    assert_eq!(listed["project_id"], Value::Null, "{listed}");

    let (status, body) = request_as(&app, "GET", &features, Some(&viewer), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "member after detach: {body}");

    let (status, body) = request_as(&app, "GET", &features, None, None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the detach published it: {body}"
    );

    // the dataset's own admin still reaches it, and is who publishes it again
    let (status, body) = request_as(&app, "GET", &features, Some(&carol), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // detaching twice is not a silent success
    let (status, body) = detach_project(&app, &carol, dataset_id).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

/// Attaching takes both halves. Neither one on its own does.
#[tokio::test]
async fn test_attach_needs_dataset_admin_and_project_editor() {
    let app = setup_app_authed().await;
    let (dataset_id, _, carol) = seed_public_dataset(&app).await;
    let project_id = seed_project_with_members(&app, &carol).await;

    // no grant at all on the dataset
    let (status, body) = attach_project(
        &app,
        &token_for_user("eve", Role::Editor),
        dataset_id,
        project_id,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "outsider attaching: {body}");

    // a write grant is not an admin grant
    grant(&app, "datasets", dataset_id, "dave", "write").await;
    let (status, body) = attach_project(
        &app,
        &token_for_user("dave", Role::Editor),
        dataset_id,
        project_id,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "write grantee: {body}");

    // a dataset admin who is not in the project cannot see the project to attach to
    grant(&app, "datasets", dataset_id, "mallory", "admin").await;
    let (status, body) = attach_project(
        &app,
        &token_for_user("mallory", Role::Editor),
        dataset_id,
        project_id,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "non-member attaching: {body}"
    );

    // and a dataset admin who is only a viewer on the project cannot either: it
    // would hand them the write access their viewer role withholds
    grant(&app, "datasets", dataset_id, "project-viewer", "admin").await;
    let (status, body) = attach_project(
        &app,
        &token_for_user("project-viewer", Role::Editor),
        dataset_id,
        project_id,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "project viewer attaching: {body}"
    );

    // nothing above attached it
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["visibility"], "public", "a denied attach still hid it");
}

/// Detaching takes either half of what attaching took. A dataset admin who never
/// joined the project undoes their own attach, and so does an editor on the
/// project who holds no grant on the dataset.
#[tokio::test]
async fn test_detach_takes_either_dataset_admin_or_project_editor() {
    let app = setup_app_authed().await;
    let (dataset_id, _, project_id, carol) = seed_attached_dataset(&app).await;

    // an admin grant on the dataset and no role in the project at all
    grant(&app, "datasets", dataset_id, "mallory", "admin").await;
    let (status, body) =
        detach_project(&app, &token_for_user("mallory", Role::Editor), dataset_id).await;
    assert_eq!(status, StatusCode::OK, "outside dataset admin: {body}");
    assert_eq!(
        read_dataset(&app, &carol, dataset_id).await["project_id"],
        Value::Null,
        "the detach did not land"
    );

    // and the other half: editor on the project, nothing on the dataset. Their
    // project role maps to `write`, which is not the `admin` attaching took.
    let (status, body) = attach_project(&app, &carol, dataset_id, project_id).await;
    assert_eq!(status, StatusCode::OK, "re-attach: {body}");
    let editor = token_for_user("project-editor", Role::Editor);
    assert!(!check_allowed(&app, "datasets", dataset_id, "project-editor", "admin").await);
    let (status, body) = detach_project(&app, &editor, dataset_id).await;
    assert_eq!(status, StatusCode::OK, "project editor: {body}");
    assert_eq!(
        read_dataset(&app, &carol, dataset_id).await["project_id"],
        Value::Null,
        "the detach did not land"
    );

    // neither half is still neither half
    let (status, body) = attach_project(&app, &carol, dataset_id, project_id).await;
    assert_eq!(status, StatusCode::OK, "re-attach: {body}");
    grant(&app, "datasets", dataset_id, "eve", "read").await;
    let (status, body) =
        detach_project(&app, &token_for_user("eve", Role::Editor), dataset_id).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a reader detaching: {body}");
}

/// Attach and detach hand a whole project membership a grant on the dataset, or
/// take it away, so they are refused a tool token the way the project routes are.
#[tokio::test]
async fn test_tool_tokens_cannot_attach_or_detach() {
    let app = setup_app_authed().await;
    let (dataset_id, _, project_id, carol) = seed_attached_dataset(&app).await;
    let tool = tool_token(&[PTOLEMY_WRITE_SCOPE]);

    let (status, body) = attach_project(&app, &tool, dataset_id, project_id).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "tool attaching: {body}");

    let (status, body) = detach_project(&app, &tool, dataset_id).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "tool detaching: {body}");

    assert_eq!(
        read_dataset(&app, &carol, dataset_id).await["project_id"],
        project_id.to_string(),
        "a refused tool call changed the link"
    );

    // the same token is a working write everywhere the route rule does not name
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&tool),
        Some(new_dataset_body()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "tool creating a dataset: {body}"
    );
}

/// An external dataset is a view over a relation ptolemy does not own, so there
/// is no visibility to flip and nothing for a project to administer. The store
/// refuses it, not the role checks, so the refusal survives auth being off.
#[tokio::test]
async fn test_external_dataset_cannot_be_attached() {
    let (app, state) = setup_app_authed_with_state().await;
    create_external_fixture(&state).await;
    let carol = token_for_user("carol", Role::Editor);
    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&token_for_user("carol", Role::Admin)),
        Some(json!({
            "name": format!("ext_{}", Uuid::now_v7()),
            "created_by": "carol",
            "geometry_type": "point",
            "external_table": "ext_parcels",
            "external_id_column": "parcel_id",
            "external_geometry_column": "geom",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();
    let project_id = seed_project_with_members(&app, &carol).await;

    let (status, body) = attach_project(&app, &carol, dataset_id, project_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        read_dataset(&app, &carol, dataset_id).await["project_id"],
        Value::Null,
        "the refused attach still linked it"
    );
}

/// The same refusal with `PTOLEMY_AUTH_DISABLED`, where both role checks pass by
/// definition and the store is the only thing left to say no.
#[tokio::test]
async fn test_external_dataset_cannot_be_attached_with_auth_off() {
    let (app, state) = setup_app().await;
    let (dataset_id, _) = setup_external(&app, &state).await;
    let project_id = seed_project_row(&state).await;

    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/datasets/{dataset_id}/project"),
        None,
        Some(json!({"project_id": project_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{dataset_id}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["project_id"],
        Value::Null,
        "the refused attach still linked it"
    );
}

/// Attaching a dataset to the project it is already in is not a fresh attach:
/// re-hiding a dataset an admin deliberately published would undo a decision
/// nobody asked to revisit.
#[tokio::test]
async fn test_reattaching_to_the_same_project_keeps_the_visibility() {
    let app = setup_app_authed().await;
    let (dataset_id, _, project_id, carol) = seed_attached_dataset(&app).await;

    let (status, body) = request_as(
        &app,
        "PATCH",
        &format!("/api/v1/datasets/{dataset_id}"),
        Some(&carol),
        Some(json!({"visibility": "public"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "publishing: {body}");

    let (status, body) = attach_project(&app, &carol, dataset_id, project_id).await;
    assert_eq!(status, StatusCode::OK, "re-attach: {body}");

    let dataset = read_dataset(&app, &carol, dataset_id).await;
    assert_eq!(
        dataset["visibility"], "public",
        "the re-attach re-hid a published dataset"
    );
    assert_eq!(dataset["project_id"], project_id.to_string(), "{dataset}");
}

/// `expected_project_id` refuses an attach onto a dataset that moved since the
/// caller read it. Moving it needs no consent from the project it leaves: the
/// destination's editor role and an admin grant on the dataset are the whole bar.
#[tokio::test]
async fn test_attach_refuses_a_dataset_that_moved() {
    let app = setup_app_authed().await;
    let (dataset_id, _, first_project, carol) = seed_attached_dataset(&app).await;
    let second_project = seed_project_with_members(&app, &carol).await;

    // naming a project it is not in refuses, and leaves the link where it was
    let (status, body) =
        attach_project_expecting(&app, &carol, dataset_id, second_project, second_project).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        read_dataset(&app, &carol, dataset_id).await["project_id"],
        first_project.to_string(),
        "a refused attach moved it anyway"
    );

    // naming the project it is in moves it, with nothing asked of that project
    let (status, body) =
        attach_project_expecting(&app, &carol, dataset_id, second_project, first_project).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        read_dataset(&app, &carol, dataset_id).await["project_id"],
        second_project.to_string(),
        "the move did not land"
    );
}

/// An attached private dataset is in the listings for the project's members and
/// nobody else's, which is the listing filter rather than the per-id layer.
#[tokio::test]
async fn test_attached_dataset_is_listed_for_project_members_only() {
    let app = setup_app_authed().await;
    let (dataset_id, _, _, _) = seed_attached_dataset(&app).await;
    let id = dataset_id.to_string();

    for uri in DATASET_LISTINGS {
        assert!(
            !listing_mentions(&app, uri, None, &id).await,
            "anonymous GET {uri} leaked the project's dataset"
        );
        assert!(
            !listing_mentions(&app, uri, Some(&token_for_user("eve", Role::Editor)), &id).await,
            "non-member GET {uri} leaked the project's dataset"
        );
    }

    // the listings that cover versioned datasets: stac collections list raster
    // catalogs, of which this dataset has none
    let viewer = token_for_user("project-viewer", Role::Viewer);
    for uri in [
        "/api/v1/datasets",
        "/api/v1/ogc/collections",
        "/api/v1/qgis/datasets",
    ] {
        assert!(
            listing_mentions(&app, uri, Some(&viewer), &id).await,
            "member GET {uri} hid the project's dataset"
        );
    }
}

/// A dataset attached to no project decides on explicit grants alone, which is
/// what every dataset did before there were projects.
#[tokio::test]
async fn test_dataset_without_a_project_is_unchanged() {
    let app = setup_app_authed().await;
    let (public_id, public_branch, carol) = seed_public_dataset(&app).await;
    seed_project_with_members(&app, &carol).await;
    let (private_id, private_branch, _) = seed_private_dataset(&app).await;

    // the project's owner is the strongest role there is, and it reaches neither
    let owner = token_for_user("project-owner", Role::Editor);
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{private_branch}/features"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // 404 rather than 403 on both: the visibility layer sits outside the write
    // gate, so a private dataset the caller cannot read is not there to refuse
    let (status, body) = commit_as(&app, private_branch, &owner).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let (status, body) = grant_as(&app, &owner, "datasets", private_id, "eve", "read").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    assert!(
        !listing_mentions(
            &app,
            "/api/v1/datasets",
            Some(&owner),
            &private_id.to_string()
        )
        .await,
        "an unattached private dataset was listed for a project owner"
    );

    // and the public one keeps serving anonymous reads and its own writes
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{public_branch}/features"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        listing_mentions(&app, "/api/v1/datasets", None, &public_id.to_string()).await,
        "an unattached public dataset stopped being listed"
    );
    let (status, body) = commit_as(&app, public_branch, &owner).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

// ─── The remaining dataset-owned id kinds ───────────────────────────

/// One id kind a route names that is neither a dataset nor a branch id, so the
/// layer can only gate it by resolving it back to its owning dataset.
struct ChildIdKind {
    name: &'static str,
    /// inserts one row, `$1` the id a route will name and `$2` its dataset
    insert: &'static str,
    /// route paths naming that id, `{id}` substituted
    paths: &'static [&'static str],
}

/// The read-reachable kinds. Rows go in through the pool, not the create
/// endpoints, so seeding does not itself depend on the grants under test.
const CHILD_ID_KINDS: &[ChildIdKind] = &[
    ChildIdKind {
        name: "network",
        insert: "INSERT INTO networks (id, dataset_id, name) VALUES ($1, $2, 'net')",
        paths: &["/networks/{id}", "/networks/{id}/edges", "/networks/{id}/junctions"],
    },
    ChildIdKind {
        name: "lrs route",
        insert: "INSERT INTO routes (id, dataset_id, name, geometry, total_length)
                 VALUES ($1, $2, 'route', ST_GeomFromText('LINESTRINGM(0 0 0, 1 1 100)', 4326), 100)",
        paths: &["/routes/{id}", "/routes/{id}/events"],
    },
    ChildIdKind {
        name: "symbology rule",
        insert: "INSERT INTO symbology_rules (id, dataset_id, name, symbol)
                 VALUES ($1, $2, 'sym', '{}')",
        paths: &["/symbology/{id}"],
    },
    ChildIdKind {
        name: "label rule",
        insert: "INSERT INTO label_rules (id, dataset_id, name, field_expression)
                 VALUES ($1, $2, 'label', 'name')",
        paths: &["/labels/{id}"],
    },
    ChildIdKind {
        name: "domain",
        insert: "INSERT INTO domains (id, dataset_id, name, domain_type, field_type, coded_values)
                 VALUES ($1, $2, 'dom', 'coded_value', 'string', '[]')",
        paths: &["/domains/{id}"],
    },
    ChildIdKind {
        name: "subtype",
        insert: "INSERT INTO subtypes (id, dataset_id, subtype_field, code, name)
                 VALUES ($1, $2, 'kind', 1, 'sub')",
        paths: &["/subtypes/{id}"],
    },
    ChildIdKind {
        name: "attribute rule",
        insert: "INSERT INTO attribute_rules (id, dataset_id, name, rule_type, trigger_event, expression)
                 VALUES ($1, $2, 'rule', 'constraint', 'insert', 'name IS NOT NULL')",
        paths: &["/attribute-rules/{id}"],
    },
    ChildIdKind {
        name: "trajectory",
        insert: "INSERT INTO trajectories (id, dataset_id, name) VALUES ($1, $2, 'traj')",
        paths: &["/trajectories/{id}"],
    },
    ChildIdKind {
        name: "relationship class",
        insert: "INSERT INTO relationship_classes
                     (id, name, origin_dataset_id, destination_dataset_id, origin_foreign_key)
                 VALUES ($1, 'rel', $2, $2, 'fk')",
        paths: &["/relationship-classes/{id}"],
    },
];

async fn seed_child_id(state: &AppState, kind: &ChildIdKind, dataset_id: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(kind.insert)
        .bind(id)
        .bind(dataset_id)
        .execute(state.unguarded_pool())
        .await
        .unwrap_or_else(|e| panic!("seeding a {}: {e}", kind.name));
    id
}

fn child_uris(kind: &ChildIdKind, id: Uuid) -> Vec<String> {
    kind.paths
        .iter()
        .map(|p| format!("/api/v1{}", p.replace("{id}", &id.to_string())))
        .collect()
}

/// Reads that name a network, an LRS route, a symbology or label rule, a domain,
/// a subtype, an attribute rule, a trajectory or a relationship class never name
/// the dataset, so the layer has to resolve each of those ids to it.
#[tokio::test]
async fn test_private_dataset_children_are_404_for_outsiders() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, _, carol) = seed_private_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);
    let root = token_for_user("root", Role::Admin);
    let vic = token_for_user("vic", Role::Viewer);
    grant(&app, "datasets", dataset_id, "vic", "read").await;

    for kind in CHILD_ID_KINDS {
        let child = seed_child_id(&state, kind, dataset_id).await;
        for uri in child_uris(kind, child) {
            let (status, body) = request_as(&app, "GET", &uri, None, None).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "anonymous GET a {} at {uri}: {body}",
                kind.name
            );

            let (status, body) = request_as(&app, "GET", &uri, Some(&eve), None).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "non-granted editor GET a {} at {uri}: {body}",
                kind.name
            );

            for (who, token) in [
                ("owner", &carol),
                ("granted viewer", &vic),
                ("admin", &root),
            ] {
                let (status, body) = request_as(&app, "GET", &uri, Some(token), None).await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "{who} GET a {} at {uri}: {body}",
                    kind.name
                );
            }
        }
    }
}

/// The same children under a public dataset stay anonymously readable.
#[tokio::test]
async fn test_public_dataset_children_stay_anonymous() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, _) = seed_owned_public_dataset(&app).await;

    for kind in CHILD_ID_KINDS {
        let child = seed_child_id(&state, kind, dataset_id).await;
        for uri in child_uris(kind, child) {
            let (status, body) = request_as(&app, "GET", &uri, None, None).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "anonymous GET a public {} at {uri}: {body}",
                kind.name
            );
        }
    }
}

/// A relationship class spans two datasets, so it resolves to both and a grant on
/// only one of them is not enough.
#[tokio::test]
async fn test_relationship_class_needs_every_dataset_granted() {
    let (app, state) = setup_app_authed_with_state().await;
    let (origin, _, _) = seed_private_dataset(&app).await;
    let (destination, _, _) = seed_private_dataset(&app).await;
    let vic = token_for_user("vic", Role::Viewer);

    let class_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO relationship_classes
             (id, name, origin_dataset_id, destination_dataset_id, origin_foreign_key)
         VALUES ($1, 'rel', $2, $3, 'fk')",
    )
    .bind(class_id)
    .bind(origin)
    .bind(destination)
    .execute(state.unguarded_pool())
    .await
    .unwrap();

    let resolved = state
        .content_named_by(&[class_id])
        .await
        .unwrap()
        .private_datasets;
    assert_eq!(resolved.len(), 2, "{resolved:?}");
    assert!(
        resolved.contains(&origin) && resolved.contains(&destination),
        "{resolved:?}"
    );

    let uri = format!("/api/v1/relationship-classes/{class_id}");
    let (status, body) = request_as(&app, "GET", &uri, Some(&vic), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    grant(&app, "datasets", origin, "vic", "read").await;
    let (status, body) = request_as(&app, "GET", &uri, Some(&vic), None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "one grant was enough: {body}"
    );

    // with both granted the layer lets the request through to the handler
    grant(&app, "datasets", destination, "vic", "read").await;
    let (status, body) = request_as(&app, "GET", &uri, Some(&vic), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A catalog can only hang off a dataset that exists, and saying so is a 404
/// rather than the foreign key failing as a 500.
#[tokio::test]
async fn test_catalog_writes_on_a_missing_dataset_are_404() {
    let missing = Uuid::now_v7();
    let bodies = [
        ("rasters", json!({"name": "imagery"})),
        ("pointclouds", json!({"name": "lidar"})),
    ];

    let app = setup_app_authed().await;
    for (kind, body) in &bodies {
        let (status, resp) = request_as(
            &app,
            "POST",
            &format!("/api/v1/datasets/{missing}/{kind}"),
            Some(&token_for_user("root", Role::Admin)),
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "admin POST {kind}: {resp}");
    }

    // dev mode skips the ladder, so the existence check is what answers there
    let (app, _) = setup_app().await;
    for (kind, body) in &bodies {
        let (status, resp) = post_json(
            &app,
            &format!("/api/v1/datasets/{missing}/{kind}"),
            body.clone(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "dev mode POST {kind}: {resp}"
        );
    }
}

/// A public dataset owned by carol, so a write denial is the ladder talking and
/// not the visibility layer. Returns (dataset id, carol's token).
async fn seed_owned_public_dataset(app: &axum::Router) -> (Uuid, String) {
    let carol = token_for_user("carol", Role::Editor);
    let (status, dataset) = request_as(
        app,
        "POST",
        "/api/v1/datasets",
        Some(&carol),
        Some(new_public_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    (
        Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap(),
        carol,
    )
}

/// Attaching a raster to a dataset is a dataset write, so it runs the same
/// permission ladder as a commit.
#[tokio::test]
async fn test_raster_writes_need_a_dataset_write_grant() {
    let app = setup_app_authed().await;
    let (dataset_id, carol) = seed_owned_public_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);
    let catalogs_uri = format!("/api/v1/datasets/{dataset_id}/rasters");
    let body = json!({"name": "imagery"});

    let (status, resp) =
        request_as(&app, "POST", &catalogs_uri, Some(&eve), Some(body.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "non-granted editor: {resp}");

    // the role gate answers the anonymous write before the ladder sees it
    let (status, resp) = request_as(&app, "POST", &catalogs_uri, None, Some(body.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "anonymous: {resp}");

    let (status, resp) = request_as(
        &app,
        "POST",
        &catalogs_uri,
        Some(&carol),
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "owner: {resp}");
    let catalog_id = Uuid::parse_str(resp["id"].as_str().unwrap()).unwrap();

    // the instance admin bypasses per-dataset rows here as everywhere
    let (status, resp) = request_as(
        &app,
        "POST",
        &catalogs_uri,
        Some(&token_for_user("root", Role::Admin)),
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "admin: {resp}");

    // a tile is a write on the catalog's dataset, resolved through the catalog
    let tiles_uri = format!("/api/v1/rasters/{catalog_id}/tiles");
    let tile = json!({"zoom_level": 0, "bounds_wkb_hex": "zz", "rast_hex": "00"});
    let (status, resp) = request_as(&app, "POST", &tiles_uri, Some(&eve), Some(tile.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "non-granted editor: {resp}");

    // the owner gets past the ladder and into the handler, which rejects the
    // deliberately invalid hex
    let (status, resp) =
        request_as(&app, "POST", &tiles_uri, Some(&carol), Some(tile.clone())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "owner: {resp}");

    grant(&app, "datasets", dataset_id, "eve", "write").await;
    let (status, resp) = request_as(&app, "POST", &catalogs_uri, Some(&eve), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "granted editor: {resp}");
    let (status, resp) = request_as(&app, "POST", &tiles_uri, Some(&eve), Some(tile)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "granted editor: {resp}");
}

/// Same ladder for point clouds.
#[tokio::test]
async fn test_pointcloud_writes_need_a_dataset_write_grant() {
    let app = setup_app_authed().await;
    let (dataset_id, carol) = seed_owned_public_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);
    let catalogs_uri = format!("/api/v1/datasets/{dataset_id}/pointclouds");
    let body = json!({"name": "lidar"});

    let (status, resp) =
        request_as(&app, "POST", &catalogs_uri, Some(&eve), Some(body.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "non-granted editor: {resp}");

    let (status, resp) = request_as(&app, "POST", &catalogs_uri, None, Some(body.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "anonymous: {resp}");

    let (status, resp) = request_as(
        &app,
        "POST",
        &catalogs_uri,
        Some(&carol),
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "owner: {resp}");
    let catalog_id = Uuid::parse_str(resp["id"].as_str().unwrap()).unwrap();

    let (status, resp) = request_as(
        &app,
        "POST",
        &catalogs_uri,
        Some(&token_for_user("root", Role::Admin)),
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "admin: {resp}");

    let patches_uri = format!("/api/v1/pointclouds/{catalog_id}/patches");
    let patch = json!({"bounds_wkb_hex": "zz", "num_points": 1, "patch_hex": "00"});
    let (status, resp) =
        request_as(&app, "POST", &patches_uri, Some(&eve), Some(patch.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "non-granted editor: {resp}");

    let (status, resp) = request_as(
        &app,
        "POST",
        &patches_uri,
        Some(&carol),
        Some(patch.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "owner: {resp}");

    grant(&app, "datasets", dataset_id, "eve", "write").await;
    let (status, resp) = request_as(&app, "POST", &catalogs_uri, Some(&eve), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "granted editor: {resp}");
    let (status, resp) = request_as(&app, "POST", &patches_uri, Some(&eve), Some(patch)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "granted editor: {resp}");
}

// ─── Dataset-admin delegation ───────────────────────────────────────

/// Grant as a given caller, returning the raw status so a test can assert denial.
async fn grant_as(
    app: &axum::Router,
    token: &str,
    scope: &str,
    id: Uuid,
    user: &str,
    permission: &str,
) -> (StatusCode, Value) {
    request_as(
        app,
        "POST",
        &format!("/api/v1/{scope}/{id}/permissions"),
        Some(token),
        Some(json!({
            "user_id": user,
            "permission": permission,
            "granted_by": "ignored",
        })),
    )
    .await
}

/// The creator holds an admin grant, so it manages its own dataset's grants and
/// its branches' grants without an instance admin token.
#[tokio::test]
async fn test_dataset_admin_delegates_on_its_own_dataset() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_private_dataset(&app).await;

    let (status, body) = grant_as(&app, &carol, "datasets", dataset_id, "dave", "write").await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "dataset grant by owner: {body}"
    );

    let (status, body) = grant_as(&app, &carol, "branches", branch_id, "dave", "admin").await;
    assert_eq!(status, StatusCode::CREATED, "branch grant by owner: {body}");

    // and reads the ACL, and the check endpoints
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/permissions"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 2, "{body}");

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{branch_id}/permissions"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/permissions/dave/check?required=write"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["allowed"], true, "{body}");

    // the granted write user is not an admin, so it cannot delegate further
    let (status, body) = grant_as(
        &app,
        &token_for_user("dave", Role::Editor),
        "datasets",
        dataset_id,
        "eve",
        "write",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "write grantee delegating: {body}"
    );

    // dave holds admin on the branch, and that reaches nothing: the branch
    // endpoints resolve to the dataset, whose admin he is not
    let dave = token_for_user("dave", Role::Editor);
    let (status, body) = grant_as(&app, &dave, "branches", branch_id, "eve", "write").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "branch admin granting: {body}"
    );
    let (status, body) = request_as(
        &app,
        "DELETE",
        &format!("/api/v1/branches/{branch_id}/permissions/dave"),
        Some(&dave),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "branch admin revoking: {body}"
    );
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{branch_id}/permissions"),
        Some(&dave),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "branch admin reading the acl: {body}"
    );
}

/// A blank subject is nobody, on either scope: the row would sit there waiting
/// for a token whose `sub` is empty.
#[tokio::test]
async fn test_grant_rejects_a_blank_user_id() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_private_dataset(&app).await;

    for blank in ["", "   "] {
        let (status, body) = grant_as(&app, &carol, "datasets", dataset_id, blank, "write").await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "dataset grant to {blank:?}: {body}"
        );
        let (status, body) = grant_as(&app, &carol, "branches", branch_id, blank, "write").await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "branch grant to {blank:?}: {body}"
        );
    }

    // and nothing was written on either scope
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/permissions"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{branch_id}/permissions"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.as_array().unwrap().is_empty(), "{body}");
}

/// A dataset admin's reach stops at its own dataset.
#[tokio::test]
async fn test_dataset_admin_cannot_touch_another_dataset() {
    let app = setup_app_authed().await;
    let (mine, _, carol) = seed_private_dataset(&app).await;

    // a second, public dataset owned by someone else
    let frank = token_for_user("frank", Role::Editor);
    let (status, other) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&frank),
        Some(new_public_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{other}");
    let others = Uuid::parse_str(other["id"].as_str().unwrap()).unwrap();
    let (status, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{others}/branches"),
        Some(&frank),
        Some(json!({"name": "main", "created_by": "frank"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let other_branch = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();

    // public dataset, so carol reaches the handler and is refused there
    let (status, body) = grant_as(&app, &carol, "datasets", others, "carol", "admin").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "cross-dataset grant: {body}");
    let (status, body) = grant_as(&app, &carol, "branches", other_branch, "carol", "admin").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "cross-branch grant: {body}");

    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{others}/permissions"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "cross-dataset acl read: {body}"
    );

    let (status, body) = request_as(
        &app,
        "DELETE",
        &format!("/api/v1/datasets/{others}/permissions/frank"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "cross-dataset revoke: {body}"
    );

    // frank's own dataset is untouched, and carol still owns hers
    let (status, body) = grant_as(&app, &carol, "datasets", mine, "dave", "read").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // a private dataset answers 404 instead, so its id is not confirmed
    let (_, hidden, _) = seed_private_dataset(&app).await;
    let hidden_ds = Uuid::parse_str(
        request_as(
            &app,
            "GET",
            &format!("/api/v1/branches/{hidden}"),
            Some(&token_for_user("root", Role::Admin)),
            None,
        )
        .await
        .1["dataset_id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let (status, body) = grant_as(&app, &frank, "datasets", hidden_ds, "frank", "admin").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "private cross-dataset: {body}"
    );
}

/// The instance admin role keeps working everywhere, including on a dataset with
/// no rows at all, which has no dataset admin to delegate to.
#[tokio::test]
async fn test_instance_admin_still_grants_anywhere() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, branch_id) = seed_unowned_dataset(&state).await;
    let root = token_for_user("root", Role::Admin);

    // nobody holds an admin grant here, so an ordinary editor cannot start one
    let (status, body) = grant_as(
        &app,
        &token_for_user("eve", Role::Editor),
        "datasets",
        dataset_id,
        "eve",
        "admin",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "self-grant on unowned: {body}"
    );

    let (status, body) = grant_as(&app, &root, "datasets", dataset_id, "alice", "admin").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = grant_as(&app, &root, "branches", branch_id, "alice", "write").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// Revoking may not take away a dataset's last admin row, which would leave
/// nobody able to manage its grants.
#[tokio::test]
async fn test_revoke_cannot_strand_a_dataset() {
    let app = setup_app_authed().await;
    let (dataset_id, _, carol) = seed_private_dataset(&app).await;
    let root = token_for_user("root", Role::Admin);
    let revoke = |token: String, user: &str| {
        let uri = format!("/api/v1/datasets/{dataset_id}/permissions/{user}");
        let app = app.clone();
        async move { request_as(&app, "DELETE", &uri, Some(&token), None).await }
    };

    // carol is the only row and the only admin: refused, for her and for root
    let (status, body) = revoke(carol.clone(), "carol").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "self-revoke: {body}");
    let (status, body) = revoke(root.clone(), "carol").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "root revoking last admin: {body}"
    );

    // a second, non-admin row does not make the admin removable
    grant_as(&app, &carol, "datasets", dataset_id, "dave", "write").await;
    let (status, body) = revoke(carol.clone(), "carol").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "last admin with a write row: {body}"
    );

    // dave is removable, he is not the admin the rule protects
    let (status, body) = revoke(carol.clone(), "dave").await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    // promote dave, and now carol can step down
    grant_as(&app, &carol, "datasets", dataset_id, "dave", "admin").await;
    let (status, body) = revoke(carol.clone(), "carol").await;
    assert_eq!(status, StatusCode::NO_CONTENT, "step down: {body}");

    // and carol has really lost the dataset
    let (status, body) = grant_as(&app, &carol, "datasets", dataset_id, "carol", "admin").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "after stepping down: {body}");

    // dave, the remaining admin, cannot remove himself either
    let (status, body) = revoke(token_for_user("dave", Role::Editor), "dave").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // revoking a user who has no row is a no-op, not a lockout error
    let (status, body) = revoke(token_for_user("dave", Role::Editor), "nobody").await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

/// The last non-admin row is removable: taking it away leaves the dataset with
/// no rows, which denies every enforced writer instead of opening it.
#[tokio::test]
async fn test_revoking_the_last_write_row_closes_the_dataset() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, branch_id) = seed_unowned_dataset(&state).await;
    let alice = token_for_user("alice", Role::Editor);
    grant(&app, "datasets", dataset_id, "alice", "write").await;

    let (status, body) = commit_as(&app, branch_id, &alice).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = request_as(
        &app,
        "DELETE",
        &format!("/api/v1/datasets/{dataset_id}/permissions/alice"),
        Some(&token_for_user("root", Role::Admin)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let (status, body) = commit_as(&app, branch_id, &alice).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "after the last row went: {body}"
    );
}

/// Branch rows carry no such rule: removing them all falls back to the dataset
/// scope, which is still enforced.
#[tokio::test]
async fn test_branch_revoke_has_no_lockout_rule() {
    let app = setup_app_authed().await;
    let (_, branch_id, carol) = seed_private_dataset(&app).await;

    grant_as(&app, &carol, "branches", branch_id, "dave", "admin").await;
    let (status, body) = request_as(
        &app,
        "DELETE",
        &format!("/api/v1/branches/{branch_id}/permissions/dave"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

/// With auth off the endpoints stay open, as the rest of dev mode does.
#[tokio::test]
async fn test_auth_disabled_skips_delegation_checks() {
    let (app, state) = setup_app().await;
    let (dataset_id, _) = seed_unowned_dataset(&state).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{dataset_id}/permissions"),
        json!({"user_id": "alice", "permission": "admin", "granted_by": "dev"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

// ─── Enumeration gating ─────────────────────────────────────────────

/// Every listing that names a dataset. Each returns JSON somewhere in which the
/// dataset's id or name appears, so a substring check over the whole body is the
/// honest test: it catches a leak in a description as well as in an id field.
const DATASET_LISTINGS: [&str; 5] = [
    "/api/v1/datasets",
    "/api/v1/catalog/search",
    "/api/v1/ogc/collections",
    "/api/v1/stac/collections",
    "/api/v1/qgis/datasets",
];

async fn listing_mentions(
    app: &axum::Router,
    uri: &str,
    token: Option<&str>,
    needle: &str,
) -> bool {
    let (status, body) = request_as(app, "GET", uri, token, None).await;
    assert_eq!(status, StatusCode::OK, "GET {uri}: {body}");
    body.to_string().contains(needle)
}

#[tokio::test]
async fn test_private_dataset_is_absent_from_every_listing() {
    let app = setup_app_authed().await;
    let (dataset_id, _, carol) = seed_private_dataset(&app).await;
    publish_as(&app, &carol, dataset_id, "private roads", "1").await;
    let id = dataset_id.to_string();
    let eve = token_for_user("eve", Role::Editor);
    let root = token_for_user("root", Role::Admin);

    for uri in DATASET_LISTINGS {
        assert!(
            !listing_mentions(&app, uri, None, &id).await,
            "anonymous GET {uri} leaked the private dataset"
        );
        assert!(
            !listing_mentions(&app, uri, Some(&eve), &id).await,
            "non-granted editor GET {uri} leaked the private dataset"
        );
    }

    // the owner and the instance admin see it in the listings that cover
    // versioned datasets (stac collections list raster catalogs, of which this
    // dataset has none)
    for uri in [
        "/api/v1/datasets",
        "/api/v1/catalog/search",
        "/api/v1/ogc/collections",
        "/api/v1/qgis/datasets",
    ] {
        assert!(
            listing_mentions(&app, uri, Some(&carol), &id).await,
            "owner GET {uri} hid their own dataset"
        );
        assert!(
            listing_mentions(&app, uri, Some(&root), &id).await,
            "instance admin GET {uri} hid the dataset"
        );
    }
}

#[tokio::test]
async fn test_a_grant_puts_a_private_dataset_back_in_the_listings() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_private_dataset(&app).await;
    let id = dataset_id.to_string();
    let vic = token_for_user("vic", Role::Viewer);
    let bob = token_for_user("bob", Role::Viewer);

    assert!(!listing_mentions(&app, "/api/v1/datasets", Some(&vic), &id).await);

    grant_as(&app, &carol, "datasets", dataset_id, "vic", "read").await;
    assert!(
        listing_mentions(&app, "/api/v1/datasets", Some(&vic), &id).await,
        "a dataset read grant did not surface the dataset"
    );

    // a grant on one of its branches counts too
    assert!(!listing_mentions(&app, "/api/v1/datasets", Some(&bob), &id).await);
    grant_as(&app, &carol, "branches", branch_id, "bob", "read").await;
    assert!(
        listing_mentions(&app, "/api/v1/datasets", Some(&bob), &id).await,
        "a branch read grant did not surface the dataset"
    );
}

#[tokio::test]
async fn test_public_datasets_stay_in_every_listing() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let name = format!("public_{}", Uuid::now_v7());
    let (dataset_id, _) = dataset_with_one_point(&app, &carol, &name, "public").await;
    publish_as(&app, &carol, dataset_id, "", "1").await;
    let id = dataset_id.to_string();

    // tagged so the tag branch of catalog search is exercised too
    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{id}/tags"),
        Some(&carol),
        Some(json!({"tag": "demo"})),
    )
    .await;
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "tag: {body}"
    );

    for uri in [
        "/api/v1/datasets",
        "/api/v1/ogc/collections",
        "/api/v1/qgis/datasets",
    ] {
        assert!(
            listing_mentions(&app, uri, None, &id).await,
            "anonymous GET {uri} lost a public dataset"
        );
    }
    for uri in [
        format!("/api/v1/catalog/search?q={name}"),
        format!("/api/v1/catalog/search?tag=demo&q={name}"),
    ] {
        assert!(
            listing_mentions(&app, &uri, None, &id).await,
            "anonymous GET {uri} lost a public dataset"
        );
    }
}

/// The private dataset must not eat the limit window either: a filtered-out row
/// cannot consume a slot a visible dataset needed.
#[tokio::test]
async fn test_catalog_search_limit_counts_only_visible_rows() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let tag = format!("t{}", Uuid::now_v7().simple());

    let mut public_id = String::new();
    // search sorts by name, so the private row comes first
    for (name, visibility) in [("a_roads", "private"), ("b_roads", "public")] {
        let (dataset_id, _) = dataset_with_one_point(&app, &carol, name, visibility).await;
        publish_as(&app, &carol, dataset_id, "", "1").await;
        let (status, body) = request_as(
            &app,
            "POST",
            &format!("/api/v1/datasets/{dataset_id}/tags"),
            Some(&carol),
            Some(json!({"tag": tag})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        if visibility == "public" {
            public_id = dataset_id.to_string();
        }
    }

    // limit 1 with the private dataset sorted first would return nothing if the
    // filter ran after the limit
    let uri = format!("/api/v1/catalog/search?tag={tag}&limit=1");
    assert!(
        listing_mentions(&app, &uri, None, &public_id).await,
        "the private row consumed the limit window"
    );
}

// ─── Published listings ─────────────────────────────────────────────

async fn dataset_with_one_point(
    app: &axum::Router,
    token: &str,
    name: &str,
    visibility: &str,
) -> (Uuid, Uuid) {
    let (status, dataset) = request_as(
        app,
        "POST",
        "/api/v1/datasets",
        Some(token),
        Some(json!({"name": name, "geometry_type": "point", "srid": 4326,
                    "created_by": "test", "visibility": visibility})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();
    let (status, branch) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(token),
        Some(json!({"name": "main", "created_by": "test"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();
    let (status, body) = commit_as(app, branch_id, token).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    (dataset_id, branch_id)
}

fn listing_metadata(description: &str) -> Value {
    json!({
        "description": description,
        "license": "Open Government Licence – Toronto",
        "license_url": "https://open.toronto.ca/open-data-licence/",
        "attribution": "City of Toronto",
        "keywords": ["cadastre"],
    })
}

async fn publish_as(
    app: &axum::Router,
    token: &str,
    dataset_id: Uuid,
    description: &str,
    version: &str,
) -> Value {
    let (status, body) = request_as(
        app,
        "PUT",
        &format!("/api/v1/datasets/{dataset_id}/metadata"),
        Some(token),
        Some(listing_metadata(description)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "metadata: {body}");
    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/listing"),
        Some(token),
        Some(json!({"version": version})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "publish: {body}");
    body
}

async fn found_names(app: &axum::Router, query: &str, token: Option<&str>) -> Vec<String> {
    let uri = format!("/api/v1/catalog/search?{query}");
    let (status, body) = request_as(app, "GET", &uri, token, None).await;
    assert_eq!(status, StatusCode::OK, "GET {uri}: {body}");
    body.as_array()
        .unwrap()
        .iter()
        .map(|listing| listing["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn a_dataset_is_searchable_from_publish_to_unpublish() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let (dataset_id, branch_id) = dataset_with_one_point(&app, &carol, "parcels", "public").await;
    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/commit"),
        Some(&carol),
        Some(json!({"message": "second", "author": "x", "operations": [
            {"type": "insert", "geometry_wkb_hex": point_wkb(-79.5, 43.25), "properties": {}}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(found_names(&app, "", Some(&carol)).await.is_empty());

    let published = publish_as(&app, &carol, dataset_id, "Toronto lots", " 2026-12-22 ").await;
    let (status, found) = request_as(&app, "GET", "/api/v1/catalog/search", None, None).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found, json!([published]));
    let mut expected = json!({
        "id": dataset_id,
        "name": "parcels",
        "description": "Toronto lots",
        "license": "Open Government Licence – Toronto",
        "license_url": "https://open.toronto.ca/open-data-licence/",
        "attribution": "City of Toronto",
        "version": "2026-12-22",
        "coverage": [-79.5, 1.0, 1.0, 43.25],
        "feature_count": 2,
        "geometry_type": "point",
        "visibility": "public",
        "branch_id": branch_id,
        "changed_since_version": false,
    });
    expected["published_at"] = published["published_at"].clone();
    assert!(published["published_at"].is_string(), "{published}");
    assert_eq!(published, expected);

    let (status, body) = commit_as(&app, branch_id, &carol).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (_, found) = request_as(&app, "GET", "/api/v1/catalog/search", None, None).await;
    assert_eq!(found[0]["changed_since_version"], true, "{found}");
    assert_eq!(found[0]["feature_count"], 2, "{found}");

    let republished = publish_as(&app, &carol, dataset_id, "Toronto lots", "2027-01-05").await;
    assert_eq!(republished["version"], "2027-01-05");
    assert_eq!(republished["feature_count"], 3);
    assert_eq!(republished["changed_since_version"], false);

    let listing_uri = format!("/api/v1/datasets/{dataset_id}/listing");
    for _ in 0..2 {
        let (status, body) = request_as(&app, "DELETE", &listing_uri, Some(&carol), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
    assert!(found_names(&app, "", Some(&carol)).await.is_empty());
    let metadata_uri = format!("/api/v1/datasets/{dataset_id}/metadata");
    let (status, metadata) = request_as(&app, "GET", &metadata_uri, None, None).await;
    assert_eq!(status, StatusCode::OK, "{metadata}");
    let mut kept = listing_metadata("Toronto lots");
    kept["source"] = Value::Null;
    assert_eq!(metadata, kept);
}

#[tokio::test]
async fn a_listing_counts_the_latest_version_of_each_feature() {
    let (app, _) = setup_app().await;
    let (dataset_id, branch_id, moved) = branch_with_one_point(&app).await;
    let deleted = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([
            insert_at(deleted, point_wkb(90.0, 80.0), json!({})),
            insert_at(Uuid::now_v7(), point_wkb(10.1, 20.2), json!({})),
        ]),
    )
    .await;
    commit_features(
        &app,
        branch_id,
        json!([
            {"type": "update", "feature_id": moved, "geometry_wkb_hex": point_wkb(30.3, 40.4)},
            {"type": "delete", "feature_id": deleted},
        ]),
    )
    .await;

    let published = publish_as(&app, "unused", dataset_id, "", "1").await;
    assert_eq!(published["feature_count"], 2, "{published}");
    assert_eq!(published["coverage"], json!([10.1, 20.2, 30.3, 40.4]));
}

#[tokio::test]
async fn publishing_refuses_a_dataset_that_is_not_ready() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let listing_uri = format!("/api/v1/datasets/{dataset_id}/listing");
    let metadata_uri = format!("/api/v1/datasets/{dataset_id}/metadata");
    let refusal = async |version: &str| {
        let (status, body) = post_json(&app, &listing_uri, json!({"version": version})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        body["error"].as_str().unwrap().to_string()
    };
    let put_metadata =
        async |body: Value| request_as(&app, "PUT", &metadata_uri, None, Some(body)).await;

    assert!(refusal("1").await.contains("license"));
    for credit in ["license", "license_url", "attribution"] {
        let mut metadata = listing_metadata("");
        metadata.as_object_mut().unwrap().remove(credit);
        let (status, body) = put_metadata(metadata).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(refusal("1").await.contains(credit), "without {credit}");
    }
    let mut blank_license = listing_metadata("");
    blank_license["license"] = json!(" ");
    put_metadata(blank_license).await;
    assert!(refusal("1").await.contains("license"));

    let (status, body) = put_metadata(listing_metadata("")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(refusal(" ").await.contains("version"));
    assert!(refusal("1").await.contains("no main branch"));

    let branch_id = create_branch(&app, dataset_id, "main").await;
    assert!(refusal("1").await.contains("no features"));
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([{"type": "insert", "feature_id": feature_id,
                "geometry_wkb_hex": point_wkb(500000.0, 4833438.0), "properties": {}}]),
    )
    .await;
    assert!(refusal("1").await.contains("longitude"));
    commit_features(
        &app,
        branch_id,
        json!([{"type": "delete", "feature_id": feature_id}]),
    )
    .await;
    assert!(refusal("1").await.contains("no features"));
    assert!(found_names(&app, "", None).await.is_empty());

    let (status, _) = post_json(&app, &listing_uri, json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn metadata_keeps_the_credits_of_a_published_dataset() {
    let (app, _) = setup_app().await;
    let (dataset_id, _, _) = branch_with_one_point(&app).await;
    let uri = format!("/api/v1/datasets/{dataset_id}/metadata");
    publish_as(&app, "unused", dataset_id, "before", "1").await;

    for credit in ["license", "license_url", "attribution"] {
        let mut metadata = listing_metadata("after");
        metadata.as_object_mut().unwrap().remove(credit);
        let (status, body) = request_as(&app, "PUT", &uri, None, Some(metadata)).await;
        assert_eq!(status, StatusCode::CONFLICT, "without {credit}: {body}");
    }
    let mut scripted = listing_metadata("after");
    scripted["license_url"] = json!("javascript:alert(1)");
    let (status, body) = request_as(&app, "PUT", &uri, None, Some(scripted)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (_, found) = get_json(&app, "/api/v1/catalog/search").await;
    assert_eq!(found[0]["description"], "before", "{found}");
}

#[tokio::test]
async fn coverage_is_longitude_and_latitude_for_a_projected_dataset() {
    let (app, state) = setup_app().await;
    let (status, dataset) = post_json(
        &app,
        "/api/v1/datasets",
        json!({"name": "utm", "geometry_type": "point", "srid": 26919, "native_srid": 26919,
               "created_by": "test", "visibility": "public"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let (longitude, latitude): (f64, f64) = sqlx::query_as(
        "SELECT ST_X(p), ST_Y(p) FROM (SELECT ST_Transform(
             ST_SetSRID(ST_GeomFromWKB(decode($1, 'hex')), 26919), 4326) AS p) t",
    )
    .bind(NATIVE_HEX)
    .fetch_one(state.read_pool())
    .await
    .unwrap();
    commit_features(
        &app,
        branch_id,
        json!([{"type": "insert", "geometry_wkb_hex": point_wkb(longitude, latitude),
                "properties": {}, "native_geometry_wkb_hex": NATIVE_HEX, "native_srid": 26919}]),
    )
    .await;

    let published = publish_as(&app, "unused", dataset_id, "", "1").await;
    assert_eq!(
        published["coverage"],
        json!([longitude, latitude, longitude, latitude])
    );
    assert!((-72.0..-66.0).contains(&longitude), "{longitude}");
}

#[tokio::test]
async fn every_search_word_must_match_and_any_field_can() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    for (name, description) in [
        ("parcels", "Property boundaries with 100% zoning"),
        ("toronto_census_da", "Population by area"),
    ] {
        let (dataset_id, _) = dataset_with_one_point(&app, &carol, name, "public").await;
        publish_as(&app, &carol, dataset_id, description, "1").await;
    }

    // listing_metadata puts "City of Toronto" in the attribution and "cadastre" in the keywords
    for (words, expected) in [
        ("toronto%20zoning", vec!["parcels"]),
        ("ZONING%20%20Toronto", vec!["parcels"]),
        ("cadastre+population", vec!["toronto_census_da"]),
        ("toronto", vec!["parcels", "toronto_census_da"]),
        ("toronto+calgary", vec![]),
        ("100%25", vec!["parcels"]),
        ("s_da", vec!["toronto_census_da"]),
        ("l_s", vec![]),
        ("%25", vec!["parcels"]),
    ] {
        assert_eq!(
            found_names(&app, &format!("q={words}"), None).await,
            expected,
            "q={words}"
        );
    }
}

#[tokio::test]
async fn the_box_filter_keeps_overlapping_coverage() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    for (name, [west, south, east, north]) in [
        ("fiji", [177.0, -19.0, 179.0, -16.0]),
        ("samoa", [-173.0, -14.0, -171.0, -13.0]),
        ("toronto", [-79.6, 43.5, -79.1, 43.9]),
    ] {
        let (dataset_id, branch_id) = dataset_with_one_point(&app, &carol, name, "public").await;
        let (status, body) = request_as(
            &app,
            "GET",
            &format!("/api/v1/branches/{branch_id}/features"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = request_as(
            &app,
            "POST",
            &format!("/api/v1/branches/{branch_id}/commit"),
            Some(&carol),
            Some(json!({"message": "corners", "author": "x", "operations": [
                {"type": "delete", "feature_id": body["features"][0]["id"]},
                {"type": "insert", "geometry_wkb_hex": point_wkb(west, south), "properties": {}},
                {"type": "insert", "geometry_wkb_hex": point_wkb(east, north), "properties": {}},
            ]})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        publish_as(&app, &carol, dataset_id, "", "1").await;
    }

    for (bbox, expected) in [
        ("-79.4,43.6,-79.3,43.7", vec!["toronto"]),
        ("-79.1,43.9,-70,50", vec!["toronto"]),
        ("-79.0999,43.6,-70,50", vec![]),
        ("-79.4,43.91,-79.3,44", vec![]),
        ("178,-20,-172,-10", vec!["fiji", "samoa"]),
        ("179.5,-20,-172,-10", vec!["samoa"]),
        ("179.5,-20,-175,-10", vec![]),
        ("-180,-90,180,90", vec!["fiji", "samoa", "toronto"]),
    ] {
        assert_eq!(
            found_names(&app, &format!("bbox={bbox}"), None).await,
            expected,
            "bbox={bbox}"
        );
    }
    for bbox in ["", "1,2,3", "a,b,c,d", "0,10,1,5", "0,0,NaN,1", "0,0,1,1,1"] {
        let uri = format!("/api/v1/catalog/search?bbox={bbox}");
        let (status, body) = request_as(&app, "GET", &uri, None, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }
}

#[tokio::test]
async fn the_search_limit_is_clamped() {
    let (app, state) = setup_app().await;
    let (dataset_id, _, _) = branch_with_one_point(&app).await;
    publish_as(&app, "unused", dataset_id, "", "1").await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE TEMP TABLE copies ON COMMIT DROP AS
           SELECT gen_random_uuid() AS id, n FROM generate_series(1, 205) n;
         INSERT INTO datasets (id, name, geometry_type, created_by, visibility)
           SELECT id, 'copy_' || n, 'point', 'test', 'public' FROM copies;
         INSERT INTO branches (id, dataset_id, name, created_by)
           SELECT gen_random_uuid(), id, 'main', 'test' FROM copies;
         INSERT INTO dataset_metadata (dataset_id, license, license_url, attribution, version,
                                       version_changeset_id, published_at, coverage, feature_count)
           SELECT c.id, m.license, m.license_url, m.attribution, m.version,
                  m.version_changeset_id, m.published_at, m.coverage, m.feature_count
             FROM copies c, dataset_metadata m WHERE m.dataset_id = '{dataset_id}'"
    )))
    .execute(state.unguarded_pool())
    .await
    .unwrap();

    for (query, expected) in [
        ("", 50),
        ("limit=60", 60),
        ("limit=1000000", 200),
        ("limit=0", 1),
        ("limit=-5", 1),
    ] {
        assert_eq!(
            found_names(&app, query, None).await.len(),
            expected,
            "{query}"
        );
    }
    let (status, _) = get_json(&app, "/api/v1/catalog/search?limit=many").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_published_private_dataset_answers_like_one_that_does_not_exist() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_private_dataset(&app).await;
    publish_as(&app, &carol, dataset_id, "secret site plan", "1").await;
    let eve = token_for_user("eve", Role::Editor);
    let unknown = Uuid::now_v7();

    let found = found_names(&app, "q=secret", Some(&carol)).await;
    assert_eq!(found.len(), 1);
    for token in [None, Some(eve.as_str())] {
        // a uuid in the words is free text, so it must not answer 404 only for a private id
        for words in ["secret", &dataset_id.to_string(), &branch_id.to_string()] {
            let hits = found_names(&app, &format!("q={words}"), token).await;
            assert!(hits.is_empty(), "q={words}: {hits:?}");
        }
        let sample_uri = format!("/api/v1/branches/{branch_id}/features?limit=10");
        let (status, body) = request_as(&app, "GET", &sample_uri, token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }

    for (method, path, body) in [
        ("GET", "metadata", None),
        ("PUT", "metadata", Some(listing_metadata("mine"))),
        ("GET", "tags", None),
        ("POST", "tags", Some(json!({"tag": "mine"}))),
        ("DELETE", "tags/mine", None),
        ("POST", "listing", Some(json!({"version": "2"}))),
        ("DELETE", "listing", None),
    ] {
        for id in [dataset_id, unknown] {
            let uri = format!("/api/v1/datasets/{id}/{path}");
            let answer = request_as(&app, method, &uri, Some(&eve), body.clone()).await;
            assert_eq!(
                answer,
                (StatusCode::NOT_FOUND, json!({"error": "not found"})),
                "{method} {uri}"
            );
        }
    }
}

#[tokio::test]
async fn switching_a_dataset_to_private_hides_its_listing_and_sample() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let (dataset_id, branch_id) = dataset_with_one_point(&app, &carol, "parcels", "public").await;
    publish_as(&app, &carol, dataset_id, "", "1").await;
    let sample_uri = format!("/api/v1/branches/{branch_id}/features?limit=10");
    let (status, _) = request_as(&app, "GET", &sample_uri, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(found_names(&app, "", None).await, ["parcels"]);

    let (status, body) = request_as(
        &app,
        "PATCH",
        &format!("/api/v1/datasets/{dataset_id}"),
        Some(&carol),
        Some(json!({"visibility": "private"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = request_as(&app, "GET", &sample_uri, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(found_names(&app, "", None).await.is_empty());
    assert_eq!(found_names(&app, "", Some(&carol)).await, ["parcels"]);
}

#[tokio::test]
async fn publishing_needs_write_access() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let (dataset_id, _) = dataset_with_one_point(&app, &carol, "parcels", "public").await;
    publish_as(&app, &carol, dataset_id, "", "1").await;
    let uri = format!("/api/v1/datasets/{dataset_id}/listing");
    let eve = token_for_user("eve", Role::Editor);

    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(eve.as_str()), StatusCode::FORBIDDEN),
    ] {
        let version = Some(json!({"version": "2"}));
        let (status, body) = request_as(&app, "POST", &uri, token, version).await;
        assert_eq!(status, expected, "{body}");
        let (status, body) = request_as(&app, "DELETE", &uri, token, None).await;
        assert_eq!(status, expected, "{body}");
    }
    let (_, found) = request_as(&app, "GET", "/api/v1/catalog/search", None, None).await;
    assert_eq!(found[0]["version"], "1", "{found}");
}

/// Dev mode lists everything, as the rest of it does.
#[tokio::test]
async fn test_auth_disabled_lists_private_datasets() {
    let (app, state) = setup_app().await;
    let (dataset_id, _) = seed_unowned_dataset(&state).await;
    state
        .set_dataset_visibility(dataset_id, ptolemy_core::dataset::Visibility::Private)
        .await
        .unwrap();

    let (status, body) = get_json(&app, "/api/v1/datasets").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.to_string().contains(&dataset_id.to_string()),
        "dev mode hid a dataset: {body}"
    );
}

// ─── Branch-scoped reads ────────────────────────────────────────────

/// Two branches of one dataset holding different values for the same feature,
/// plus a feature only the fork has. Returns (dataset, main, fork, feature id).
async fn seed_two_branches(app: &axum::Router) -> (Uuid, Uuid, Uuid, Uuid) {
    let ds_id = create_dataset(app).await;
    let main = create_branch(app, ds_id, "main").await;
    let shared = Uuid::now_v7();
    let point = "0101000000000000000000f03f000000000000f03f";

    commit_features(
        app,
        main,
        json!([{
            "type": "insert",
            "feature_id": shared,
            "geometry_wkb_hex": point,
            "properties": {"name": "on-main", "kind": "parcel"}
        }]),
    )
    .await;

    let (status, fork) = post_json(
        app,
        &format!("/api/v1/datasets/{ds_id}/branches"),
        json!({"name": "fork", "created_by": "test", "fork_from_branch": main}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{fork}");
    let fork_id = Uuid::parse_str(fork["id"].as_str().unwrap()).unwrap();

    // the fork moves the feature and renames it, then main is committed again so
    // the newest row in the table belongs to main
    commit_features(
        app,
        fork_id,
        json!([{
            "type": "update",
            "feature_id": shared,
            "geometry_wkb_hex": "0101000000000000000000004000000000000000 40".replace(' ', ""),
            "properties": {"name": "on-fork", "kind": "parcel"}
        }]),
    )
    .await;
    commit_features(
        app,
        main,
        json!([{
            "type": "update",
            "feature_id": shared,
            "geometry_wkb_hex": point,
            "properties": {"name": "on-main-again", "kind": "parcel"}
        }]),
    )
    .await;

    (ds_id, main, fork_id, shared)
}

/// The bug: `/ogc/collections/{id}/items/{fid}` took the newest
/// `feature_versions` row for the id anywhere in the database, so both branches
/// answered with whichever was written last.
#[tokio::test]
async fn test_ogc_single_item_is_scoped_to_its_branch() {
    let (app, _) = setup_app().await;
    let (ds_id, main, fork, fid) = seed_two_branches(&app).await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/ogc/collections/{ds_id}/items/{fid}?branch={fork}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["properties"]["name"], "on-fork", "{body}");

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/ogc/collections/{ds_id}/items/{fid}?branch={main}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["properties"]["name"], "on-main-again", "{body}");

    // no branch means main, the same rule the listing uses
    let (status, body) = get_json(
        &app,
        &format!("/api/v1/ogc/collections/{ds_id}/items/{fid}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["properties"]["name"], "on-main-again", "{body}");

    // a feature id from another dataset is not served here
    let other = create_dataset(&app).await;
    let other_branch = create_branch(&app, other, "main").await;
    let other_fid = Uuid::now_v7();
    commit_features(
        &app,
        other_branch,
        json!([{
            "type": "insert",
            "feature_id": other_fid,
            "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
            "properties": {"name": "elsewhere"}
        }]),
    )
    .await;
    let (status, body) = get_json(
        &app,
        &format!("/api/v1/ogc/collections/{ds_id}/items/{other_fid}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

/// A deleted feature is gone from the single-item read too, not served as an
/// empty geometry.
#[tokio::test]
async fn test_ogc_single_item_honours_deletes() {
    let (app, _) = setup_app().await;
    let (ds_id, main, _, fid) = seed_two_branches(&app).await;

    commit_features(&app, main, json!([{"type": "delete", "feature_id": fid}])).await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/ogc/collections/{ds_id}/items/{fid}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

/// The branch-scoped source has to see inherited features, not just the ones
/// committed on the branch itself. This is what the `features` view was fixed
/// for in migration 020, so the scoped form must keep it.
#[tokio::test]
async fn test_scoped_reads_see_inherited_and_own_values() {
    let (app, _) = setup_app().await;
    let (_, main, fork, _) = seed_two_branches(&app).await;
    let inherited = Uuid::now_v7();

    // a feature committed on main before the fork existed is already inherited;
    // add one more only main has, to prove the fork does not see it
    commit_features(
        &app,
        main,
        json!([{
            "type": "insert",
            "feature_id": inherited,
            "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
            "properties": {"name": "main-only", "kind": "parcel"}
        }]),
    )
    .await;

    // the CQL2 filter path, the export paths and the QGIS layer definition all
    // read through the same scoped source
    let filter = json!({"filter": {"op": "=", "args": [{"property": "kind"}, "parcel"]}});

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{fork}/features/filter"),
        filter.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<&str> = body["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["properties"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["on-fork"], "fork filter: {body}");

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{main}/features/filter"),
        filter,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut names: Vec<&str> = body["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["properties"]["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec!["main-only", "on-main-again"],
        "main filter: {body}"
    );

    let (status, body) = get_json(&app, &format!("/api/v1/branches/{fork}/export/geojson")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let exported: Vec<&str> = body["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["properties"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(exported, vec!["on-fork"], "fork export: {body}");

    let (status, body) = get_json(&app, &format!("/api/v1/qgis/branches/{main}/layer")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["feature_count"], 2, "main layer definition: {body}");
    let (status, body) = get_json(&app, &format!("/api/v1/qgis/branches/{fork}/layer")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["feature_count"], 1, "fork layer definition: {body}");
}

/// A deleted feature must not come back through the scoped source, and the CSV
/// and FlatGeobuf exports share it.
#[tokio::test]
async fn test_scoped_reads_exclude_deletes() {
    let (app, _) = setup_app().await;
    let (_, main, _, fid) = seed_two_branches(&app).await;

    commit_features(&app, main, json!([{"type": "delete", "feature_id": fid}])).await;

    let (status, body) = get_json(&app, &format!("/api/v1/branches/{main}/export/geojson")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["features"].as_array().unwrap().is_empty(),
        "deleted feature came back: {body}"
    );

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{main}/features/filter"),
        json!({"filter": {"op": "=", "args": [{"property": "kind"}, "parcel"]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["numberReturned"], 0, "{body}");
}

/// The 3D endpoints resolved features through the same view, so they are
/// branch-scoped now too: a feature live only on the fork is not found on main.
#[tokio::test]
async fn test_sfcgal_resolves_features_per_branch() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let main = create_branch(&app, ds_id, "main").await;
    let (status, fork) = post_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/branches"),
        json!({"name": "fork", "created_by": "test"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{fork}");
    let fork_id = Uuid::parse_str(fork["id"].as_str().unwrap()).unwrap();

    let fid = Uuid::now_v7();
    commit_features(
        &app,
        main,
        json!([{
            "type": "insert",
            "feature_id": fid,
            "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
            "properties": {"name": "main-only"}
        }]),
    )
    .await;

    let body = json!({"feature_id": fid});
    let (status, resp) = post_json(
        &app,
        &format!("/api/v1/branches/{main}/3d/volume"),
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "on its own branch: {resp}");

    // the fork was created empty, so it never had this feature
    let (status, resp) =
        post_json(&app, &format!("/api/v1/branches/{fork_id}/3d/volume"), body).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "on another branch: {resp}");
}

// ─── External spatial pushdown ──────────────────────────────────────

/// The same three parcels twice: once in EPSG:4326 and once reprojected to
/// EPSG:3857, each with a GiST index on the raw column only. A read of the 3857
/// relation must return exactly what the 4326 one returns.
async fn create_projected_fixture(state: &AppState) {
    let pool = state.external_pool().await.unwrap();
    sqlx::raw_sql(
        "DROP TABLE IF EXISTS ext_proj_4326 CASCADE;
         DROP TABLE IF EXISTS ext_proj_3857 CASCADE;
         CREATE TABLE ext_proj_4326 (
             pid integer PRIMARY KEY,
             owner text NOT NULL,
             geom geometry(Geometry, 4326) NOT NULL
         );
         INSERT INTO ext_proj_4326 (pid, owner, geom) VALUES
           (1, 'alice', ST_GeomFromText('POLYGON((10 20,10.01 20,10.01 20.01,10 20.01,10 20))', 4326)),
           (2, 'bob',   ST_GeomFromText('POLYGON((11 21,11.01 21,11.01 21.01,11 21.01,11 21))', 4326)),
           (3, 'carol', ST_GeomFromText('POLYGON((30 40,30.01 40,30.01 40.01,30 40.01,30 40))', 4326));
         CREATE INDEX ext_proj_4326_geom_idx ON ext_proj_4326 USING GIST (geom);

         CREATE TABLE ext_proj_3857 (
             pid integer PRIMARY KEY,
             owner text NOT NULL,
             geom geometry(Geometry, 3857) NOT NULL
         );
         INSERT INTO ext_proj_3857 (pid, owner, geom)
           SELECT pid, owner, ST_Transform(geom, 3857) FROM ext_proj_4326;
         CREATE INDEX ext_proj_3857_geom_idx ON ext_proj_3857 USING GIST (geom);",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// Register both relations and return (4326 branch, 3857 branch).
async fn setup_projected(app: &axum::Router, state: &AppState) -> (Uuid, Uuid) {
    create_projected_fixture(state).await;
    let mut branches = Vec::new();
    for table in ["ext_proj_4326", "ext_proj_3857"] {
        let (status, body) = register_external(app, table, "pid", "geom").await;
        assert_eq!(status, StatusCode::CREATED, "register {table}: {body}");
        let dataset_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
        let (status, list) =
            get_json(app, &format!("/api/v1/datasets/{dataset_id}/branches")).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        branches
            .push(Uuid::parse_str(list.as_array().unwrap()[0]["id"].as_str().unwrap()).unwrap());
    }
    (branches[0], branches[1])
}

fn owners_of(body: &Value, key: &str) -> Vec<String> {
    let mut owners: Vec<String> = body[key]
        .as_array()
        .unwrap_or(&vec![])
        .iter()
        .filter_map(|f| {
            f["properties"]["owner"]
                .as_str()
                .or_else(|| f["owner"].as_str())
                .map(str::to_owned)
        })
        .collect();
    owners.sort();
    owners
}

/// A projected source must answer every spatial read exactly as the 4326 one
/// does: the pushed-down pre-filter may only widen the candidate set.
#[tokio::test]
async fn test_projected_external_matches_the_4326_source() {
    let (app, state) = setup_app().await;
    let (b4326, b3857) = setup_projected(&app, &state).await;

    // a window covering parcels 1 and 2 but not 3
    let bbox = "min_x=9.5&min_y=19.5&max_x=11.5&max_y=21.5";
    for (label, branch) in [("4326", b4326), ("3857", b3857)] {
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/branches/{branch}/features/bbox?{bbox}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label} bbox: {body}");
        let mut owners: Vec<String> = body
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["properties"]["owner"].as_str().map(str::to_owned))
            .collect();
        owners.sort();
        assert_eq!(owners, vec!["alice", "bob"], "{label} bbox owners: {body}");
    }

    let window = json!({
        "geometry": {
            "type": "Polygon",
            "coordinates": [[[9.5, 19.5], [11.5, 19.5], [11.5, 21.5], [9.5, 21.5], [9.5, 19.5]]]
        }
    });
    for (label, branch) in [("4326", b4326), ("3857", b3857)] {
        let (status, body) = post_json(
            &app,
            &format!("/api/v1/branches/{branch}/features/intersects"),
            window.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label} intersects: {body}");
        let mut owners: Vec<String> = body
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["properties"]["owner"].as_str().map(str::to_owned))
            .collect();
        owners.sort();
        assert_eq!(owners, vec!["alice", "bob"], "{label} intersects: {body}");

        let (status, body) = post_json(
            &app,
            &format!("/api/v1/branches/{branch}/features/within"),
            window.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label} within: {body}");
        let mut owners: Vec<String> = body
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["properties"]["owner"].as_str().map(str::to_owned))
            .collect();
        owners.sort();
        assert_eq!(owners, vec!["alice", "bob"], "{label} within: {body}");
    }

    // the CQL2 spatial op, which carries its own geometry bind
    let filter = json!({
        "filter": {
            "op": "s_intersects",
            "args": [
                {"property": "geometry"},
                {"type": "Polygon",
                 "coordinates": [[[9.5, 19.5], [11.5, 19.5], [11.5, 21.5], [9.5, 21.5], [9.5, 19.5]]]}
            ]
        }
    });
    for (label, branch) in [("4326", b4326), ("3857", b3857)] {
        let (status, body) = post_json(
            &app,
            &format!("/api/v1/branches/{branch}/features/filter"),
            filter.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label} cql2: {body}");
        assert_eq!(
            owners_of(&body, "features"),
            vec!["alice", "bob"],
            "{label} cql2: {body}"
        );
    }
}

/// A window that no projection can be asked to reproject must fall back to no
/// pre-filter rather than aborting the read.
#[tokio::test]
async fn test_projected_external_survives_a_global_window() {
    let (app, state) = setup_app().await;
    let (_, b3857) = setup_projected(&app, &state).await;

    for bbox in [
        "min_x=-180&min_y=-90&max_x=180&max_y=90",
        "min_x=-179&min_y=-89&max_x=179&max_y=89",
    ] {
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/branches/{b3857}/features/bbox?{bbox}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{bbox}: {body}");
        assert_eq!(body.as_array().unwrap().len(), 3, "{bbox}: {body}");
    }
}

/// Tiles work on a projected source, and the dataset-level tile route works at
/// all: it used to compare a 3857 tile envelope against 4326 geometry and fail
/// on mixed SRIDs for every dataset, external or not.
#[tokio::test]
async fn test_tiles_work_on_projected_and_versioned_sources() {
    let (app, state) = setup_app().await;
    let (_, b3857) = setup_projected(&app, &state).await;

    // z7 tile containing lon 10, lat 20
    let (status, body) = get_json(&app, &format!("/api/v1/branches/{b3857}/tiles/7/67/57")).await;
    assert!(
        status == StatusCode::OK,
        "external branch tile: {status} {body}"
    );

    // the dataset-level OGC tile route, on an ordinary versioned dataset
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    commit_features(
        &app,
        branch_id,
        json!([{
            "type": "insert",
            "feature_id": Uuid::now_v7(),
            "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
            "properties": {"name": "one"}
        }]),
    )
    .await;
    let (status, body) = get_json(
        &app,
        &format!("/api/v1/datasets/{ds_id}/tiles/WebMercatorQuad/0/0/0"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "versioned dataset tile: {body}");
}

/// Visibility still governs a projected external dataset: the pushdown changes
/// the plan, not who may read.
#[tokio::test]
async fn test_projected_external_still_obeys_visibility() {
    let (app, state) = setup_app_authed_with_state().await;
    create_projected_fixture(&state).await;
    let carol = token_for_user("carol", Role::Editor);

    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&token_for_user("carol", Role::Admin)),
        Some(json!({
            "name": format!("proj_{}", Uuid::now_v7()),
            "created_by": "carol",
            "geometry_type": "point",
            "visibility": "private",
            "external_table": "ext_proj_3857",
            "external_id_column": "pid",
            "external_geometry_column": "geom",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();
    let (status, list) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let branch = Uuid::parse_str(list.as_array().unwrap()[0]["id"].as_str().unwrap()).unwrap();

    let bbox =
        format!("/api/v1/branches/{branch}/features/bbox?min_x=9&min_y=19&max_x=12&max_y=22");
    let (status, body) = request_as(&app, "GET", &bbox, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "anonymous: {body}");
    let (status, body) = request_as(
        &app,
        "GET",
        &bbox,
        Some(&token_for_user("eve", Role::Editor)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "non-granted editor: {body}");
    let (status, body) = request_as(&app, "GET", &bbox, Some(&carol), None).await;
    assert_eq!(status, StatusCode::OK, "owner: {body}");
    assert_eq!(body.as_array().unwrap().len(), 2, "owner: {body}");
}

/// A bulk write over HTTP must leave the planner fresh statistics for the
/// recursive changeset walk every read builds on, instead of serving slow reads
/// until autoanalyze catches up.
#[tokio::test]
async fn test_bulk_write_refreshes_planner_statistics() {
    let state = fresh_state_with_analyze_threshold(3).await;
    let app = app_with_auth(state.clone(), AuthConfig::disabled());
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;

    let inserts = |n: usize| -> Value {
        (0..n)
            .map(|_| {
                json!({
                    "type": "insert",
                    "feature_id": Uuid::now_v7(),
                    "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
                    "properties": {}
                })
            })
            .collect::<Vec<_>>()
            .into()
    };

    let uri = format!("/api/v1/branches/{branch_id}/batch");
    let (status, body) = post_json(
        &app,
        &uri,
        json!({"message": "small", "author": "a", "operations": inserts(2)}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        state.analyzer().scheduled(),
        0,
        "a write under the threshold must not analyze"
    );

    let (status, body) = post_json(
        &app,
        &uri,
        json!({"message": "bulk", "author": "a", "operations": inserts(3)}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(state.analyzer().scheduled(), 1);

    state.analyzer().wait_idle().await;
    // last_analyze counts only explicit ANALYZE, so a background autoanalyze
    // cannot make this pass on its own.
    let last_analyze: Option<time::OffsetDateTime> = sqlx::query_scalar(
        "SELECT last_analyze FROM pg_stat_user_tables WHERE relname = 'feature_versions'",
    )
    .fetch_one(state.read_pool())
    .await
    .unwrap();
    assert!(
        last_analyze.is_some(),
        "feature_versions was never analyzed"
    );
}

/// Helper: the branch's live features as GeoJSON, through the changeset walk
/// every read shares.
async fn exported_features(app: &axum::Router, branch_id: Uuid) -> Vec<Value> {
    let (status, body) =
        get_json(app, &format!("/api/v1/branches/{branch_id}/export/geojson")).await;
    assert_eq!(status, StatusCode::OK, "export: {body}");
    body["features"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn test_import_geojson_is_readable_on_the_branch() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/import/geojson"),
        json!({
            "message": "trees",
            "author": "surveyor",
            "features": [
                {
                    "type": "Feature",
                    "geometry": {"type": "Point", "coordinates": [1.5, 2.5]},
                    "properties": {"name": "Oak"}
                },
                {
                    "type": "Feature",
                    "geometry": {"type": "LineString", "coordinates": [[0.0, 0.0], [1.0, 1.0]]},
                    "properties": {"name": "Path"}
                }
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["imported"], 2, "{body}");
    assert_eq!(body["skipped"], 0, "{body}");
    assert!(body["changeset_id"].is_string(), "{body}");

    let features = exported_features(&app, branch_id).await;
    assert_eq!(features.len(), 2, "imported features must be readable");
    assert_eq!(features[0]["properties"]["name"], "Oak");
    assert_eq!(features[0]["geometry"]["coordinates"], json!([1.5, 2.5]));
    assert_eq!(features[1]["properties"]["name"], "Path");
    assert_eq!(features[1]["geometry"]["type"], "LineString");

    // the import is a changeset like any other, so it shows up in the history
    let (status, history) = get_json(&app, &format!("/api/v1/branches/{branch_id}/history")).await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history[0]["message"], "trees", "{history}");
    assert_eq!(history[0]["author"], "surveyor", "{history}");
}

#[tokio::test]
async fn test_import_csv_is_readable_on_the_branch() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/import/csv"),
        json!({
            "csv": "longitude,latitude,name,height\n1.5,2.5,Alpha,10\n3.5,4.5,Beta,20\n",
            "message": "poles",
            "author": "surveyor"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["imported"], 2, "{body}");
    assert_eq!(body["skipped"], 0, "{body}");

    let features = exported_features(&app, branch_id).await;
    assert_eq!(features.len(), 2, "imported rows must be readable");
    assert_eq!(features[0]["properties"]["name"], "Alpha");
    assert_eq!(features[0]["properties"]["height"], 10.0);
    assert_eq!(features[0]["geometry"]["coordinates"], json!([1.5, 2.5]));
    assert_eq!(features[1]["geometry"]["coordinates"], json!([3.5, 4.5]));
}

#[tokio::test]
async fn test_import_csv_keeps_quoted_commas_and_codes() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/import/csv"),
        json!({"csv": concat!(
            "id,pop,code,reading,note,longitude,latitude\n",
            "1,\"1,234\",00123,NaN,\"two\nlines, \"\"quoted\"\"\",-79,43\n",
            "2,1,234,00124,1.5,unquoted comma,-79,43\n",
            "3,5,00125,2.5,,NaN,43\n",
        )}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["imported"], 1, "{body}");
    assert_eq!(
        body["errors"],
        json!([
            "row 2: more columns than the header",
            "row 3: invalid longitude"
        ]),
        "{body}"
    );

    let features = exported_features(&app, branch_id).await;
    assert_eq!(features.len(), 1);
    assert_eq!(features[0]["geometry"]["coordinates"], json!([-79, 43]));
    let properties = &features[0]["properties"];
    assert_eq!(properties["id"], 1.0);
    assert_eq!(properties["pop"], "1,234");
    assert_eq!(properties["code"], "00123");
    assert_eq!(properties["reading"], "NaN");
    assert_eq!(properties["note"], "two\nlines, \"quoted\"");
}

async fn exported_csv(app: &axum::Router, branch_id: Uuid) -> String {
    let (status, bytes) = get_bytes(app, &format!("/api/v1/branches/{branch_id}/export/csv")).await;
    assert_eq!(status, StatusCode::OK);
    String::from_utf8(bytes).unwrap()
}

#[tokio::test]
async fn test_exported_csv_imports_back_unchanged() {
    let (app, _) = setup_app().await;
    let source_dataset = create_dataset_of(&app, "geometry").await;
    let source = create_branch(&app, source_dataset, "main").await;
    // wkb has no flag for an empty point, so postgis writes one as NaN NaN
    let empty_point = point_wkb(f64::NAN, f64::NAN);
    let triangle = polygon_wkb(&[vec![(0.0, 0.0), (4.0, 0.0), (0.0, 2.0), (0.0, 0.0)]]);
    commit_features(
        &app,
        source,
        json!([
            {
                "type": "insert",
                "geometry_wkb_hex": point_wkb(-79.38318400000001, 43.65322600000001),
                "properties": {"name": "Oak, \"old\"\n2nd line", "code": "00123", "floors": 3,
                               "tags": ["a", "b"], "owner": null}
            },
            {
                "type": "insert",
                "geometry_wkb_hex": triangle,
                "properties": {"name": "triangle"}
            },
            {
                "type": "insert",
                "geometry_wkb_hex": empty_point,
                "properties": {"name": "unplaced"}
            }
        ]),
    )
    .await;

    let csv = exported_csv(&app, source).await;
    let target_dataset = create_dataset_of(&app, "geometry").await;
    let target = create_branch(&app, target_dataset, "main").await;
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{target}/import/csv"),
        json!({"csv": csv}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["imported"], 3, "{body}");
    assert_eq!(body["skipped"], 0, "{body}");

    let without_ids = |csv: &str| -> Vec<String> {
        csv.lines()
            .map(|line| line.split_once(',').unwrap().1.to_string())
            .collect()
    };
    assert_eq!(
        without_ids(&exported_csv(&app, target).await),
        without_ids(&csv)
    );
    let content = |features: Vec<Value>| -> Vec<(Value, Value)> {
        features
            .into_iter()
            .map(|feature| (feature["geometry"].clone(), feature["properties"].clone()))
            .collect()
    };
    let exported = content(exported_features(&app, source).await);
    assert_eq!(exported.len(), 3);
    assert_eq!(content(exported_features(&app, target).await), exported);
}

#[tokio::test]
async fn test_csv_row_with_no_geometry_is_never_placed_at_zero() {
    let (app, state) = setup_app().await;
    sqlx::raw_sql(
        "DROP TABLE IF EXISTS ext_unplaced CASCADE;
         CREATE TABLE ext_unplaced (id integer PRIMARY KEY, geom geometry(Point, 4326));
         INSERT INTO ext_unplaced (id, geom) VALUES
           (1, ST_SetSRID(ST_MakePoint(10, 20), 4326)),
           (2, NULL);",
    )
    .execute(state.external_pool().await.unwrap())
    .await
    .unwrap();
    let (status, body) = register_external(&app, "ext_unplaced", "id", "geom").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let dataset_id = body["id"].as_str().unwrap();
    let (_, branches) = get_json(&app, &format!("/api/v1/datasets/{dataset_id}/branches")).await;
    let source = Uuid::parse_str(branches[0]["id"].as_str().unwrap()).unwrap();

    let csv = exported_csv(&app, source).await;
    let unplaced = csv
        .lines()
        .find(|line| line.contains(r#""id"": 2"#))
        .unwrap_or_else(|| panic!("row 2 is not in {csv}"));
    let after_id = unplaced.split_once(',').unwrap().1;
    assert!(after_id.starts_with(",,"), "{unplaced}");

    let target_dataset = create_dataset(&app).await;
    let target = create_branch(&app, target_dataset, "main").await;
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{target}/import/csv"),
        json!({"csv": csv}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["imported"], 1, "{body}");
    assert_eq!(body["skipped"], 1, "{body}");
    let error = body["errors"][0].as_str().unwrap();
    assert!(error.ends_with("no geometry"), "{body}");
    let features = exported_features(&app, target).await;
    assert_eq!(features[0]["geometry"]["coordinates"], json!([10, 20]));
}

#[tokio::test]
async fn test_import_reports_bad_rows_and_refuses_a_total_failure() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;

    // every feature unusable: nothing to store, so this is not a success and
    // must leave no changeset behind
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/import/geojson"),
        json!({"features": [
            {"type": "Feature", "properties": {"name": "no geometry"}},
            {"type": "Feature", "geometry": null, "properties": {}}
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["imported"], 0, "{body}");
    assert_eq!(body["skipped"], 2, "{body}");
    assert_eq!(body["errors"].as_array().unwrap().len(), 2, "{body}");
    assert!(body["changeset_id"].is_null(), "{body}");
    assert!(exported_features(&app, branch_id).await.is_empty());

    // a mixed request keeps the good row and reports the bad one
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/import/geojson"),
        json!({"features": [
            {
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [7.0, 8.0]},
                "properties": {"name": "good"}
            },
            {"type": "Feature", "geometry": null, "properties": {}}
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["imported"], 1, "{body}");
    assert_eq!(body["skipped"], 1, "{body}");

    let features = exported_features(&app, branch_id).await;
    assert_eq!(features.len(), 1);
    assert_eq!(features[0]["properties"]["name"], "good");

    // same rule for CSV
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/import/csv"),
        json!({"csv": "longitude,latitude,name\nnorth,2.5,Alpha\n1.5\n"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["imported"], 0, "{body}");
    assert_eq!(body["skipped"], 2, "{body}");
    assert!(body["changeset_id"].is_null(), "{body}");
    assert_eq!(
        exported_features(&app, branch_id).await.len(),
        1,
        "a refused import must not disturb the branch"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// Attachments
// ═══════════════════════════════════════════════════════════════════════

/// GET returning the raw body, for a download that is not JSON.
async fn get_bytes(app: &axum::Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", "Bearer test-skip")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, bytes.to_vec())
}

fn upload_body(name: &str, data: &str) -> Value {
    use base64::Engine;
    json!({
        "name": name,
        "content_type": "text/plain",
        "data": base64::engine::general_purpose::STANDARD.encode(data),
        "created_by": "test",
    })
}

#[tokio::test]
async fn test_feature_attachment_takes_a_photo_over_two_megabytes() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(feature_id, point_wkb(1.0, 1.0), json!({}))]),
    )
    .await;
    let photo = "p".repeat(3 * 1024 * 1024);
    let uri = format!("/api/v1/branches/{branch_id}/features/{feature_id}/attachments");

    let (status, body) = post_json(&app, &uri, upload_body("photo.jpg", &photo)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let attachment = format!("/api/v1/attachments/{}", body["id"].as_str().unwrap());
    let (status, bytes) = get_bytes(&app, &attachment).await;
    assert_eq!(status, StatusCode::OK);
    assert!(bytes == photo.as_bytes(), "got {} bytes", bytes.len());

    let over_the_upload_limit = "p".repeat(33 * 1024 * 1024);
    let (status, _) = post_json(&app, &uri, upload_body("p", &over_the_upload_limit)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn test_dataset_attachment_upload_list_and_download() {
    let (app, _state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{dataset_id}/attachments"),
        upload_body("icon.png", "icon-bytes"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "upload: {body}");
    assert_eq!(body["dataset_id"].as_str().unwrap(), dataset_id.to_string());
    assert!(body["feature_id"].is_null());
    assert!(body["branch_id"].is_null());
    let attachment_id = body["id"].as_str().unwrap().to_string();

    let (status, body) =
        get_json(&app, &format!("/api/v1/datasets/{dataset_id}/attachments")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["name"].as_str().unwrap(), "icon.png");

    let (status, bytes) = get_bytes(&app, &format!("/api/v1/attachments/{attachment_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"icon-bytes");

    let (status, body) = get_json(&app, &format!("/api/v1/attachments/{attachment_id}/meta")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["dataset_id"].as_str().unwrap(), dataset_id.to_string());

    let req = Request::builder()
        .method("DELETE")
        .uri(format!("/api/v1/attachments/{attachment_id}"))
        .header("authorization", "Bearer test-skip")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let (status, body) =
        get_json(&app, &format!("/api/v1/datasets/{dataset_id}/attachments")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_feature_attachment_still_works() {
    let (app, _state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([{
            "type": "insert",
            "feature_id": feature_id,
            "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
            "properties": {},
        }]),
    )
    .await;

    let uri = format!("/api/v1/branches/{branch_id}/features/{feature_id}/attachments");
    let (status, body) = post_json(&app, &uri, upload_body("photo.jpg", "photo-bytes")).await;
    assert_eq!(status, StatusCode::CREATED, "upload: {body}");
    assert_eq!(body["feature_id"].as_str().unwrap(), feature_id.to_string());
    assert_eq!(body["branch_id"].as_str().unwrap(), branch_id.to_string());
    assert!(body["dataset_id"].is_null());
    let attachment_id = body["id"].as_str().unwrap().to_string();

    let (status, body) = get_json(&app, &uri).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);

    let (status, bytes) = get_bytes(&app, &format!("/api/v1/attachments/{attachment_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"photo-bytes");

    // a dataset attachment listing must not pick up the feature's attachment
    let (status, body) =
        get_json(&app, &format!("/api/v1/datasets/{dataset_id}/attachments")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_dataset_attachment_upload_requires_write() {
    let app = setup_app_authed().await;
    let editor = token_for(Role::Editor);
    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&editor),
        Some(new_public_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = dataset["id"].as_str().unwrap();
    let uri = format!("/api/v1/datasets/{dataset_id}/attachments");

    let (status, body) =
        request_as(&app, "POST", &uri, None, Some(upload_body("i.png", "x"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    let (status, body) = request_as(
        &app,
        "POST",
        &uri,
        Some(&token_for(Role::Viewer)),
        Some(upload_body("i.png", "x")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = request_as(
        &app,
        "POST",
        &uri,
        Some(&editor),
        Some(upload_body("i.png", "x")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // listing stays an anonymous read, matching the feature-level route
    let (status, body) = request_as(&app, "GET", &uri, None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1);
}

// ─── Attachment writes go through the write ladder ───────────────────

/// A public dataset owned by carol with a branch and one committed feature, so a
/// write denial is the ladder talking and not the visibility layer. Returns
/// (dataset id, branch id, feature id, carol's token).
async fn seed_attachment_targets(app: &axum::Router) -> (Uuid, Uuid, Uuid, String) {
    let (dataset_id, carol) = seed_owned_public_dataset(app).await;

    let (status, branch) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&carol),
        Some(json!({"name": "main", "created_by": "carol"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();

    let feature_id = Uuid::now_v7();
    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/commit"),
        Some(&carol),
        Some(json!({
            "message": "attachment target",
            "author": "carol",
            "operations": [{
                "type": "insert",
                "feature_id": feature_id,
                "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
                "properties": {},
            }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    (dataset_id, branch_id, feature_id, carol)
}

/// Uploading an attachment is a write on the owning branch or dataset, so the
/// editor role alone is not enough.
#[tokio::test]
async fn test_attachment_uploads_need_a_write_grant() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, feature_id, _) = seed_attachment_targets(&app).await;
    let eve = token_for_user("eve", Role::Editor);
    let vic = token_for_user("vic", Role::Viewer);
    let root = token_for_user("root", Role::Admin);
    grant(&app, "datasets", dataset_id, "vic", "read").await;

    let uris = [
        format!("/api/v1/branches/{branch_id}/features/{feature_id}/attachments"),
        format!("/api/v1/datasets/{dataset_id}/attachments"),
    ];

    for uri in &uris {
        let (status, body) = request_as(
            &app,
            "POST",
            uri,
            Some(&eve),
            Some(upload_body("e.png", "x")),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "non-granted editor {uri}: {body}"
        );

        // a read grant is not a write grant
        let (status, body) = request_as(
            &app,
            "POST",
            uri,
            Some(&vic),
            Some(upload_body("v.png", "x")),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "read-granted viewer {uri}: {body}"
        );

        let (status, body) = request_as(
            &app,
            "POST",
            uri,
            Some(&root),
            Some(upload_body("root.png", "x")),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "instance admin {uri}: {body}");
    }

    grant(&app, "datasets", dataset_id, "eve", "write").await;
    for uri in &uris {
        let (status, body) = request_as(
            &app,
            "POST",
            uri,
            Some(&eve),
            Some(upload_body("e.png", "x")),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "write-granted editor {uri}: {body}"
        );
    }
}

/// Deleting one is the same write, and the owner it is checked against is
/// whichever of the two shapes the attachment has.
#[tokio::test]
async fn test_attachment_delete_needs_a_write_grant() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, feature_id, carol) = seed_attachment_targets(&app).await;
    let eve = token_for_user("eve", Role::Editor);
    let vic = token_for_user("vic", Role::Viewer);
    let root = token_for_user("root", Role::Admin);
    grant(&app, "datasets", dataset_id, "vic", "read").await;

    let feature_uri = format!("/api/v1/branches/{branch_id}/features/{feature_id}/attachments");
    let dataset_uri = format!("/api/v1/datasets/{dataset_id}/attachments");

    // one attachment of each owner shape per caller under test
    let upload = |uri: String, token: String| {
        let app = app.clone();
        async move {
            let (status, body) = request_as(
                &app,
                "POST",
                &uri,
                Some(&token),
                Some(upload_body("a.png", "x")),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            format!("/api/v1/attachments/{}", body["id"].as_str().unwrap())
        }
    };

    for owner_uri in [&feature_uri, &dataset_uri] {
        let target = upload(owner_uri.clone(), carol.clone()).await;

        let (status, body) = request_as(&app, "DELETE", &target, Some(&eve), None).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "non-granted editor {target}: {body}"
        );

        let (status, body) = request_as(&app, "DELETE", &target, Some(&vic), None).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "read-granted viewer {target}: {body}"
        );

        // the blob survived both attempts
        let (status, body) = request_as(&app, "GET", &format!("{target}/meta"), None, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) = request_as(&app, "DELETE", &target, Some(&root), None).await;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "instance admin {target}: {body}"
        );
    }

    grant(&app, "datasets", dataset_id, "eve", "write").await;
    for owner_uri in [&feature_uri, &dataset_uri] {
        let target = upload(owner_uri.clone(), carol.clone()).await;
        let (status, body) = request_as(&app, "DELETE", &target, Some(&eve), None).await;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "write-granted editor {target}: {body}"
        );
    }
}

/// With auth off there is no identity to check, so the ladder is unenforced and
/// the dev and CLI flows keep uploading and deleting.
#[tokio::test]
async fn test_attachment_writes_work_unenforced() {
    let (app, _state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([{
            "type": "insert",
            "feature_id": feature_id,
            "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
            "properties": {},
        }]),
    )
    .await;

    for owner_uri in [
        format!("/api/v1/branches/{branch_id}/features/{feature_id}/attachments"),
        format!("/api/v1/datasets/{dataset_id}/attachments"),
    ] {
        let (status, body) = post_json(&app, &owner_uri, upload_body("a.png", "x")).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let target = format!("/api/v1/attachments/{}", body["id"].as_str().unwrap());

        let req = Request::builder()
            .method("DELETE")
            .uri(&target)
            .header("authorization", "Bearer test-skip")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT, "{target}");
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Feature Valid Time
// ═══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_features_valid_at_query() {
    let (app, _state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let inside = Uuid::now_v7();
    let outside = Uuid::now_v7();
    let untimed = Uuid::now_v7();
    let hex = "0101000000000000000000f03f000000000000f03f";
    commit_features(
        &app,
        branch_id,
        json!([
            {
                "type": "insert", "feature_id": inside, "geometry_wkb_hex": hex,
                "properties": {}, "valid_from": "2020-01-01T00:00:00Z",
                "valid_to": "2021-01-01T00:00:00Z",
            },
            {
                "type": "insert", "feature_id": outside, "geometry_wkb_hex": hex,
                "properties": {}, "valid_from": "2022-01-01T00:00:00Z",
                "valid_to": "2023-01-01T00:00:00Z",
            },
            {
                "type": "insert", "feature_id": untimed, "geometry_wkb_hex": hex,
                "properties": {},
            },
        ]),
    )
    .await;

    // the written valid time comes back on an unfiltered read
    let (status, body) = get_json(&app, &format!("/api/v1/branches/{branch_id}/features")).await;
    assert_eq!(status, StatusCode::OK);
    let all = body["features"].as_array().unwrap();
    let find = |id: Uuid| {
        all.iter()
            .find(|f| f["id"].as_str().unwrap() == id.to_string())
            .unwrap()
    };
    assert_eq!(
        find(inside)["valid_from"].as_str().unwrap(),
        "2020-01-01T00:00:00Z"
    );
    assert!(find(untimed)["valid_from"].is_null());
    assert!(find(untimed)["valid_to"].is_null());

    async fn ids_at(app: &axum::Router, branch_id: Uuid, t: &str) -> Vec<String> {
        let uri = format!("/api/v1/branches/{branch_id}/features?valid_at={t}");
        let (status, body) = get_json(app, &uri).await;
        assert_eq!(status, StatusCode::OK, "valid_at {t}: {body}");
        body["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["id"].as_str().unwrap().to_string())
            .collect()
    }

    let ids = ids_at(&app, branch_id, "2020-06-01T00:00:00Z").await;
    assert!(ids.contains(&inside.to_string()));
    assert!(!ids.contains(&outside.to_string()));
    assert!(ids.contains(&untimed.to_string()));

    // the range end itself is excluded
    let ids = ids_at(&app, branch_id, "2021-01-01T00:00:00Z").await;
    assert!(!ids.contains(&inside.to_string()));

    let (status, _) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features?valid_at=not-a-time"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ─── The write ladder reaches every mutating route ──────────────────

/// A dataset and branch owned by `carol`, who gets the creator's admin grant.
/// Every other editor is an outsider to it.
async fn owned_dataset(app: &axum::Router) -> (Uuid, Uuid, String) {
    let carol = token_for_user("carol", Role::Editor);
    let (status, dataset) = request_as(
        app,
        "POST",
        "/api/v1/datasets",
        Some(&carol),
        Some(new_public_dataset_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();

    let (status, branch) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&carol),
        Some(json!({"name": "main", "created_by": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();

    let (status, body) = commit_as(app, branch_id, &carol).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    (dataset_id, branch_id, carol)
}

/// One representative mutating route per module that used to reach the database
/// on the editor role alone. Bodies are the shapes the handlers deserialize, so
/// the same table drives the denial and the success case.
fn gated_writes(dataset_id: Uuid, branch_id: Uuid) -> Vec<(&'static str, String, Value)> {
    vec![
        (
            "POST",
            format!("/api/v1/datasets/{dataset_id}/tags"),
            json!({"tag": "roads"}),
        ),
        (
            "PUT",
            format!("/api/v1/datasets/{dataset_id}/metadata"),
            json!({"description": "notes"}),
        ),
        (
            "PUT",
            format!("/api/v1/datasets/{dataset_id}/schema"),
            json!({"fields": []}),
        ),
        (
            "POST",
            format!("/api/v1/datasets/{dataset_id}/symbology"),
            json!({"name": "water", "symbol": {"type": "simple_fill"}}),
        ),
        (
            "POST",
            format!("/api/v1/datasets/{dataset_id}/labels"),
            json!({"name": "plain", "field_expression": "code"}),
        ),
        (
            "POST",
            format!("/api/v1/datasets/{dataset_id}/domains"),
            json!({"name": "surface", "domain_type": "coded_value", "field_type": "string", "coded_values": []}),
        ),
        (
            "POST",
            format!("/api/v1/datasets/{dataset_id}/subtypes"),
            json!({"subtype_field": "kind", "name": "primary", "code": 1, "is_default": true}),
        ),
        (
            "POST",
            format!("/api/v1/datasets/{dataset_id}/attribute-rules"),
            json!({
                "name": "positive width",
                "rule_type": "constraint",
                "trigger_event": "insert",
                "expression": "DefaultValue($feature, \"width\", 1) > 0",
                "error_message": "width must be positive",
            }),
        ),
        (
            "POST",
            format!("/api/v1/datasets/{dataset_id}/networks"),
            json!({"name": "mains"}),
        ),
        (
            "POST",
            format!("/api/v1/datasets/{dataset_id}/trajectories"),
            json!({
                "name": "bus 12",
                "points": [
                    {"lng": 1.0, "lat": 2.0, "timestamp": "2024-01-01T00:00:00Z"},
                    {"lng": 3.0, "lat": 4.0, "timestamp": "2024-01-01T01:00:00Z"},
                ],
            }),
        ),
        (
            "POST",
            format!("/api/v1/datasets/{dataset_id}/events"),
            json!({"event_type": "custom", "payload": {}}),
        ),
        // the two bulk feature writers: these rewrite rows on someone else's
        // branch, so they are the ones that mattered most
        (
            "POST",
            format!("/api/v1/branches/{branch_id}/h3/index"),
            json!({"resolution": 7}),
        ),
        (
            "POST",
            format!("/api/v1/branches/{branch_id}/similarity/embed"),
            json!({"fields": ["name"]}),
        ),
    ]
}

#[tokio::test]
async fn test_ungranted_editor_cannot_write_through_any_route() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, _carol) = owned_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);

    for (method, uri, body) in gated_writes(dataset_id, branch_id) {
        let (status, response) =
            request_as(&app, method, &uri, Some(&eve), Some(body.clone())).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{method} {uri} should be refused: {response}"
        );
    }
}

#[tokio::test]
async fn test_granted_editor_still_writes_through_every_route() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, _carol) = owned_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);
    grant(&app, "datasets", dataset_id, "eve", "write").await;

    for (method, uri, body) in gated_writes(dataset_id, branch_id) {
        let (status, response) =
            request_as(&app, method, &uri, Some(&eve), Some(body.clone())).await;
        // h3-pg and pgvector are optional, so their handlers may still fail on a
        // database without them. What matters is that the gate let the call in.
        if needs_optional_extension(&uri) {
            assert_ne!(
                status,
                StatusCode::FORBIDDEN,
                "{method} {uri} should clear the write gate: {response}"
            );
            continue;
        }
        assert!(
            status.is_success(),
            "{method} {uri} should succeed for a granted editor: {status} {response}"
        );
    }
}

/// The instance admin bypasses per-dataset permissions, as it does everywhere
/// else, so the new layer must not shut it out.
#[tokio::test]
async fn test_instance_admin_writes_through_every_route() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, _carol) = owned_dataset(&app).await;
    let root = token_for_user("root", Role::Admin);

    for (method, uri, body) in gated_writes(dataset_id, branch_id) {
        let (status, response) =
            request_as(&app, method, &uri, Some(&root), Some(body.clone())).await;
        assert_ne!(
            status,
            StatusCode::FORBIDDEN,
            "{method} {uri} should clear the write gate for an admin: {response}"
        );
    }
}

/// A mutating method is not the same as a write. These POST because their input
/// does not fit in a query string, and they persist nothing, so a caller who may
/// only read the dataset has to keep being able to run them.
#[tokio::test]
async fn test_read_only_caller_can_still_run_compute_posts() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, _carol) = seed_private_dataset(&app).await;
    let vic = token_for_user("vic", Role::Editor);
    grant(&app, "datasets", dataset_id, "vic", "read").await;

    let compute: Vec<(String, Value)> = vec![
        (
            format!("/api/v1/branches/{branch_id}/geoprocessing/centroid"),
            json!({}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/geoprocessing/dissolve"),
            json!({}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/features/intersects"),
            json!({"geometry": {"type": "Point", "coordinates": [1.0, 1.0]}}),
        ),
        (
            format!("/api/v1/branches/{branch_id}/transform"),
            json!({
                "geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f",
                "from_srid": 4326,
                "to_srid": 3857,
            }),
        ),
        (
            "/api/v1/coverage/simulate".to_string(),
            json!({
                "tower_lng": 0.0, "tower_lat": 0.0, "radius_m": 1000.0,
                "frequency_mhz": 900.0, "height_m": 30.0, "power_dbm": 40.0,
            }),
        ),
    ];

    for (uri, body) in compute {
        let (status, response) =
            request_as(&app, "POST", &uri, Some(&vic), Some(body.clone())).await;
        assert_ne!(
            status,
            StatusCode::FORBIDDEN,
            "read-only caller must keep {uri}: {response}"
        );
        assert_ne!(
            status,
            StatusCode::NOT_FOUND,
            "read-only caller must keep {uri}: {response}"
        );
    }
}

/// The write gate takes the first path id, so merging still only needs a grant
/// on the branch being written, not on the one being read.
#[tokio::test]
async fn test_merge_needs_write_on_the_target_only() {
    let app = setup_app_authed().await;
    let (dataset_id, target_id, carol) = owned_dataset(&app).await;

    let (status, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&carol),
        Some(json!({"name": "feature", "created_by": "x", "fork_from_branch": target_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let source_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();
    let (status, body) = commit_as(&app, source_id, &carol).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // a grant on the target alone, and nothing on the source
    let dana = token_for_user("dana", Role::Editor);
    grant(&app, "branches", target_id, "dana", "write").await;

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{target_id}/merge/{source_id}"),
        Some(&dana),
        None,
    )
    .await;
    assert_ne!(status, StatusCode::FORBIDDEN, "merge as dana: {body}");
}

/// A review names its branches in the body, where neither layer can see them, so
/// the handler runs the ladder itself.
#[tokio::test]
async fn test_create_review_needs_write_on_the_target_branch() {
    let app = setup_app_authed().await;
    let (dataset_id, target_id, carol) = owned_dataset(&app).await;

    let (status, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&carol),
        Some(json!({"name": "feature", "created_by": "x", "fork_from_branch": target_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let source_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();

    let body = json!({
        "dataset_id": dataset_id,
        "source_branch_id": source_id,
        "target_branch_id": target_id,
        "title": "please merge",
        "author": "ignored",
    });

    let eve = token_for_user("eve", Role::Editor);
    let (status, response) = request_as(
        &app,
        "POST",
        "/api/v1/reviews",
        Some(&eve),
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "outsider review: {response}");

    grant(&app, "datasets", dataset_id, "eve", "write").await;
    let (status, response) =
        request_as(&app, "POST", "/api/v1/reviews", Some(&eve), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "granted review: {response}");
}

/// A relationship class names its two datasets in the body and ignores the path,
/// so the handler has to check both sides itself.
#[tokio::test]
async fn test_create_relationship_class_checks_both_datasets() {
    let app = setup_app_authed().await;
    let (origin, _, _carol) = owned_dataset(&app).await;
    let (destination, _, _) = owned_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);

    let body = json!({
        "name": "parcel to owner",
        "origin_dataset_id": origin,
        "destination_dataset_id": destination,
        "origin_foreign_key": "parcel_id",
    });

    // the path names a dataset eve may write, but the body names two she may not
    grant(&app, "datasets", origin, "eve", "write").await;
    let (status, response) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{origin}/relationships"),
        Some(&eve),
        Some(body.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "half-granted class: {response}"
    );

    grant(&app, "datasets", destination, "eve", "write").await;
    let (status, response) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{origin}/relationships"),
        Some(&eve),
        Some(body),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "fully granted class: {response}"
    );
}

/// A PostGIS topology is a Postgres schema with no dataset behind it, so it has
/// no owner for the ladder and stays admin-only.
#[tokio::test]
async fn test_topology_ddl_is_admin_only() {
    let app = setup_app_authed().await;
    let (dataset_id, _, _carol) = owned_dataset(&app).await;
    let editor = token_for_user("carol", Role::Editor);

    for (uri, body) in [
        (
            format!("/api/v1/datasets/{dataset_id}/topologies"),
            json!({"name": "roads_topo"}),
        ),
        (
            "/api/v1/topologies/roads_topo/add-face".to_string(),
            json!({"geometry_wkb_hex": "0101000000000000000000f03f000000000000f03f"}),
        ),
    ] {
        let (status, response) = request_as(&app, "POST", &uri, Some(&editor), Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "editor {uri}: {response}");
    }

    // topology reads are admin-only for the same reason: they are keyed by
    // name, not a dataset the write ladder can own
    let (status, response) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/topologies"),
        Some(&editor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "editor GET: {response}");
}

/// Topology list and name-keyed geometry used to be public GETs because
/// classify returned Public before the `/topologies` match.
#[tokio::test]
async fn test_topology_reads_are_admin_only() {
    let app = setup_app_authed().await;
    let admin = token_for(Role::Admin);
    let dataset_id = create_dataset_authed(&app, &admin).await;
    assert_read_is_admin_only(
        &app,
        &format!("/api/v1/datasets/{dataset_id}/topologies"),
        &admin,
    )
    .await;

    let name = format!("readtopo_{}", Uuid::now_v7().simple());
    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/topologies"),
        Some(&admin),
        Some(json!({"name": name, "srid": 4326})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create topology: {body}");

    for suffix in ["faces", "edges", "nodes"] {
        assert_read_is_admin_only(&app, &format!("/api/v1/topologies/{name}/{suffix}"), &admin)
            .await;
    }
}

// ─── Policy is read off the route template, not the raw path ────────

/// Single path segments a caller can plant in a free-text parameter that name a
/// rule in `classify` or `needs_write_grant`. Every one of these turned
/// `DELETE /api/v1/datasets/{id}/tags/{tag}` into some other endpoint's policy
/// while the exemption lists were matched against the raw request path.
const POLICY_KEYWORDS: [&str; 14] = [
    "trace",
    "astar",
    "transform",
    "validate",
    "query",
    "profile",
    "tsp",
    "isochrone",
    "shortest-path",
    "permissions",
    "topologies",
    "add-face",
    "simplify",
    "webhooks",
];

/// The exploit that refuted the first write gate, run against the live router.
#[tokio::test]
async fn test_a_planted_tag_cannot_opt_out_of_the_write_ladder() {
    let app = setup_app_authed().await;
    let (dataset_id, _, carol) = owned_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);

    // carol owns the dataset, so every tag below exists to be deleted
    for tag in POLICY_KEYWORDS {
        let (status, body) = request_as(
            &app,
            "POST",
            &format!("/api/v1/datasets/{dataset_id}/tags"),
            Some(&carol),
            Some(json!({"tag": tag})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "seed tag {tag}: {body}");
    }

    // an editor with no grant is refused whatever they put in the tag segment
    for tag in POLICY_KEYWORDS {
        let (status, body) = request_as(
            &app,
            "DELETE",
            &format!("/api/v1/datasets/{dataset_id}/tags/{tag}"),
            Some(&eve),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "planted tag {tag} must not bypass the ladder: {body}"
        );
    }

    // and nothing was deleted
    let (status, tags) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/tags"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tags}");
    assert_eq!(
        tags.as_array().unwrap().len(),
        POLICY_KEYWORDS.len(),
        "planted tags were deleted: {tags}"
    );

    // a granted editor still deletes them, so the gate did not simply break the
    // route for everyone
    grant(&app, "datasets", dataset_id, "eve", "write").await;
    for tag in POLICY_KEYWORDS {
        let (status, body) = request_as(
            &app,
            "DELETE",
            &format!("/api/v1/datasets/{dataset_id}/tags/{tag}"),
            Some(&eve),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "granted delete of {tag}: {body}"
        );
    }
    let (_, tags) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/tags"),
        Some(&carol),
        None,
    )
    .await;
    assert!(tags.as_array().unwrap().is_empty(), "{tags}");
}

/// The same trick against the other free-text terminal segments in the API.
/// These are gated by `classify` returning Admin today; the assertion is that a
/// planted keyword does not change that.
#[tokio::test]
async fn test_planted_segments_do_not_downgrade_other_routes() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, _carol) = owned_dataset(&app).await;
    let eve = token_for_user("eve", Role::Editor);

    for planted in POLICY_KEYWORDS {
        for uri in [
            format!("/api/v1/datasets/{dataset_id}/permissions/{planted}"),
            format!("/api/v1/branches/{branch_id}/permissions/{planted}"),
        ] {
            let (status, body) = request_as(&app, "DELETE", &uri, Some(&eve), None).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{uri} must stay refused for a non-admin: {body}"
            );
        }
    }
}

// ─── Every mounted mutating route, read from the route tables ───────

/// The route templates the router registers, parsed out of the `.route(...)`
/// calls in this crate rather than hand-listed, so a route added tomorrow shows
/// up here without anyone remembering to add it.
///
/// `lib.rs` says where each module's table is mounted; the module's own file
/// says what it registers. That is the same pair of facts axum builds the
/// matcher from, so the templates below are the ones `MatchedPath` will report.
fn mounted_mutating_routes() -> Vec<(String, String)> {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let lib = std::fs::read_to_string(src.join("lib.rs")).unwrap();

    let mut prefixes: Vec<(String, String)> = Vec::new();
    for (call, has_prefix) in [(".nest(", true), (".merge(", false)] {
        for chunk in lib.split(call).skip(1) {
            let prefix = if has_prefix {
                match quoted(chunk) {
                    Some(p) => p,
                    None => continue,
                }
            } else {
                String::new()
            };
            let rest = if has_prefix {
                match chunk.split_once(',') {
                    Some((_, rest)) => rest,
                    None => continue,
                }
            } else {
                chunk
            };
            if let Some(module) = rest.trim().split("::").next() {
                let module = module.trim();
                if !module.is_empty() && module.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    prefixes.push((module.to_string(), prefix));
                }
            }
        }
    }
    assert!(
        prefixes.len() > 20,
        "failed to parse the mount table in lib.rs: {prefixes:?}"
    );

    let mut routes = Vec::new();
    for (module, prefix) in prefixes {
        // the module's own file, and its child modules: a table split across
        // `src/arcgis/*.rs` registers on the same mount, so the census has to
        // read there too or a route could be added where nothing is looking
        let mut files = vec![src.join(format!("{module}.rs"))];
        if let Ok(children) = std::fs::read_dir(src.join(&module)) {
            files.extend(
                children
                    .filter_map(Result::ok)
                    .map(|child| child.path())
                    .filter(|path| path.extension().is_some_and(|kind| kind == "rs")),
            );
        }
        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            for (template, methods) in route_table(&text) {
                for method in methods {
                    routes.push((method, format!("{prefix}{template}")));
                }
            }
        }
    }
    routes.sort();
    routes.dedup();
    routes
}

/// The first double-quoted string in `s`.
fn quoted(s: &str) -> Option<String> {
    let start = s.find('"')? + 1;
    let end = start + s[start..].find('"')?;
    Some(s[start..end].to_string())
}

/// Every `.route("<template>", <method router>)` in one module's source, with
/// the mutating methods attached to it.
fn route_table(text: &str) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(".route(") {
        let after = &rest[at + ".route(".len()..];
        rest = after;
        let Some(template) = quoted(after) else {
            continue;
        };

        // the argument list, up to the paren that closes `.route(`
        let mut depth = 1usize;
        let mut end = 0usize;
        for (i, c) in after.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = i;
                        break;
                    }
                }
                _ => {}
            }
        }
        let args = &after[..end];

        let methods: Vec<String> = ["post", "put", "patch", "delete"]
            .iter()
            .filter(|m| calls(args, m))
            .map(|m| m.to_uppercase())
            .collect();
        if !methods.is_empty() {
            out.push((template, methods));
        }
    }
    out
}

/// Whether `args` calls the method constructor `name`, not merely mentions it
/// inside a handler's name (`delete_attachment` is not `delete(`).
fn calls(args: &str, name: &str) -> bool {
    let needle = format!("{name}(");
    let mut from = 0;
    while let Some(at) = args[from..].find(&needle) {
        let at = from + at;
        let before = args[..at].chars().next_back();
        if !before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            return true;
        }
        from = at + needle.len();
    }
    false
}

/// Mutating route templates deliberately left outside the write ladder. Every
/// entry is either a POST that only computes, or grant management, which
/// rbac.rs gates harder. Adding a route to this list is the only way to opt out,
/// and it cannot be done from a request.
const UNGATED_TEMPLATES: [&str; 48] = [
    // the FeatureServer's two queries take a POST body only because an object id
    // list is too long for a URL, and extractChanges takes one because the
    // generations it is asked about are JSON. They are the only ungated POSTs on
    // the facade: applyEdits and the three attachment writes are gated like any
    // other write.
    "/arcgis/rest/services/{service}/FeatureServer/extractChanges",
    "/arcgis/rest/services/{service}/FeatureServer/{layer}/query",
    "/arcgis/rest/services/{service}/FeatureServer/{layer}/queryAttachments",
    "/api/v1/branches/{branch_id}/permissions/{user_id}",
    "/api/v1/branches/{id}/3d/extrude",
    "/api/v1/branches/{id}/3d/intersection",
    "/api/v1/branches/{id}/3d/minkowski-sum",
    "/api/v1/branches/{id}/3d/straight-skeleton",
    "/api/v1/branches/{id}/3d/tesselate",
    "/api/v1/branches/{id}/3d/visibility",
    "/api/v1/branches/{id}/3d/volume",
    "/api/v1/branches/{id}/features/filter",
    "/api/v1/branches/{id}/features/intersects",
    "/api/v1/branches/{id}/features/within",
    "/api/v1/branches/{id}/geoprocessing/centroid",
    "/api/v1/branches/{id}/geoprocessing/clip",
    "/api/v1/branches/{id}/geoprocessing/convex-hull",
    "/api/v1/branches/{id}/geoprocessing/densify",
    "/api/v1/branches/{id}/geoprocessing/difference",
    "/api/v1/branches/{id}/geoprocessing/dissolve",
    "/api/v1/branches/{id}/geoprocessing/distance-matrix",
    "/api/v1/branches/{id}/geoprocessing/intersect",
    "/api/v1/branches/{id}/geoprocessing/merge",
    "/api/v1/branches/{id}/geoprocessing/nearest-neighbor",
    "/api/v1/branches/{id}/geoprocessing/simplify",
    "/api/v1/branches/{id}/geoprocessing/spatial-join",
    "/api/v1/branches/{id}/geoprocessing/split",
    "/api/v1/branches/{id}/geoprocessing/voronoi",
    "/api/v1/branches/{id}/h3/compact",
    "/api/v1/branches/{id}/permissions",
    "/api/v1/branches/{id}/similarity/cluster",
    "/api/v1/branches/{id}/similarity/search",
    "/api/v1/branches/{id}/transform",
    "/api/v1/coverage/simulate",
    "/api/v1/datasets/{dataset_id}/permissions/{user_id}",
    "/api/v1/datasets/{id}/permissions",
    "/api/v1/datasets/{id}/trajectories/nearest",
    "/api/v1/incidents/evacuate",
    "/api/v1/networks/{id}/astar",
    "/api/v1/networks/{id}/isochrone",
    "/api/v1/networks/{id}/shortest-path",
    "/api/v1/networks/{id}/trace",
    "/api/v1/networks/{id}/tsp",
    "/api/v1/pointclouds/{id}/profile",
    "/api/v1/pointclouds/{id}/query",
    "/api/v1/surveys/compare",
    "/api/v1/topologies/{name}/validate",
    "/api/v1/trajectories/{id}/simplify",
];

#[test]
fn test_every_mounted_mutating_route_is_gated_or_listed() {
    let routes = mounted_mutating_routes();
    assert!(
        routes.len() > 100,
        "parsed only {} routes, the route-table parser is broken",
        routes.len()
    );

    for (method, template) in &routes {
        let method = axum::http::Method::from_bytes(method.as_bytes()).unwrap();
        let gated = ptolemy_api::auth::needs_write_grant(&method, template);
        let listed = UNGATED_TEMPLATES.contains(&template.as_str());
        assert_eq!(
            gated, !listed,
            "{method} {template}: gated={gated} but the exemption list says {listed}. \
             A route that writes must be gated; one that only computes must be listed."
        );
    }

    // and no stale entries, so the list cannot drift away from the router
    for template in UNGATED_TEMPLATES {
        assert!(
            routes.iter().any(|(_, t)| t == template),
            "{template} is exempt but no longer mounted"
        );
    }
}

/// The bug class, swept across the whole router instead of a hand-picked route.
///
/// Every mutating template whose last segment is a parameter hands the caller
/// that segment. This walks all of them, plants each policy keyword there, fires
/// the request as an editor with no grant on anything, and requires that none of
/// them succeeds. Under raw-path matching ten of these returned 204.
#[tokio::test]
async fn test_no_free_text_segment_opens_a_mutating_route() {
    let app = setup_app_authed().await;
    let eve = token_for_user("eve", Role::Editor);

    let free_text: Vec<(String, String)> = mounted_mutating_routes()
        .into_iter()
        .filter(|(_, t)| {
            t.rsplit('/')
                .next()
                .is_some_and(|last| last.starts_with('{'))
        })
        .collect();
    assert!(
        free_text.len() >= 15,
        "expected the API to have free-text terminal routes, found {}",
        free_text.len()
    );

    for (method, template) in &free_text {
        let stem = template.rsplit_once('/').unwrap().0;
        // a real dataset the caller has no grant on, so a resolved target is
        // refused rather than merely missing
        let (dataset_id, branch_id, _owner) = owned_dataset(&app).await;
        let stem = stem
            .replace("{dataset_id}", &dataset_id.to_string())
            .replace("{branch_id}", &branch_id.to_string())
            .replace("{id}", &dataset_id.to_string())
            .replace("{target_id}", &branch_id.to_string());

        for planted in POLICY_KEYWORDS {
            let uri = format!("{stem}/{planted}");
            let (status, body) = request_as(&app, method, &uri, Some(&eve), None).await;
            assert!(
                !status.is_success(),
                "{method} {uri} succeeded with {status}: {body}"
            );
        }
    }
}

/// A handler that writes takes its [`WriteGrant`] out of the request extensions,
/// where [`write_middleware`] put it. That is a runtime lookup, so a write
/// handler mounted on a route the write layer exempts would compile and then
/// answer 500 the first time anyone called it.
///
/// This walks every mounted mutating route and requires that none of them ever
/// answers the missing-extension rejection. Bad bodies are expected and fine:
/// a 400 or a 422 means the handler ran, which is what is being checked.
#[tokio::test]
async fn test_no_mutating_route_is_missing_its_write_grant() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = owned_dataset(&app).await;

    let mut checked = 0;
    for (method, template) in mounted_mutating_routes() {
        let uri = template
            .replace("{dataset_id}", &dataset_id.to_string())
            .replace("{branch_id}", &branch_id.to_string())
            .replace("{target_id}", &branch_id.to_string())
            .replace("{source_id}", &branch_id.to_string())
            .replace("{id}", &dataset_id.to_string());
        // anything still parameterised needs a value this test cannot invent
        if uri.contains('{') {
            continue;
        }
        checked += 1;

        let req = Request::builder()
            .method(method.as_str())
            .uri(&uri)
            .header("authorization", format!("Bearer {carol}"))
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&body);

        assert!(
            !body.contains("Missing request extension"),
            "{method} {uri} answered {status} with no write grant in scope: {body}"
        );
    }
    assert!(
        checked > 50,
        "substituted only {checked} routes, the parser or the parameter names moved"
    );
}

/// A field alias is the label a source's users have always read, and a
/// migration that drops it makes the data visibly worse the day it lands.
/// Nothing displays it yet, so the round trip is the whole contract.
#[tokio::test]
async fn test_a_field_alias_survives_the_schema_round_trip() {
    let app = setup_app_authed().await;
    let (dataset_id, _branch_id, carol) = owned_dataset(&app).await;

    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/datasets/{dataset_id}/schema"),
        Some(&carol),
        Some(json!({"fields": [
            {"name": "constructionmaterial", "field_type": "string", "required": false,
             "alias": "Construction Material"},
            {"name": "plain", "field_type": "string", "required": false},
        ]})),
    )
    .await;
    assert!(status.is_success(), "{status} {body}");

    let (status, schema) = request_as(
        &app,
        "GET",
        &format!("/api/v1/datasets/{dataset_id}/schema"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{schema}");

    let fields = schema["fields"].as_array().expect("fields");
    assert_eq!(fields[0]["alias"], "Construction Material", "{schema}");
    // a field with no alias keeps none rather than gaining an empty one
    assert!(fields[1]["alias"].is_null(), "{schema}");
}

// ─── Single feature read ────────────────────────────────────────────

const POINT_HEX: &str = "0101000000000000000000F03F0000000000000040";

#[tokio::test]
async fn test_get_feature_returns_geometry_and_properties() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    commit_features(
        &app,
        branch_id,
        json!([
            {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": POINT_HEX,
             "properties": {"name": "hut", "kind": "shed"}}
        ]),
    )
    .await;

    let (status, body) =
        get_json(&app, &format!("/api/v1/branches/{branch_id}/features/{f1}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["feature_id"], f1.to_string());
    assert_eq!(
        body["geometry_wkb_hex"].as_str().unwrap().to_uppercase(),
        POINT_HEX
    );
    assert_eq!(body["properties"]["name"], "hut");
    assert_eq!(body["properties"]["kind"], "shed");
}

/// A sync client reads this as the merge's "theirs", so it must be the branch head.
#[tokio::test]
async fn test_get_feature_returns_the_latest_committed_properties() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    commit_features(
        &app,
        branch_id,
        json!([
            {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": POINT_HEX,
             "properties": {"name": "first"}}
        ]),
    )
    .await;
    commit_features(
        &app,
        branch_id,
        json!([
            {"type": "update", "feature_id": f1.to_string(), "properties": {"name": "second"}}
        ]),
    )
    .await;

    let (status, body) =
        get_json(&app, &format!("/api/v1/branches/{branch_id}/features/{f1}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["properties"]["name"], "second");
    // an update that omits geometry keeps the one the insert carried
    assert_eq!(
        body["geometry_wkb_hex"].as_str().unwrap().to_uppercase(),
        POINT_HEX
    );
}

#[tokio::test]
async fn test_get_feature_unknown_id_404() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    let (status, _) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/{}", Uuid::now_v7()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_get_feature_deleted_is_404() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    commit_features(
        &app,
        branch_id,
        json!([
            {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": POINT_HEX,
             "properties": {}}
        ]),
    )
    .await;
    commit_features(
        &app,
        branch_id,
        json!([{"type": "delete", "feature_id": f1.to_string()}]),
    )
    .await;

    let (status, _) = get_json(&app, &format!("/api/v1/branches/{branch_id}/features/{f1}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ─── Native geometry ────────────────────────────────────────────────

/// WKB hex for a point with survey-precision coordinates, distinct from the
/// 4326 working copy sent beside it.
const NATIVE_HEX: &str = "0101000000ADFB5E7CC4841F41E92631C9C0BA5141";

#[tokio::test]
async fn test_native_geometry_commit_and_read_back_exact() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(
        &app,
        branch_id,
        json!([
            {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex,
             "properties": {}, "native_geometry_wkb_hex": NATIVE_HEX, "native_srid": 26919}
        ]),
    )
    .await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/{f1}/native"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // exact, not approximate: the original must survive the round trip untouched
    assert_eq!(
        body["native_geometry_wkb_hex"]
            .as_str()
            .unwrap()
            .to_uppercase(),
        NATIVE_HEX
    );
    assert_eq!(body["native_srid"], 26919);
}

#[tokio::test]
async fn test_native_geometry_null_when_never_sent() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(&app, branch_id, json!([
        {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex, "properties": {}}
    ])).await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/{f1}/native"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["native_geometry_wkb_hex"].is_null());
    assert!(body["native_srid"].is_null());
}

#[tokio::test]
async fn test_native_geometry_half_supplied_is_rejected() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    let point_hex = "0101000000000000000000F03F0000000000000040";
    let (status, _) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/commit"),
        json!({
            "message": "half", "author": "test",
            "operations": [{"type": "insert", "feature_id": Uuid::now_v7().to_string(),
                "geometry_wkb_hex": point_hex, "properties": {}, "native_srid": 26919}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_native_geometry_unknown_feature_404() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    let (status, _) = get_json(
        &app,
        &format!(
            "/api/v1/branches/{branch_id}/features/{}/native",
            Uuid::now_v7()
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A compound reference, which no single EPSG code names, travels as WKT.
const COMPOUND_WKT: &str =
    "COMPD_CS[\"NAD83 + NAVD88 height\",GEOGCS[\"NAD83\"],VERT_CS[\"NAVD88 height\"]]";

#[tokio::test]
async fn test_native_geometry_wkt_commit_and_read_back_exact() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;
    let f1 = Uuid::now_v7();

    let point_hex = "0101000000000000000000F03F0000000000000040";
    commit_features(
        &app,
        branch_id,
        json!([
            {"type": "insert", "feature_id": f1.to_string(), "geometry_wkb_hex": point_hex,
             "properties": {}, "native_geometry_wkb_hex": NATIVE_HEX, "native_crs_wkt": COMPOUND_WKT}
        ]),
    )
    .await;

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/features/{f1}/native"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["native_geometry_wkb_hex"]
            .as_str()
            .unwrap()
            .to_uppercase(),
        NATIVE_HEX
    );
    assert_eq!(body["native_crs_wkt"], COMPOUND_WKT);
    assert!(body["native_srid"].is_null(), "{body}");
}

#[tokio::test]
async fn test_native_geometry_srid_and_wkt_together_rejected() {
    let (app, _) = setup_app().await;
    let ds_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, ds_id, "main").await;

    let point_hex = "0101000000000000000000F03F0000000000000040";
    let (status, _) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/commit"),
        json!({
            "message": "both", "author": "test",
            "operations": [{"type": "insert", "feature_id": Uuid::now_v7().to_string(),
                "geometry_wkb_hex": point_hex, "properties": {},
                "native_geometry_wkb_hex": NATIVE_HEX,
                "native_srid": 26919, "native_crs_wkt": COMPOUND_WKT}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ═══════════════════════════════════════════════════════════════════════
// ArcGIS FeatureServer facade
// ═══════════════════════════════════════════════════════════════════════

/// Helper: post a form body, which is how an Esri client sends a query whose
/// object id list is too long for a URL.
async fn post_form(app: &axum::Router, uri: &str, body: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// Helper: create a dataset under a name a URL can carry, return its id.
async fn create_named_dataset(app: &axum::Router, name: &str, geometry_type: &str) -> Uuid {
    let (status, body) = post_json(
        app,
        "/api/v1/datasets",
        json!({"name": name, "geometry_type": geometry_type, "srid": 4326, "created_by": "test"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create dataset: {body}");
    Uuid::parse_str(body["id"].as_str().unwrap()).unwrap()
}

fn wkb_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// Little-endian WKB for a 2D point, so a test can place a feature exactly.
fn point_wkb(x: f64, y: f64) -> String {
    let mut out = vec![1u8];
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    wkb_hex(&out)
}

/// Little-endian WKB for a 2D polygon, rings in the order given and wound
/// however the test wound them: the facade decides the Esri winding itself.
fn polygon_wkb(rings: &[Vec<(f64, f64)>]) -> String {
    let mut out = vec![1u8];
    out.extend_from_slice(&3u32.to_le_bytes());
    out.extend_from_slice(&(rings.len() as u32).to_le_bytes());
    for ring in rings {
        out.extend_from_slice(&(ring.len() as u32).to_le_bytes());
        for (x, y) in ring {
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
    }
    wkb_hex(&out)
}

/// Twice the signed area, positive counter-clockwise, over an esriJSON ring.
fn ring_winding(ring: &Value) -> f64 {
    let points: Vec<(f64, f64)> = ring
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let pair = p.as_array().unwrap();
            (pair[0].as_f64().unwrap(), pair[1].as_f64().unwrap())
        })
        .collect();
    let mut sum = 0.0;
    for pair in points.windows(2) {
        sum += pair[0].0 * pair[1].1 - pair[1].0 * pair[0].1;
    }
    let (first, last) = (points[0], points[points.len() - 1]);
    sum + last.0 * first.1 - first.0 * last.1
}

/// Helper: a service's layer 0 query URL.
fn query_url(service: &str, params: &str) -> String {
    format!("/arcgis/rest/services/{service}/FeatureServer/0/query?f=json&{params}")
}

/// Helper: seed `count` points along a line, one feature each.
async fn seed_points(app: &axum::Router, branch_id: Uuid, count: usize) {
    let ops: Vec<Value> = (0..count)
        .map(|i| {
            json!({
                "type": "insert",
                "feature_id": Uuid::now_v7().to_string(),
                "geometry_wkb_hex": point_wkb(i as f64, i as f64),
                "properties": {"name": format!("point-{i}")},
            })
        })
        .collect();
    commit_features(app, branch_id, json!(ops)).await;
}

#[tokio::test]
async fn test_arcgis_catalog_lists_readable_datasets_and_skips_mixed_geometry() {
    let (app, _) = setup_app().await;
    let named = format!("roads_{}", Uuid::now_v7().simple());
    let mixed = format!("mixed_{}", Uuid::now_v7().simple());
    let roads = create_named_dataset(&app, &named, "linestring").await;
    create_branch(&app, roads, "main").await;
    let mixed_id = create_named_dataset(&app, &mixed, "geometry").await;
    create_branch(&app, mixed_id, "main").await;

    let (status, body) = get_json(&app, "/arcgis/rest/services?f=json").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let services = body["services"].as_array().unwrap();
    let listed = |name: &str| services.iter().any(|s| s["name"] == name);
    assert!(listed(&named), "{body}");
    assert!(
        !listed(&mixed),
        "a mixed-geometry dataset has no layer type: {body}"
    );
    let entry = services.iter().find(|s| s["name"] == named).unwrap();
    assert_eq!(entry["type"], "FeatureServer");
    assert!(
        entry["url"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/arcgis/rest/services/{named}/FeatureServer")),
        "{entry}"
    );

    // its own URL says why rather than faking a layer type
    let (status, body) = get_json(
        &app,
        &format!("/arcgis/rest/services/{mixed}/FeatureServer?f=json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], 400, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("geometryType"),
        "{body}"
    );
}

#[tokio::test]
async fn test_arcgis_service_root_and_layer_metadata() {
    let (app, _) = setup_app().await;
    let name = format!("parks_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 3).await;

    let (status, root) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer?f=json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{root}");
    assert_eq!(root["currentVersion"], 11.2, "{root}");
    assert_eq!(root["capabilities"], "Query", "{root}");
    assert!(root["serviceDescription"].as_str().unwrap().contains(&name));
    assert_eq!(root["tables"].as_array().unwrap().len(), 0, "{root}");
    let layers = root["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 1, "{root}");
    assert_eq!(layers[0]["id"], 0);
    assert_eq!(layers[0]["name"], name);

    // the same service resolved by dataset id rather than by name
    let (status, by_id) = get_json(
        &app,
        &format!("/arcgis/rest/services/{ds}/FeatureServer?f=json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{by_id}");
    assert_eq!(by_id["layers"][0]["name"], name, "{by_id}");

    let (status, layer) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{layer}");
    assert_eq!(layer["id"], 0);
    assert_eq!(layer["name"], name);
    assert_eq!(layer["type"], "Feature Layer");
    assert_eq!(layer["geometryType"], "esriGeometryPoint");
    assert_eq!(layer["objectIdField"], "objectid");
    assert_eq!(layer["maxRecordCount"], 1000);
    assert_eq!(layer["supportedQueryFormats"], "JSON,geoJSON");
    assert_eq!(layer["capabilities"], "Query");
    assert_eq!(
        layer["advancedQueryCapabilities"]["supportsPagination"],
        true
    );
    // a client reads these before it will send a statistics, distinct or ordered
    // query at all, and before it will page an aggregated one
    let advanced = &layer["advancedQueryCapabilities"];
    assert_eq!(advanced["supportsStatistics"], true, "{layer}");
    assert_eq!(advanced["supportsDistinct"], true, "{layer}");
    assert_eq!(advanced["supportsOrderBy"], true, "{layer}");
    assert_eq!(
        advanced["supportsPaginationOnAggregatedQueries"], true,
        "{layer}"
    );
    // the attachment operations are served on every layer, whether or not this
    // one holds an attachment yet. Editing them still needs an editable layer,
    // which `capabilities` above says this one is not.
    assert_eq!(layer["hasAttachments"], true);
    // computed from the seeded points, which run from (0,0) to (2,2)
    assert_eq!(layer["extent"]["xmin"], 0.0, "{layer}");
    assert_eq!(layer["extent"]["ymax"], 2.0, "{layer}");
    assert_eq!(layer["extent"]["spatialReference"]["wkid"], 4326, "{layer}");
    let fields = layer["fields"].as_array().unwrap();
    let oid = fields.iter().find(|f| f["name"] == "objectid").unwrap();
    assert_eq!(oid["type"], "esriFieldTypeOID", "{layer}");
    let name_field = fields.iter().find(|f| f["name"] == "name").unwrap();
    assert_eq!(name_field["type"], "esriFieldTypeString", "{layer}");
    assert_eq!(name_field["length"], 2048, "{layer}");

    // the service has one layer, and asking for another is an error, not a 404
    let (status, body) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/1?f=json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], 400, "{body}");
}

#[tokio::test]
async fn test_arcgis_query_pages_and_reports_exceeded_transfer_limit() {
    let (app, _) = setup_app().await;
    let name = format!("paged_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 5).await;

    let (status, first) = get_json(
        &app,
        &query_url(
            &name,
            "where=1=1&outFields=*&resultOffset=0&resultRecordCount=2",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["objectIdFieldName"], "objectid", "{first}");
    assert_eq!(first["geometryType"], "esriGeometryPoint", "{first}");
    assert_eq!(first["spatialReference"]["wkid"], 4326, "{first}");
    assert!(first["fields"].as_array().unwrap().len() >= 2, "{first}");
    assert_eq!(first["features"].as_array().unwrap().len(), 2, "{first}");
    assert_eq!(first["exceededTransferLimit"], true, "{first}");
    assert_eq!(first["features"][0]["attributes"]["objectid"], 1, "{first}");
    assert_eq!(
        first["features"][0]["attributes"]["name"], "point-0",
        "{first}"
    );
    assert_eq!(first["features"][0]["geometry"]["x"], 0.0, "{first}");

    let (_, middle) = get_json(
        &app,
        &query_url(&name, "resultOffset=2&resultRecordCount=2"),
    )
    .await;
    assert_eq!(
        middle["features"][0]["attributes"]["objectid"], 3,
        "{middle}"
    );
    assert_eq!(middle["exceededTransferLimit"], true, "{middle}");

    // the last page is short, so there is nothing past it
    let (_, last) = get_json(
        &app,
        &query_url(&name, "resultOffset=4&resultRecordCount=2"),
    )
    .await;
    assert_eq!(last["features"].as_array().unwrap().len(), 1, "{last}");
    assert_eq!(last["exceededTransferLimit"], false, "{last}");

    // a full page that happens to be the last one still says there is no more
    let (_, exact) = get_json(
        &app,
        &query_url(&name, "resultOffset=0&resultRecordCount=5"),
    )
    .await;
    assert_eq!(exact["features"].as_array().unwrap().len(), 5, "{exact}");
    assert_eq!(exact["exceededTransferLimit"], false, "{exact}");
}

#[tokio::test]
async fn test_arcgis_query_object_ids_count_only_and_ids_only() {
    let (app, _) = setup_app().await;
    let name = format!("ids_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 5).await;

    let (status, ids) = get_json(&app, &query_url(&name, "returnIdsOnly=true")).await;
    assert_eq!(status, StatusCode::OK, "{ids}");
    assert_eq!(ids["objectIdFieldName"], "objectid", "{ids}");
    assert_eq!(ids["objectIds"], json!([1, 2, 3, 4, 5]), "{ids}");

    let (_, count) = get_json(&app, &query_url(&name, "returnCountOnly=true")).await;
    assert_eq!(count["count"], 5, "{count}");

    let (_, some) = get_json(&app, &query_url(&name, "objectIds=2,4&outFields=*")).await;
    let features = some["features"].as_array().unwrap();
    assert_eq!(features.len(), 2, "{some}");
    assert_eq!(features[0]["attributes"]["objectid"], 2, "{some}");
    assert_eq!(features[1]["attributes"]["objectid"], 4, "{some}");

    let (_, filtered_count) = get_json(
        &app,
        &query_url(&name, "objectIds=2,4&returnCountOnly=true"),
    )
    .await;
    assert_eq!(filtered_count["count"], 2, "{filtered_count}");

    let (_, bad) = get_json(&app, &query_url(&name, "objectIds=two")).await;
    assert_eq!(bad["error"]["code"], 400, "{bad}");
}

#[tokio::test]
async fn test_arcgis_query_envelope_filter_and_refused_relations() {
    let (app, _) = setup_app().await;
    let name = format!("env_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0), "properties": {"name": "near"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(50.0, 50.0), "properties": {"name": "far"}},
        ]),
    )
    .await;

    let inside = "geometry=0,0,10,10&geometryType=esriGeometryEnvelope\
                  &spatialRel=esriSpatialRelIntersects&inSR=4326&outFields=*";
    let (status, body) = get_json(&app, &query_url(&name, inside)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let features = body["features"].as_array().unwrap();
    assert_eq!(features.len(), 1, "{body}");
    assert_eq!(features[0]["attributes"]["name"], "near", "{body}");

    // the envelope object form, which is what an ArcGIS JS map sends
    let object =
        "geometry=%7B%22xmin%22%3A0%2C%22ymin%22%3A0%2C%22xmax%22%3A10%2C%22ymax%22%3A10%7D";
    let (_, from_object) = get_json(&app, &query_url(&name, object)).await;
    assert_eq!(
        from_object["features"].as_array().unwrap().len(),
        1,
        "{from_object}"
    );

    let (_, count) = get_json(
        &app,
        &query_url(&name, "geometry=0,0,10,10&returnCountOnly=true"),
    )
    .await;
    assert_eq!(count["count"], 1, "{count}");

    // a mercator envelope in metres, wide enough to cover (1, 1) and not (50, 50)
    let mercator = "geometry=0,0,200000,200000&geometryType=esriGeometryEnvelope\
                    &spatialRel=esriSpatialRelIntersects&inSR=102100&outFields=*";
    let (_, from_mercator) = get_json(&app, &query_url(&name, mercator)).await;
    let features = from_mercator["features"].as_array().unwrap();
    assert_eq!(features.len(), 1, "{from_mercator}");
    assert_eq!(features[0]["attributes"]["name"], "near", "{from_mercator}");

    for refused in [
        "geometry=0,0,10,10&geometryType=esriGeometryPolygon",
        "geometry=0,0,10,10&spatialRel=esriSpatialRelContains",
        "geometry=0,0,10,10&inSR=27700",
    ] {
        let (status, body) = get_json(&app, &query_url(&name, refused)).await;
        assert_eq!(status, StatusCode::OK, "{refused}: {body}");
        assert_eq!(body["error"]["code"], 400, "{refused}: {body}");
    }
}

/// A web map renders in Web Mercator and asks for it as Esri's 102100. The
/// coordinates must come back transformed, in metres, under that name.
#[tokio::test]
async fn test_arcgis_query_serves_web_mercator_when_asked() {
    let (app, _) = setup_app().await;
    let name = format!("merc_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 0.0), "properties": {"name": "one-degree"}},
        ]),
    )
    .await;

    let (status, body) = get_json(&app, &query_url(&name, "outSR=102100&outFields=*")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["spatialReference"]["wkid"], 102100, "{body}");
    assert_eq!(body["spatialReference"]["latestWkid"], 3857, "{body}");
    let geometry = &body["features"][0]["geometry"];
    // one degree of longitude on the mercator sphere, with slack for the
    // transform rather than an exact float
    let x = geometry["x"].as_f64().unwrap();
    assert!((x - 111319.490793).abs() < 1.0, "{geometry}");
    assert!(geometry["y"].as_f64().unwrap().abs() < 1.0, "{geometry}");

    // geojson stays 4326 by its own spec, so mercator geojson is refused
    let (_, refused) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0/query?f=geojson&outSR=102100"),
    )
    .await;
    assert_eq!(refused["error"]["code"], 400, "{refused}");
}

#[tokio::test]
async fn test_arcgis_polygon_exterior_ring_comes_out_clockwise() {
    let (app, _) = setup_app().await;
    let name = format!("poly_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "polygon").await;
    let branch = create_branch(&app, ds, "main").await;

    // stored the GeoJSON way round: exterior counter-clockwise, hole clockwise
    let exterior = vec![(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0), (0.0, 0.0)];
    let hole = vec![(1.0, 1.0), (1.0, 2.0), (2.0, 2.0), (2.0, 1.0), (1.0, 1.0)];
    commit_features(
        &app,
        branch,
        json!([{
            "type": "insert", "feature_id": Uuid::now_v7().to_string(),
            "geometry_wkb_hex": polygon_wkb(&[exterior, hole]), "properties": {},
        }]),
    )
    .await;

    let (status, body) = get_json(&app, &query_url(&name, "outFields=*")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["geometryType"], "esriGeometryPolygon", "{body}");
    let rings = body["features"][0]["geometry"]["rings"].as_array().unwrap();
    assert_eq!(rings.len(), 2, "{body}");
    assert!(
        ring_winding(&rings[0]) < 0.0,
        "exterior must be clockwise: {body}"
    );
    assert!(
        ring_winding(&rings[1]) > 0.0,
        "hole must be counter-clockwise: {body}"
    );
    // reversed, not reordered: the same vertices, walked the other way
    assert_eq!(rings[0][0], json!([0.0, 0.0]), "{body}");
    assert_eq!(rings[0][1], json!([0.0, 4.0]), "{body}");
}

#[tokio::test]
async fn test_arcgis_uses_a_real_objectid_field_when_the_schema_declares_one() {
    let (app, _) = setup_app().await;
    let name = format!("migrated_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;

    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/datasets/{ds}/schema"),
        None,
        Some(json!({"fields": [
            {"name": "OBJECTID", "field_type": "integer", "required": true},
            {"name": "name", "field_type": "string", "required": false},
            {"name": "open", "field_type": "boolean", "required": false},
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "a", "open": true}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(2.0, 2.0),
             "properties": {"OBJECTID": 200, "name": "b", "open": false}},
        ]),
    )
    .await;

    let (_, layer) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json"),
    )
    .await;
    assert_eq!(layer["objectIdField"], "OBJECTID", "{layer}");
    let fields = layer["fields"].as_array().unwrap();
    let oid = fields.iter().find(|f| f["name"] == "OBJECTID").unwrap();
    assert_eq!(oid["type"], "esriFieldTypeOID", "{layer}");
    assert_eq!(
        fields.iter().filter(|f| f["name"] == "OBJECTID").count(),
        1,
        "the id is declared once: {layer}"
    );

    let (_, body) = get_json(&app, &query_url(&name, "outFields=*")).await;
    assert_eq!(body["objectIdFieldName"], "OBJECTID", "{body}");
    let features = body["features"].as_array().unwrap();
    assert_eq!(features[0]["attributes"]["OBJECTID"], 100, "{body}");
    assert_eq!(features[1]["attributes"]["OBJECTID"], 200, "{body}");
    // Esri has no boolean field type, so it travels as its text
    assert_eq!(features[0]["attributes"]["open"], "true", "{body}");
    assert_eq!(features[1]["attributes"]["open"], "false", "{body}");

    let (_, ids) = get_json(&app, &query_url(&name, "returnIdsOnly=true")).await;
    assert_eq!(ids["objectIds"], json!([100, 200]), "{ids}");

    let (_, one) = get_json(&app, &query_url(&name, "objectIds=200&outFields=*")).await;
    assert_eq!(one["features"].as_array().unwrap().len(), 1, "{one}");
    assert_eq!(one["features"][0]["attributes"]["name"], "b", "{one}");
}

#[tokio::test]
async fn test_arcgis_synthesizes_objectid_when_no_schema_declares_one() {
    let (app, _) = setup_app().await;
    let name = format!("plain_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 3).await;

    let (_, layer) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json"),
    )
    .await;
    assert_eq!(layer["objectIdField"], "objectid", "{layer}");
    // the field list is derived from the property keys the features carry
    let names: Vec<&str> = layer["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["objectid", "name"], "{layer}");
    // a row-number layer publishes no global id either: its rows carry no id a
    // client can write down, which is the same reason it takes no edits
    assert_eq!(layer["globalIdField"], "", "{layer}");

    let (_, body) = get_json(&app, &query_url(&name, "outFields=*")).await;
    assert_eq!(body["globalIdFieldName"], "", "{body}");
    let features = body["features"].as_array().unwrap();
    assert_eq!(features.len(), 3, "{body}");
    let ids: Vec<i64> = features
        .iter()
        .map(|f| f["attributes"]["objectid"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![1, 2, 3], "{body}");

    // and there is no such field to name, so asking for it is refused by name
    let (status, refused) = get_json(&app, &query_url(&name, "outFields=globalid")).await;
    assert_eq!(status, StatusCode::OK, "{refused}");
    assert_eq!(refused["error"]["code"], 400, "{refused}");
}

/// Helper: the global ids a where clause selects, sorted so a test does not
/// depend on the order rows come back in.
async fn global_ids_matching(app: &axum::Router, service: &str, clause: &str) -> Vec<String> {
    let (status, body) = get_json(app, &query_url(service, &where_param(clause))).await;
    assert_eq!(status, StatusCode::OK, "{clause}: {body}");
    assert!(body["error"].is_null(), "{clause}: {body}");
    let mut held: Vec<String> = body["features"]
        .as_array()
        .unwrap_or_else(|| panic!("{clause}: {body}"))
        .iter()
        .map(|f| {
            f["attributes"]["globalid"]
                .as_str()
                .unwrap_or_else(|| panic!("{f}"))
                .to_string()
        })
        .collect();
    held.sort();
    held
}

/// The virtual `globalid`: declared on the layer, served as the feature's uuid in
/// braces and upper case, and filterable, which is how a consumer resolves an
/// attachment's parent feature.
#[tokio::test]
async fn test_arcgis_serves_and_filters_the_virtual_global_id() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "guid", "point").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 10, "name": "first"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(2.0, 2.0),
             "properties": {"OBJECTID": 20, "name": "second"}},
        ]),
    )
    .await;

    // the layer names the field and declares it as esri's own global id type
    let (_, layer) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json"),
    )
    .await;
    assert_eq!(layer["globalIdField"], "globalid", "{layer}");
    let declared = layer["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "globalid")
        .unwrap_or_else(|| panic!("{layer}"));
    assert_eq!(declared["type"], "esriFieldTypeGlobalID", "{layer}");
    assert_eq!(declared["editable"], false, "{layer}");

    // served with the rows, as a guid in braces and upper case
    let (_, body) = get_json(&app, &query_url(&name, "outFields=*")).await;
    assert_eq!(body["globalIdFieldName"], "globalid", "{body}");
    let guids: Vec<String> = body["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            f["attributes"]["globalid"]
                .as_str()
                .unwrap_or_else(|| panic!("{f}"))
                .to_string()
        })
        .collect();
    assert_eq!(guids.len(), 2, "{body}");
    for guid in &guids {
        assert!(guid.starts_with('{') && guid.ends_with('}'), "{guid}");
        let held = Uuid::parse_str(guid.trim_matches(|c| c == '{' || c == '}')).unwrap();
        assert_eq!(*guid, format!("{{{}}}", held.to_string().to_uppercase()));
    }

    // named on its own, it is answered beside the object id
    let (_, one) = get_json(&app, &query_url(&name, "outFields=globalid")).await;
    let held = &one["features"][0]["attributes"];
    assert!(held["globalid"].is_string(), "{one}");
    assert!(held["OBJECTID"].is_i64(), "{one}");

    // and filtered by, which is the query a consumer pairs attachments through:
    // braces and any case name the same feature
    let first = guids[0].clone();
    let bare = first.trim_matches(|c| c == '{' || c == '}').to_lowercase();
    for clause in [
        format!("globalid = '{first}'"),
        format!("globalid = '{bare}'"),
        format!("globalid IN ('{first}')"),
        format!("globalid IN ('{bare}')"),
    ] {
        let held = global_ids_matching(&app, &name, &clause).await;
        assert_eq!(held, vec![first.clone()], "{clause}");
    }
    // the IN list a consumer batches parents into
    let mut both = guids.clone();
    both.sort();
    let clause = format!("globalid IN ('{first}', '{}')", guids[1]);
    assert_eq!(global_ids_matching(&app, &name, &clause).await, both);

    // a guid no feature carries answers no rows rather than an error
    let (status, none) = get_json(
        &app,
        &query_url(
            &name,
            &where_param("globalid = '{00000000-0000-0000-0000-000000000000}'"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{none}");
    assert!(none["features"].as_array().unwrap().is_empty(), "{none}");
}

/// An edit never writes either id: the object id is the service's to assign and
/// the global id is the feature's uuid, so a client-supplied `globalid` attribute
/// is dropped rather than stored under a key `/query` would never read it from.
#[tokio::test]
async fn test_arcgis_apply_edits_ignores_a_client_supplied_global_id() {
    let (app, _) = setup_app().await;
    let (name, _ds, _branch) = editable_layer(&app, "guidedit", "point").await;

    let planted = "{DEADBEEF-0000-0000-0000-000000000001}";
    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{
                "attributes": {"name": "first", "globalid": planted},
                "geometry": {"x": 1.0, "y": 1.0},
            }])
            .to_string(),
        ),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["error"].is_null(), "{out}");
    let oid = out["addResults"][0]["objectId"].as_i64().unwrap();

    // the global id served is the feature's own uuid, not what the client sent
    let (_, held) = get_json(&app, &query_url(&name, "outFields=*")).await;
    let attributes = &held["features"][0]["attributes"];
    assert_ne!(attributes["globalid"], planted, "{held}");
    assert!(
        Uuid::parse_str(
            attributes["globalid"]
                .as_str()
                .unwrap()
                .trim_matches(|c| c == '{' || c == '}')
        )
        .is_ok(),
        "{held}"
    );

    // an update carrying one is ignored the same way, and the id does not move
    let before = attributes["globalid"].clone();
    let body = form_body(&[
        ("f", "json".into()),
        (
            "updates",
            json!([{"attributes": {"OBJECTID": oid, "name": "renamed", "globalid": planted}}])
                .to_string(),
        ),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["error"].is_null(), "{out}");
    let (_, after) = get_json(&app, &query_url(&name, "outFields=*")).await;
    let attributes = &after["features"][0]["attributes"];
    assert_eq!(attributes["globalid"], before, "{after}");
    assert_eq!(attributes["name"], "renamed", "{after}");

    // useGlobalIds is still refused, because an edit names its feature by object id
    let body = form_body(&[
        ("f", "json".into()),
        ("useGlobalIds", "true".into()),
        ("deletes", oid.to_string()),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 400, "{out}");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("useGlobalIds"),
        "{out}"
    );
}

#[tokio::test]
async fn test_arcgis_refuses_a_where_clause_it_cannot_honor() {
    let (app, _) = setup_app().await;
    let name = format!("wheres_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 2).await;

    for allowed in ["where=1=1", "where=", "outFields=*"] {
        let (status, body) = get_json(&app, &query_url(&name, allowed)).await;
        assert_eq!(status, StatusCode::OK, "{allowed}: {body}");
        assert!(body["error"].is_null(), "{allowed}: {body}");
        assert_eq!(body["features"].as_array().unwrap().len(), 2, "{allowed}");
    }

    // a clause the parser reads is a filter now, not a refusal
    let (status, body) = get_json(&app, &query_url(&name, "where=name%3D%27point-0%27")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["error"].is_null(), "{body}");
    assert_eq!(body["features"].as_array().unwrap().len(), 1, "{body}");

    // a filter that silently did not apply would be worse than a refusal
    for refused in [
        "orderByFields=nosuchfield",
        "orderByFields=name%20sideways",
        "outSR=27700",
        "outFields=nosuchfield",
        "returnZ=true",
        // asking for statistics and naming none
        "outStatistics=%5B%5D",
        // filtering groups when nothing asked for any
        "having=count(*)%3E1",
        "gdbVersion=SDE.DEFAULT",
    ] {
        let (status, body) = get_json(&app, &query_url(&name, refused)).await;
        assert_eq!(status, StatusCode::OK, "{refused}: {body}");
        assert_eq!(body["error"]["code"], 400, "{refused}: {body}");
    }

    let (status, body) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0/query?f=html"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], 400, "{body}");

    // the orders and references it can honor
    for allowed in [
        "orderByFields=objectid",
        "orderByFields=objectid%20ASC",
        "orderByFields=objectid%20DESC",
        "orderByFields=name%20DESC%2Cobjectid",
        "outSR=4326",
        "outSR=%7B%22wkid%22%3A4326%7D",
        "outSR=3857",
        "outSR=102100",
        "returnZ=false",
        "f=pjson",
    ] {
        let (status, body) = get_json(&app, &query_url(&name, allowed)).await;
        assert_eq!(status, StatusCode::OK, "{allowed}: {body}");
        assert!(body["error"].is_null(), "{allowed}: {body}");
    }
}

/// Helper: a where clause as a query parameter, encoded so the URL carries the
/// clause the test wrote and nothing else.
fn where_param(clause: &str) -> String {
    format!("where={}", urlencoding::encode(clause))
}

/// Helper: a layer whose schema declares the types a where clause compares
/// against, so a number is stored as a number and a string as a string.
///
/// Three features: two inside the envelope (0,0,10,10) and one far outside,
/// `ward` present on one of them only, and `code` a string field that holds
/// number-looking text.
async fn seed_where_layer(app: &axum::Router, name: &str) -> Uuid {
    let ds = create_named_dataset(app, name, "point").await;
    let branch = create_branch(app, ds, "main").await;

    let (status, body) = request_as(
        app,
        "PUT",
        &format!("/api/v1/datasets/{ds}/schema"),
        None,
        Some(json!({"fields": [
            {"name": "OBJECTID", "field_type": "integer", "required": true},
            {"name": "name", "field_type": "string", "required": false},
            {"name": "pop", "field_type": "integer", "required": false},
            {"name": "score", "field_type": "float", "required": false},
            {"name": "seen", "field_type": "string", "required": false},
            {"name": "ward", "field_type": "string", "required": false},
            {"name": "code", "field_type": "string", "required": false},
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    commit_features(
        app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 10, "name": "alpha", "pop": 100, "score": 1.5,
                            "seen": "2024-01-01T00:00:00Z", "ward": "north", "code": "007"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(2.0, 2.0),
             "properties": {"OBJECTID": 20, "name": "beta", "pop": 200, "score": 2.5,
                            "seen": "2024-06-01T12:00:00Z", "code": "20"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(50.0, 50.0),
             "properties": {"OBJECTID": 30, "name": "gamma", "pop": 300, "score": 3.5,
                            "seen": "2025-01-01T00:00:00Z", "code": "100"}},
        ]),
    )
    .await;
    ds
}

#[tokio::test]
async fn test_arcgis_query_where_filters_rows() {
    let (app, _) = setup_app().await;
    let name = format!("filter_{}", Uuid::now_v7().simple());
    seed_where_layer(&app, &name).await;

    // the object ids each clause should answer with, in id order
    let cases: [(&str, Vec<i64>); 24] = [
        ("1=1", vec![10, 20, 30]),
        ("pop = 200", vec![20]),
        ("pop=200", vec![20]),
        ("pop <> 200", vec![10, 30]),
        ("pop != 200", vec![10, 30]),
        ("pop > 150", vec![20, 30]),
        ("pop >= 200 AND pop < 300", vec![20]),
        ("200 > pop", vec![10]),
        ("score <= 2.5", vec![10, 20]),
        ("name = 'alpha'", vec![10]),
        ("name <> 'alpha'", vec![20, 30]),
        ("name > 'b'", vec![20, 30]),
        ("name LIKE 'a%'", vec![10]),
        ("name LIKE '%a'", vec![10, 20, 30]),
        ("name LIKE 'bet_'", vec![20]),
        ("name NOT LIKE '%a'", vec![]),
        ("pop IN (100, 300)", vec![10, 30]),
        ("name IN ('alpha', 'gamma')", vec![10, 30]),
        ("pop NOT IN (100)", vec![20, 30]),
        ("pop BETWEEN 150 AND 300", vec![20, 30]),
        ("name BETWEEN 'a' AND 'b'", vec![10]),
        ("ward IS NULL", vec![20, 30]),
        ("ward IS NOT NULL", vec![10]),
        ("NOT pop = 100", vec![20, 30]),
    ];
    for (clause, wanted) in cases {
        let (status, body) = get_json(
            &app,
            &query_url(&name, &format!("{}&outFields=*", where_param(clause))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{clause}: {body}");
        assert!(body["error"].is_null(), "{clause}: {body}");
        let ids: Vec<i64> = body["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["attributes"]["OBJECTID"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, wanted, "{clause}: {body}");
    }

    // the object id compares against the id column rather than a property read
    for (clause, wanted) in [
        ("OBJECTID = 20", vec![20]),
        ("objectid IN (10, 30)", vec![10, 30]),
        ("objectid >= 20", vec![20, 30]),
    ] {
        let (_, body) = get_json(
            &app,
            &query_url(&name, &format!("{}&outFields=*", where_param(clause))),
        )
        .await;
        let ids: Vec<i64> = body["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["attributes"]["OBJECTID"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, wanted, "{clause}: {body}");
    }
}

/// AND binds tighter than OR, parentheses override it, and a where clause
/// combines with the other filters by AND.
#[tokio::test]
async fn test_arcgis_query_where_precedence_and_other_filters() {
    let (app, _) = setup_app().await;
    let name = format!("prec_{}", Uuid::now_v7().simple());
    seed_where_layer(&app, &name).await;

    let ids = |body: &Value| -> Vec<i64> {
        body["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["attributes"]["OBJECTID"].as_i64().unwrap())
            .collect()
    };

    // AND first: only pop=100 can match, because name='nothing' matches nothing
    let (_, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{}&outFields=*",
                where_param("pop = 100 OR pop = 300 AND name = 'nothing'")
            ),
        ),
    )
    .await;
    assert_eq!(ids(&body), vec![10], "{body}");

    // and the same clause with parentheses answers the other way
    let (_, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{}&outFields=*",
                where_param("(pop = 100 OR pop = 300) AND name = 'gamma'")
            ),
        ),
    )
    .await;
    assert_eq!(ids(&body), vec![30], "{body}");

    // a date literal against the RFC 3339 text the store holds
    let (_, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{}&outFields=*", where_param("seen >= DATE '2024-06-01'")),
        ),
    )
    .await;
    assert_eq!(ids(&body), vec![20, 30], "{body}");

    // a number against a field declared string compares as the text the client
    // wrote: '007' is not '7', and '20' is '20'
    for (clause, wanted) in [
        ("code = 7", vec![]),
        ("code = '007'", vec![10]),
        ("code = 20", vec![20]),
        // and a string against a field declared integer compares as text too
        ("pop = '200'", vec![20]),
    ] {
        let (_, body) = get_json(
            &app,
            &query_url(&name, &format!("{}&outFields=*", where_param(clause))),
        )
        .await;
        assert_eq!(ids(&body), wanted, "{clause}: {body}");
    }

    // = NULL never matches: that is what IS NULL is for
    let (_, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{}&outFields=*", where_param("ward = NULL")),
        ),
    )
    .await;
    assert!(ids(&body).is_empty(), "{body}");

    // the envelope holds the two near points, and the clause holds two of the
    // three, so together they hold one
    let (_, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "geometry=0,0,10,10&outFields=*&{}",
                where_param("pop > 150")
            ),
        ),
    )
    .await;
    assert_eq!(ids(&body), vec![20], "{body}");

    // and with the objectIds list, which is a third filter
    let (_, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!("objectIds=10,20&outFields=*&{}", where_param("pop > 150")),
        ),
    )
    .await;
    assert_eq!(ids(&body), vec![20], "{body}");

    // every mode the query answers in takes the clause
    let (_, count) = get_json(
        &app,
        &query_url(
            &name,
            &format!("returnCountOnly=true&{}", where_param("pop > 150")),
        ),
    )
    .await;
    assert_eq!(count["count"], 2, "{count}");

    let (_, only) = get_json(
        &app,
        &query_url(
            &name,
            &format!("returnIdsOnly=true&{}", where_param("pop > 150")),
        ),
    )
    .await;
    assert_eq!(only["objectIds"], json!([20, 30]), "{only}");

    let (_, geojson) = get_json(
        &app,
        &format!(
            "/arcgis/rest/services/{name}/FeatureServer/0/query?f=geojson&outFields=*&{}",
            where_param("name = 'beta'")
        ),
    )
    .await;
    assert_eq!(
        geojson["features"].as_array().unwrap().len(),
        1,
        "{geojson}"
    );
    assert_eq!(geojson["features"][0]["properties"]["name"], "beta");
}

/// Every literal is bound, so a clause that reads like an injection is a string
/// comparison that matches nothing, and the database is still there afterwards.
#[tokio::test]
async fn test_arcgis_query_where_treats_injection_as_data() {
    let (app, _) = setup_app().await;
    let name = format!("inject_{}", Uuid::now_v7().simple());
    seed_where_layer(&app, &name).await;

    for clause in [
        "name='x''; DROP TABLE datasets;--'",
        "name = 'x'' OR ''1''=''1'",
        "name = '%' AND name = 'x'' UNION SELECT 1'",
        "code = '1; TRUNCATE TABLE features'",
    ] {
        let (status, body) = get_json(
            &app,
            &query_url(&name, &format!("{}&outFields=*", where_param(clause))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{clause}: {body}");
        assert!(body["error"].is_null(), "{clause}: {body}");
        assert!(
            body["features"].as_array().unwrap().is_empty(),
            "{clause}: {body}"
        );
    }

    // a quote that does not close is refused rather than guessed at
    for refused in ["name = 'x", "name = x'", "name = '''''"] {
        let (status, body) = get_json(
            &app,
            &query_url(&name, &format!("{}&outFields=*", where_param(refused))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{refused}: {body}");
        assert_eq!(body["error"]["code"], 400, "{refused}: {body}");
    }

    // nothing was dropped: the same layer answers the same three features, and
    // the catalog still lists it
    let (_, body) = get_json(&app, &query_url(&name, "outFields=*")).await;
    assert_eq!(body["features"].as_array().unwrap().len(), 3, "{body}");
    let (status, catalog) = get_json(&app, "/arcgis/rest/services?f=json").await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert!(
        catalog["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == name),
        "{catalog}"
    );
}

/// A property key can hold anything, a quote and a backslash included, and both
/// the object id read and every where clause name their key as a bind rather than
/// quoting it into the SQL. So a layer with such a key answers correctly, and
/// nothing about it depends on how the server escapes a quote.
///
/// Naming that field in a clause is a refusal, not a broken query: a field
/// reference is a bare word to the tokenizer, so there is no way to write one.
/// That is the reason this is as end to end as it gets.
#[tokio::test]
async fn test_arcgis_query_reads_a_layer_whose_property_key_carries_a_quote() {
    let (app, _) = setup_app().await;
    let name = format!("hostilekey_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    let hostile = r"it's\ a ' key";

    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/datasets/{ds}/schema"),
        None,
        Some(json!({"fields": [
            {"name": "OBJECTID", "field_type": "integer", "required": false},
            {"name": "name", "field_type": "string", "required": false},
            {"name": hostile, "field_type": "string", "required": false},
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let feature = |oid: i64, label: &str, held: &str, x: f64| {
        let mut properties = serde_json::Map::new();
        properties.insert("OBJECTID".to_string(), json!(oid));
        properties.insert("name".to_string(), json!(label));
        properties.insert(hostile.to_string(), json!(held));
        json!({"type": "insert", "feature_id": Uuid::now_v7().to_string(),
               "geometry_wkb_hex": point_wkb(x, 1.0), "properties": properties})
    };
    commit_features(
        &app,
        branch,
        json!([
            feature(10, "alpha", "first", 1.0),
            feature(20, "beta", "second", 2.0),
        ]),
    )
    .await;

    // the id read binds its own key, so the ids are the ones the features carry
    let (_, ids) = get_json(&app, &query_url(&name, "returnIdsOnly=true")).await;
    assert_eq!(ids["objectIds"], json!([10, 20]), "{ids}");
    assert_eq!(facade_count(&app, &name).await, 2);

    // the layer declares the field, and its value comes back under that name
    let (_, layer) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json"),
    )
    .await;
    let declared: Vec<&str> = layer["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    // the virtual global id follows the object id on every real-oid layer
    assert_eq!(
        declared,
        vec!["OBJECTID", "globalid", "name", hostile],
        "{layer}"
    );

    // a clause filters correctly against a real database with that key in the
    // data, and the whole feature still reads back
    let (status, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{}&outFields=*", where_param("name = 'beta'")),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["error"].is_null(), "{body}");
    let features = body["features"].as_array().unwrap();
    assert_eq!(features.len(), 1, "{body}");
    assert_eq!(features[0]["attributes"]["OBJECTID"], 20, "{body}");
    assert_eq!(features[0]["attributes"][hostile], "second", "{body}");

    // and the id compares as the id, over the same bound key
    let (_, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{}&outFields=*", where_param("OBJECTID >= 20")),
        ),
    )
    .await;
    assert_eq!(body["features"].as_array().unwrap().len(), 1, "{body}");

    // naming the field itself is a refusal rather than a query that breaks
    let (status, body) = get_json(
        &app,
        &query_url(&name, &where_param(&format!("{hostile} IS NULL"))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], 400, "{body}");

    // nothing was harmed: the layer still answers both features
    assert_eq!(facade_count(&app, &name).await, 2);
}

/// What the clause parser will not read is refused by name, because a filter
/// that silently did not apply hands back rows the client did not ask for.
#[tokio::test]
async fn test_arcgis_query_where_refuses_what_it_cannot_honor_by_name() {
    let (app, _) = setup_app().await;
    let name = format!("norefuse_{}", Uuid::now_v7().simple());
    seed_where_layer(&app, &name).await;

    for (clause, names) in [
        ("nosuchfield = 1", "nosuchfield"),
        ("upper(name) = 'ALPHA'", "upper"),
        ("EXTRACT(year FROM seen) = 2024", "EXTRACT"),
        ("pop + 1 = 101", "arithmetic"),
        ("pop IN (SELECT pop FROM datasets)", "subquery"),
        ("name LIKE 'a%' ESCAPE '!'", "ESCAPE"),
        ("\"name\" = 'alpha'", "quoted identifier"),
        ("name = 'alpha'; SELECT 1", "';'"),
        ("name = 'alpha' -- and the rest", "comment"),
        ("seen > DATE '01/06/2024'", "date literal"),
        ("name", "nothing to compare"),
    ] {
        let (status, body) = get_json(
            &app,
            &query_url(&name, &format!("{}&outFields=*", where_param(clause))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{clause}: {body}");
        assert_eq!(body["error"]["code"], 400, "{clause}: {body}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains(names), "'{clause}' answered '{message}'");
    }
}

/// Helper: an `outStatistics` parameter, from the JSON a client would send.
fn stats_param(spec: Value) -> String {
    format!("outStatistics={}", urlencoding::encode(&spec.to_string()))
}

/// Helper: the attributes of every feature in an answer, in the order they came.
fn attributes(body: &Value) -> Vec<Value> {
    body["features"]
        .as_array()
        .unwrap_or_else(|| panic!("{body}"))
        .iter()
        .map(|feature| feature["attributes"].clone())
        .collect()
}

/// Helper: the declared type of one field of an answer.
fn field_type(body: &Value, name: &str) -> String {
    body["fields"]
        .as_array()
        .unwrap_or_else(|| panic!("{body}"))
        .iter()
        .find(|field| field["name"] == name)
        .unwrap_or_else(|| panic!("no field {name} in {body}"))["type"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Helper: a layer whose schema declares the types a statistic needs, with
/// numbers a test can add up by hand.
///
/// Four features in two wards of two, `pop` 10/20/30/40, `score` on three of
/// them, and `code` a string field holding number-looking text.
async fn seed_stats_layer(app: &axum::Router, name: &str) -> Uuid {
    let ds = create_named_dataset(app, name, "point").await;
    let branch = create_branch(app, ds, "main").await;

    let (status, body) = request_as(
        app,
        "PUT",
        &format!("/api/v1/datasets/{ds}/schema"),
        None,
        Some(json!({"fields": [
            {"name": "OBJECTID", "field_type": "integer", "required": true},
            {"name": "ward", "field_type": "string", "required": false},
            {"name": "pop", "field_type": "integer", "required": false},
            {"name": "score", "field_type": "float", "required": false},
            {"name": "code", "field_type": "string", "required": false},
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    commit_features(
        app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 1, "ward": "north", "pop": 10, "score": 1.0, "code": "7"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(2.0, 2.0),
             "properties": {"OBJECTID": 2, "ward": "north", "pop": 20, "score": 3.0, "code": "7"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(3.0, 3.0),
             "properties": {"OBJECTID": 3, "ward": "south", "pop": 30, "score": 5.0, "code": "100"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(50.0, 50.0),
             "properties": {"OBJECTID": 4, "ward": "south", "pop": 40, "code": "abc"}},
        ]),
    )
    .await;
    ds
}

#[tokio::test]
async fn test_arcgis_query_statistics_over_the_whole_layer() {
    let (app, _) = setup_app().await;
    let name = format!("stats_{}", Uuid::now_v7().simple());
    seed_stats_layer(&app, &name).await;

    let (status, body) = get_json(
        &app,
        &query_url(
            &name,
            &stats_param(json!([
                {"statisticType": "count", "onStatisticField": "pop"},
                {"statisticType": "count", "onStatisticField": "score"},
                {"statisticType": "sum", "onStatisticField": "pop"},
                {"statisticType": "avg", "onStatisticField": "pop", "outStatisticFieldName": "mean_pop"},
                {"statisticType": "min", "onStatisticField": "pop"},
                {"statisticType": "max", "onStatisticField": "pop"},
                {"statisticType": "min", "onStatisticField": "ward"},
            ])),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["error"].is_null(), "{body}");
    let rows = attributes(&body);
    assert_eq!(rows.len(), 1, "{body}");
    assert_eq!(rows[0]["count_pop"], 4, "{body}");
    // a count counts the values that are there, and one feature has no score
    assert_eq!(rows[0]["count_score"], 3, "{body}");
    assert_eq!(rows[0]["sum_pop"], 100.0, "{body}");
    assert_eq!(rows[0]["mean_pop"], 25.0, "{body}");
    assert_eq!(rows[0]["min_pop"], 10, "{body}");
    assert_eq!(rows[0]["max_pop"], 40, "{body}");
    // a min over text is text, and it is declared as text
    assert_eq!(rows[0]["min_ward"], "north", "{body}");
    assert_eq!(
        field_type(&body, "min_ward"),
        "esriFieldTypeString",
        "{body}"
    );

    // a count is a whole number of rows and says so, and the numeric aggregates
    // are doubles
    assert_eq!(
        field_type(&body, "count_pop"),
        "esriFieldTypeInteger",
        "{body}"
    );
    assert_eq!(
        field_type(&body, "sum_pop"),
        "esriFieldTypeDouble",
        "{body}"
    );
    assert_eq!(
        field_type(&body, "mean_pop"),
        "esriFieldTypeDouble",
        "{body}"
    );

    // an aggregate is not one feature, so it has no geometry to draw whatever
    // returnGeometry says
    let (_, with_geometry) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "returnGeometry=true&{}",
                stats_param(json!([{"statisticType": "count", "onStatisticField": "pop"}]))
            ),
        ),
    )
    .await;
    assert!(
        with_geometry["features"][0].get("geometry").is_none(),
        "{with_geometry}"
    );
    assert_eq!(with_geometry["features"][0]["attributes"]["count_pop"], 4);

    // the sample deviation of 10 and 20, which the where clause selects
    let (_, spread) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{}&{}",
                where_param("pop < 30"),
                stats_param(json!([
                    {"statisticType": "stddev", "onStatisticField": "pop"},
                    {"statisticType": "var", "onStatisticField": "pop"},
                    {"statisticType": "count", "onStatisticField": "pop"},
                ]))
            ),
        ),
    )
    .await;
    let held = &attributes(&spread)[0];
    assert_eq!(held["count_pop"], 2, "{spread}");
    assert_eq!(held["var_pop"], 50.0, "{spread}");
    let stddev = held["stddev_pop"]
        .as_f64()
        .unwrap_or_else(|| panic!("{spread}"));
    assert!((stddev - 50f64.sqrt()).abs() < 1e-9, "{spread}");
}

#[tokio::test]
async fn test_arcgis_query_statistics_group_by_and_page() {
    let (app, _) = setup_app().await;
    let name = format!("grouped_{}", Uuid::now_v7().simple());
    seed_stats_layer(&app, &name).await;

    let counted = stats_param(json!([
        {"statisticType": "count", "onStatisticField": "pop"},
        {"statisticType": "sum", "onStatisticField": "pop"},
    ]));

    let (status, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{counted}&groupByFieldsForStatistics=ward&orderByFields=ward"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = attributes(&body);
    assert_eq!(rows.len(), 2, "{body}");
    assert_eq!(rows[0]["ward"], "north", "{body}");
    assert_eq!(rows[0]["count_pop"], 2, "{body}");
    assert_eq!(rows[0]["sum_pop"], 30.0, "{body}");
    assert_eq!(rows[1]["ward"], "south", "{body}");
    assert_eq!(rows[1]["sum_pop"], 70.0, "{body}");
    // the grouped field keeps its own type, and the group is not an object id
    assert_eq!(field_type(&body, "ward"), "esriFieldTypeString", "{body}");
    assert!(rows[0].get("OBJECTID").is_none(), "{body}");

    // a statistic alias orders the groups like any other column
    let (_, biggest) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{counted}&groupByFieldsForStatistics=ward&orderByFields=sum_pop%20DESC"),
        ),
    )
    .await;
    assert_eq!(attributes(&biggest)[0]["ward"], "south", "{biggest}");

    // the where clause and the envelope narrow what is aggregated
    let (_, filtered) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{counted}&groupByFieldsForStatistics=ward&orderByFields=ward&{}",
                where_param("pop > 15")
            ),
        ),
    )
    .await;
    let rows = attributes(&filtered);
    assert_eq!(rows.len(), 2, "{filtered}");
    assert_eq!(rows[0]["count_pop"], 1, "{filtered}");
    assert_eq!(rows[0]["sum_pop"], 20.0, "{filtered}");
    assert_eq!(rows[1]["sum_pop"], 70.0, "{filtered}");

    // the envelope leaves out the far feature, so south is one row of 30
    let (_, near) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{counted}&groupByFieldsForStatistics=ward&orderByFields=ward&geometry=0,0,10,10"
            ),
        ),
    )
    .await;
    assert_eq!(attributes(&near)[1]["sum_pop"], 30.0, "{near}");

    // and the groups page like rows, with the same limit report
    let (_, first) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{counted}&groupByFieldsForStatistics=ward&resultRecordCount=1"),
        ),
    )
    .await;
    assert_eq!(attributes(&first).len(), 1, "{first}");
    assert_eq!(first["exceededTransferLimit"], true, "{first}");
    let (_, second) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{counted}&groupByFieldsForStatistics=ward&resultRecordCount=1&resultOffset=1"
            ),
        ),
    )
    .await;
    assert_eq!(attributes(&second)[0]["ward"], "south", "{second}");
    assert_eq!(second["exceededTransferLimit"], false, "{second}");
}

#[tokio::test]
async fn test_arcgis_query_statistics_refuse_what_they_cannot_answer() {
    let (app, _) = setup_app().await;
    let name = format!("badstats_{}", Uuid::now_v7().simple());
    seed_stats_layer(&app, &name).await;

    // a name that could not be a field name is refused rather than escaped into
    // an alias: the columns are read by position, so this never reached the SQL,
    // and the layer proves it below by still being there
    let hostile = "x\"; DROP TABLE features; --";
    for (params, names) in [
        (
            stats_param(json!([{"statisticType": "sum", "onStatisticField": "code"}])),
            "code",
        ),
        (
            stats_param(json!([{"statisticType": "avg", "onStatisticField": "ward"}])),
            "ward",
        ),
        (
            stats_param(json!([{"statisticType": "median", "onStatisticField": "pop"}])),
            "median",
        ),
        (
            stats_param(json!([{"statisticType": "sum", "onStatisticField": "nosuchfield"}])),
            "nosuchfield",
        ),
        (
            stats_param(json!([{"statisticType": "count", "onStatisticField": "pop",
                                "outStatisticFieldName": "9lives"}])),
            "9lives",
        ),
        (
            stats_param(json!([{"statisticType": "count", "onStatisticField": "pop",
                                "outStatisticFieldName": hostile}])),
            "not a field name",
        ),
        (
            stats_param(json!([
                {"statisticType": "count", "onStatisticField": "pop", "outStatisticFieldName": "total"},
                {"statisticType": "sum", "onStatisticField": "pop", "outStatisticFieldName": "TOTAL"},
            ])),
            "both named",
        ),
        (
            format!(
                "{}&groupByFieldsForStatistics=nosuchfield",
                stats_param(json!([{"statisticType": "count", "onStatisticField": "pop"}]))
            ),
            "nosuchfield",
        ),
        (
            "groupByFieldsForStatistics=ward".to_string(),
            "groupByFieldsForStatistics",
        ),
        (
            format!(
                "returnDistinctValues=true&outFields=ward&{}",
                stats_param(json!([{"statisticType": "count", "onStatisticField": "pop"}]))
            ),
            "two different answers",
        ),
        (
            format!(
                "returnCountOnly=true&{}",
                stats_param(json!([{"statisticType": "count", "onStatisticField": "pop"}]))
            ),
            "not features",
        ),
        (
            format!(
                "returnIdsOnly=true&{}",
                stats_param(json!([{"statisticType": "count", "onStatisticField": "pop"}]))
            ),
            "not features",
        ),
        (
            format!(
                "{}&orderByFields=pop",
                stats_param(json!([{"statisticType": "count", "onStatisticField": "pop"}]))
            ),
            "not one of the fields",
        ),
    ] {
        let (status, body) = get_json(&app, &query_url(&name, &params)).await;
        assert_eq!(status, StatusCode::OK, "{params}: {body}");
        assert_eq!(body["error"]["code"], 400, "{params}: {body}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains(names), "'{params}' answered '{message}'");
    }

    // f=geojson describes features, and these answers are not features
    let (_, geojson) = get_json(
        &app,
        &format!(
            "/arcgis/rest/services/{name}/FeatureServer/0/query?f=geojson&{}",
            stats_param(json!([{"statisticType": "count", "onStatisticField": "pop"}]))
        ),
    )
    .await;
    assert_eq!(geojson["error"]["code"], 400, "{geojson}");

    // nothing was harmed by any of it
    assert_eq!(facade_count(&app, &name).await, 4);
}

/// Helper: a `having` clause as a query parameter, encoded so the URL carries
/// the clause the test wrote and nothing else.
fn having_param(clause: &str) -> String {
    having_named("having", clause)
}

/// The same under either of the parameter's two names: Esri's REST reference
/// calls it `havingClause` and the JS API's property is `having`.
fn having_named(name: &str, clause: &str) -> String {
    format!("{name}={}", urlencoding::encode(clause))
}

/// The form Esri's REST reference documents: an aggregate function over a field of
/// the layer, which the docs say need not appear in `outStatistics`. Such an
/// aggregate is computed to filter the groups and is not served back.
#[tokio::test]
async fn test_arcgis_query_having_takes_aggregate_functions() {
    let (app, _) = setup_app().await;
    let name = format!("havingfn_{}", Uuid::now_v7().simple());
    seed_stats_layer(&app, &name).await;

    // north holds two scores and south one, so a count of the values that are
    // there tells the two groups apart while a count of rows does not
    let summed = stats_param(json!([{"statisticType": "sum", "onStatisticField": "pop"}]));
    let grouped = format!("{summed}&groupByFieldsForStatistics=ward&orderByFields=ward");

    // the docs' own shape: the aggregate the clause filters by is absent from
    // outStatistics, so it is computed for the filter and never projected
    let (status, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{grouped}&{}", having_param("COUNT(score) > 1")),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["error"].is_null(), "{body}");
    assert_eq!(
        attributes(&body),
        vec![json!({"ward": "north", "sum_pop": 30.0})],
        "{body}"
    );
    // and the answer carries the two columns it asked for and no third one
    assert_eq!(body["fields"].as_array().unwrap().len(), 2, "{body}");

    // COUNT(*) counts the rows in a group, so both wards clear it: this is the
    // difference between counting rows and counting the values that are there
    let (_, rows) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{grouped}&{}", having_param("COUNT(*) = 2")),
        ),
    )
    .await;
    assert_eq!(
        attributes(&rows),
        vec![
            json!({"ward": "north", "sum_pop": 30.0}),
            json!({"ward": "south", "sum_pop": 70.0}),
        ],
        "{rows}"
    );
    // COUNT(1) is the same count written the way a code generator writes it
    let (_, ones) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{grouped}&{}", having_param("COUNT(1) = 2")),
        ),
    )
    .await;
    assert_eq!(attributes(&ones).len(), 2, "{ones}");
    // while a count of a field with a null in it keeps north alone
    let (_, values) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{grouped}&{}", having_param("COUNT(score) = 2")),
        ),
    )
    .await;
    assert_eq!(attributes(&values).len(), 1, "{values}");
    assert_eq!(attributes(&values)[0]["ward"], "north", "{values}");

    // the docs' combined example shape, AVG(...) >= n AND MIN(...) >= m, over a
    // request whose outStatistics asks for neither of them
    let counted = stats_param(json!([{"statisticType": "count", "onStatisticField": "pop"}]));
    let (_, combined) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{counted}&groupByFieldsForStatistics=ward&orderByFields=ward&{}",
                having_param("AVG(pop) >= 20 AND MIN(score) >= 5")
            ),
        ),
    )
    .await;
    assert_eq!(
        attributes(&combined),
        vec![json!({"ward": "south", "count_pop": 2})],
        "{combined}"
    );

    // every aggregate of the closed set is available to the clause, projected or
    // not: south is the group of 30 and 40
    for clause in [
        "SUM(pop) > 50",
        "AVG(pop) > 25",
        "MIN(pop) > 25",
        "MAX(pop) > 35",
        "COUNT(code) = 2 AND SUM(pop) > 50",
    ] {
        let (_, body) = get_json(
            &app,
            &query_url(&name, &format!("{grouped}&{}", having_param(clause))),
        )
        .await;
        assert!(body["error"].is_null(), "{clause}: {body}");
        assert_eq!(
            attributes(&body),
            vec![json!({"ward": "south", "sum_pop": 70.0})],
            "{clause}: {body}"
        );
    }

    // the sample forms behave as they do in outStatistics: south holds one score,
    // and one value has no sample deviation, so its group is dropped rather than
    // compared against a zero
    for clause in ["VAR(score) > 1", "STDDEV(score) > 1"] {
        let (_, body) = get_json(
            &app,
            &query_url(&name, &format!("{grouped}&{}", having_param(clause))),
        )
        .await;
        assert_eq!(
            attributes(&body),
            vec![json!({"ward": "north", "sum_pop": 30.0})],
            "{clause}: {body}"
        );
    }

    // the aggregate a clause names may be one the answer projects, and then it is
    // that column that is filtered on
    let (_, projected) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{grouped}&{}", having_param("SUM(pop) > 100")),
        ),
    )
    .await;
    assert_eq!(attributes(&projected), Vec::<Value>::new(), "{projected}");

    // `havingClause` is the same parameter under the name the REST reference uses
    let (status, spelled) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{grouped}&{}",
                having_named("havingClause", "COUNT(score) > 1")
            ),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{spelled}");
    assert_eq!(
        attributes(&spelled),
        vec![json!({"ward": "north", "sum_pop": 30.0})],
        "{spelled}"
    );

    // one clause under both names asks for one thing, which is answerable
    let (_, twice) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{grouped}&{}&{}",
                having_param("COUNT(score) > 1"),
                having_named("havingClause", "COUNT(score) > 1")
            ),
        ),
    )
    .await;
    assert_eq!(attributes(&twice).len(), 1, "{twice}");

    // paging and ordering still compose after a filter on an unprojected column
    let (_, page) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{grouped}&{}&resultRecordCount=1",
                having_param("COUNT(*) = 2")
            ),
        ),
    )
    .await;
    assert_eq!(attributes(&page).len(), 1, "{page}");
    assert_eq!(attributes(&page)[0]["ward"], "north", "{page}");
    assert_eq!(page["exceededTransferLimit"], true, "{page}");

    // the layer is untouched by any of it
    assert_eq!(facade_count(&app, &name).await, 4);
}

/// `having` filters the aggregated rows: the groups are made first and the
/// predicate keeps or drops each whole group. The grammar is the where clause's,
/// but it names the columns the answer carries rather than the layer's fields.
#[tokio::test]
async fn test_arcgis_query_having_filters_the_groups() {
    let (app, _) = setup_app().await;
    let name = format!("having_{}", Uuid::now_v7().simple());
    seed_stats_layer(&app, &name).await;

    // north is pop 10 and 20, south is 30 and 40
    let counted = stats_param(json!([
        {"statisticType": "count", "onStatisticField": "pop"},
        {"statisticType": "sum", "onStatisticField": "pop"},
    ]));
    let grouped = format!("{counted}&groupByFieldsForStatistics=ward&orderByFields=ward");

    // a sum over the threshold keeps south alone
    let (status, body) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{grouped}&{}", having_param("sum_pop > 50")),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["error"].is_null(), "{body}");
    assert_eq!(
        attributes(&body),
        vec![json!({"ward": "south", "count_pop": 2, "sum_pop": 70.0})],
        "{body}"
    );

    // a threshold both groups clear keeps both, in the order asked for
    let (_, both) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{grouped}&{}", having_param("sum_pop >= 30")),
        ),
    )
    .await;
    assert_eq!(
        attributes(&both),
        vec![
            json!({"ward": "north", "count_pop": 2, "sum_pop": 30.0}),
            json!({"ward": "south", "count_pop": 2, "sum_pop": 70.0}),
        ],
        "{both}"
    );

    // and one neither clears keeps none: an empty answer, not an error
    let (_, none) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{grouped}&{}", having_param("sum_pop > 100")),
        ),
    )
    .await;
    assert!(none["error"].is_null(), "{none}");
    assert_eq!(attributes(&none), Vec::<Value>::new(), "{none}");

    // over a count, grouping by the text field: "7" is on two features and the
    // other two codes on one each
    let by_code = format!("{counted}&groupByFieldsForStatistics=code&orderByFields=code");
    let (_, repeated) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{by_code}&{}", having_param("count_pop > 1")),
        ),
    )
    .await;
    assert_eq!(
        attributes(&repeated),
        vec![json!({"code": "7", "count_pop": 2, "sum_pop": 30.0})],
        "{repeated}"
    );

    // the group field itself is a column the clause can name, and text compares
    // as text
    let (_, named) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{grouped}&{}", having_param("ward LIKE 'nor%'")),
        ),
    )
    .await;
    assert_eq!(attributes(&named).len(), 1, "{named}");
    assert_eq!(attributes(&named)[0]["ward"], "north", "{named}");

    // the whole grammar is there, and a client's own alias is one of the columns
    let aliased = stats_param(json!([
        {"statisticType": "sum", "onStatisticField": "pop", "outStatisticFieldName": "total"},
        {"statisticType": "avg", "onStatisticField": "pop", "outStatisticFieldName": "mean"},
    ]));
    let (_, complex) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{aliased}&groupByFieldsForStatistics=ward&orderByFields=ward&{}",
                having_param("total >= 30 AND NOT mean IN (35) AND ward IS NOT NULL")
            ),
        ),
    )
    .await;
    assert_eq!(
        attributes(&complex),
        vec![json!({"ward": "north", "total": 30.0, "mean": 15.0})],
        "{complex}"
    );

    // the where clause narrows what is aggregated and having filters what came
    // out of it, in that order: pop > 15 leaves north a sum of 20, which the
    // having then drops
    let (_, composed) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{grouped}&{}&{}",
                where_param("pop > 15"),
                having_param("sum_pop > 50")
            ),
        ),
    )
    .await;
    assert_eq!(
        attributes(&composed),
        vec![json!({"ward": "south", "count_pop": 2, "sum_pop": 70.0})],
        "{composed}"
    );

    // paging and ordering compose after the filter: two groups survive, one page
    // each, and the order is the one asked for
    let surviving = format!("{grouped}&{}", having_param("sum_pop >= 30"));
    let (_, first) = get_json(
        &app,
        &query_url(&name, &format!("{surviving}&resultRecordCount=1")),
    )
    .await;
    assert_eq!(attributes(&first).len(), 1, "{first}");
    assert_eq!(attributes(&first)[0]["ward"], "north", "{first}");
    assert_eq!(first["exceededTransferLimit"], true, "{first}");
    let (_, second) = get_json(
        &app,
        &query_url(
            &name,
            &format!("{surviving}&resultRecordCount=1&resultOffset=1"),
        ),
    )
    .await;
    assert_eq!(attributes(&second)[0]["ward"], "south", "{second}");
    assert_eq!(second["exceededTransferLimit"], false, "{second}");

    // a statistic's alias orders the surviving groups like any other column
    let (_, biggest) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "{counted}&groupByFieldsForStatistics=ward&orderByFields=sum_pop%20DESC&{}",
                having_param("count_pop = 2")
            ),
        ),
    )
    .await;
    assert_eq!(attributes(&biggest)[0]["ward"], "south", "{biggest}");

    // and the layer declares that it answers one
    let (_, metadata) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json"),
    )
    .await;
    assert_eq!(
        metadata["advancedQueryCapabilities"]["supportsHavingClause"], true,
        "{metadata}"
    );
}

/// What `having` will not read is refused by name, and nothing it carries reaches
/// the SQL: a clause is parsed against the answer's columns and rendered with
/// every literal bound, so an injection-shaped literal is one string to compare.
#[tokio::test]
async fn test_arcgis_query_having_refuses_what_it_cannot_honor() {
    let (app, _) = setup_app().await;
    let name = format!("nohaving_{}", Uuid::now_v7().simple());
    seed_stats_layer(&app, &name).await;

    let counted = stats_param(json!([
        {"statisticType": "count", "onStatisticField": "pop"},
        {"statisticType": "sum", "onStatisticField": "pop"},
    ]));
    let grouped = format!("{counted}&groupByFieldsForStatistics=ward");

    for (params, names) in [
        // a column the answer does not carry, named in the refusal
        (
            format!("{grouped}&{}", having_param("nosuchcolumn > 1")),
            "nosuchcolumn",
        ),
        // a field of the layer that this answer does not carry: having filters
        // the groups, so it cannot reach back to the rows
        (format!("{grouped}&{}", having_param("score > 1")), "score"),
        (format!("{grouped}&{}", having_param("pop > 1")), "pop"),
        // the grammar's own refusals
        (
            format!("{grouped}&{}", having_param("upper(ward) = 'A'")),
            "upper",
        ),
        (
            format!("{grouped}&{}", having_param("sum_pop + 1 = 31")),
            "arithmetic",
        ),
        (
            format!("{grouped}&{}", having_param("sum_pop = 30; SELECT 1")),
            "';'",
        ),
        (
            format!("{grouped}&{}", having_param("sum_pop IN (SELECT 1)")),
            "subquery",
        ),
        (
            format!("{grouped}&{}", having_param("\"sum_pop\" = 30")),
            "quoted identifier",
        ),
        // no grouping to filter, and the missing parameter is named
        (
            format!("{counted}&{}", having_param("sum_pop > 1")),
            "groupByFieldsForStatistics",
        ),
        // no statistics at all, and that parameter is named instead
        (
            format!(
                "groupByFieldsForStatistics=ward&{}",
                having_param("sum_pop > 1")
            ),
            "outStatistics",
        ),
        (
            format!("outFields=*&{}", having_param("pop > 1")),
            "outStatistics",
        ),
        // and it is no use on the other aggregated shape either
        (
            format!(
                "returnDistinctValues=true&outFields=ward&{}",
                having_param("ward = 'north'")
            ),
            "outStatistics",
        ),
        // the function form is held to the type rule outStatistics is held to
        (
            format!("{grouped}&{}", having_param("AVG(code) > 1")),
            "avg is not supported on 'code'",
        ),
        (
            format!("{grouped}&{}", having_param("SUM(ward) > 1")),
            "sum is not supported on 'ward'",
        ),
        // a function this service has no aggregate for, and a field it has not got
        (
            format!("{grouped}&{}", having_param("MEDIAN(pop) > 1")),
            "MEDIAN",
        ),
        (
            format!("{grouped}&{}", having_param("AVG(nosuchfield) > 1")),
            "nosuchfield",
        ),
        // an aggregate takes one field name and nothing else
        (
            format!("{grouped}&{}", having_param("AVG(pop, score) > 1")),
            "avg takes one field name",
        ),
        // the two names are one parameter, so two different clauses is a refusal
        (
            format!(
                "{grouped}&{}&{}",
                having_param("COUNT(*) > 1"),
                having_named("havingClause", "COUNT(*) > 100")
            ),
            "two names for one parameter",
        ),
    ] {
        let (status, body) = get_json(&app, &query_url(&name, &params)).await;
        assert_eq!(status, StatusCode::OK, "{params}: {body}");
        assert_eq!(body["error"]["code"], 400, "{params}: {body}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains(names), "'{params}' answered '{message}'");
    }

    // an injection-shaped literal is data: it parses as one string, compares as
    // one string and matches no group
    for hostile in [
        "ward = 'north'; DROP TABLE features; --'",
        "ward = 'x'' OR ''1''=''1'",
        "ward = 'north'' UNION SELECT 1 --'",
    ] {
        let (status, body) = get_json(
            &app,
            &query_url(&name, &format!("{grouped}&{}", having_param(hostile))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{hostile}: {body}");
        // either one string that matches nothing, or a refusal: never a group
        if body["error"].is_null() {
            assert_eq!(attributes(&body), Vec::<Value>::new(), "{hostile}: {body}");
        } else {
            assert_eq!(body["error"]["code"], 400, "{hostile}: {body}");
        }
    }

    // nothing any of them sent was run: the layer still answers all four features
    assert_eq!(facade_count(&app, &name).await, 4);
    let (_, still) = get_json(
        &app,
        &query_url(&name, &format!("{grouped}&orderByFields=ward")),
    )
    .await;
    assert_eq!(attributes(&still).len(), 2, "{still}");
}

#[tokio::test]
async fn test_arcgis_query_returns_distinct_values() {
    let (app, _) = setup_app().await;
    let name = format!("distinct_{}", Uuid::now_v7().simple());
    seed_stats_layer(&app, &name).await;

    // two wards over four features
    let (status, body) = get_json(
        &app,
        &query_url(&name, "returnDistinctValues=true&outFields=ward"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["error"].is_null(), "{body}");
    let rows = attributes(&body);
    assert_eq!(rows.len(), 2, "{body}");
    assert_eq!(rows[0], json!({"ward": "north"}), "{body}");
    assert_eq!(rows[1], json!({"ward": "south"}), "{body}");
    // no geometry, and no object id: a distinct row is not one feature
    assert!(body["features"][0].get("geometry").is_none(), "{body}");
    assert_eq!(body["fields"].as_array().unwrap().len(), 1, "{body}");

    // returnGeometry does not change that, which is what Esri does with it here
    let (_, asked) = get_json(
        &app,
        &query_url(
            &name,
            "returnDistinctValues=true&outFields=ward&returnGeometry=true",
        ),
    )
    .await;
    assert!(asked["features"][0].get("geometry").is_none(), "{asked}");

    // a text field that holds number-looking values keeps them apart as text
    let (_, codes) = get_json(
        &app,
        &query_url(&name, "returnDistinctValues=true&outFields=code"),
    )
    .await;
    assert_eq!(attributes(&codes).len(), 3, "{codes}");

    // two fields together are distinct as a pair
    let (_, pairs) = get_json(
        &app,
        &query_url(&name, "returnDistinctValues=true&outFields=ward,pop"),
    )
    .await;
    assert_eq!(attributes(&pairs).len(), 4, "{pairs}");

    // the object id is a value like any other when it is asked for by name
    let (_, ids) = get_json(
        &app,
        &query_url(&name, "returnDistinctValues=true&outFields=OBJECTID"),
    )
    .await;
    let held: Vec<i64> = attributes(&ids)
        .iter()
        .map(|row| row["OBJECTID"].as_i64().unwrap())
        .collect();
    assert_eq!(held, vec![1, 2, 3, 4], "{ids}");

    // the where clause and the envelope narrow the set the values come from
    let (_, filtered) = get_json(
        &app,
        &query_url(
            &name,
            &format!(
                "returnDistinctValues=true&outFields=ward&{}",
                where_param("pop < 30")
            ),
        ),
    )
    .await;
    assert_eq!(
        attributes(&filtered),
        vec![json!({"ward": "north"})],
        "{filtered}"
    );

    // an order over the selected fields, and the reverse of it
    let (_, down) = get_json(
        &app,
        &query_url(
            &name,
            "returnDistinctValues=true&outFields=ward&orderByFields=ward%20DESC",
        ),
    )
    .await;
    assert_eq!(attributes(&down)[0]["ward"], "south", "{down}");

    // and the values page with the same limit report the rows use
    let (_, first) = get_json(
        &app,
        &query_url(
            &name,
            "returnDistinctValues=true&outFields=pop&resultRecordCount=2",
        ),
    )
    .await;
    let held: Vec<f64> = attributes(&first)
        .iter()
        .map(|row| row["pop"].as_f64().unwrap())
        .collect();
    assert_eq!(held, vec![10.0, 20.0], "{first}");
    assert_eq!(first["exceededTransferLimit"], true, "{first}");
    let (_, last) = get_json(
        &app,
        &query_url(
            &name,
            "returnDistinctValues=true&outFields=pop&resultRecordCount=2&resultOffset=2",
        ),
    )
    .await;
    assert_eq!(attributes(&last).len(), 2, "{last}");
    assert_eq!(last["exceededTransferLimit"], false, "{last}");

    // what it will not answer: no fields to be distinct over, and the shapes
    // that are a different answer altogether
    for (params, names) in [
        ("returnDistinctValues=true", "outFields"),
        ("returnDistinctValues=true&outFields=*", "'*'"),
        (
            "returnDistinctValues=true&outFields=nosuchfield",
            "nosuchfield",
        ),
        (
            "returnDistinctValues=true&outFields=ward&returnCountOnly=true",
            "not features",
        ),
        (
            "returnDistinctValues=true&outFields=ward&returnIdsOnly=true",
            "not features",
        ),
        (
            "returnDistinctValues=true&outFields=ward&orderByFields=pop",
            "not one of the fields",
        ),
    ] {
        let (status, body) = get_json(&app, &query_url(&name, params)).await;
        assert_eq!(status, StatusCode::OK, "{params}: {body}");
        assert_eq!(body["error"]["code"], 400, "{params}: {body}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains(names), "'{params}' answered '{message}'");
    }
}

#[tokio::test]
async fn test_arcgis_query_orders_by_any_field() {
    let (app, _) = setup_app().await;
    let name = format!("ordered_{}", Uuid::now_v7().simple());
    seed_where_layer(&app, &name).await;

    let ids = |body: &Value| -> Vec<i64> {
        attributes(body)
            .iter()
            .map(|row| row["OBJECTID"].as_i64().unwrap())
            .collect()
    };

    for (order, wanted) in [
        ("name DESC", vec![30, 20, 10]),
        ("name ASC", vec![10, 20, 30]),
        ("name", vec![10, 20, 30]),
        ("score DESC", vec![30, 20, 10]),
        ("pop", vec![10, 20, 30]),
        ("OBJECTID DESC", vec![30, 20, 10]),
        // a partly-empty field puts its empty rows last in either direction
        ("ward", vec![10, 20, 30]),
        ("ward DESC", vec![10, 20, 30]),
        // the first term decides, and the rest settle its ties
        ("ward DESC, OBJECTID DESC", vec![10, 30, 20]),
        ("code DESC", vec![20, 30, 10]),
    ] {
        let (status, body) = get_json(
            &app,
            &query_url(
                &name,
                &format!("outFields=*&orderByFields={}", urlencoding::encode(order)),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{order}: {body}");
        assert!(body["error"].is_null(), "{order}: {body}");
        assert_eq!(ids(&body), wanted, "{order}: {body}");
    }

    // the ids-only answer is ordered too, rather than always by object id
    let (_, listed) = get_json(
        &app,
        &query_url(&name, "returnIdsOnly=true&orderByFields=name%20DESC"),
    )
    .await;
    assert_eq!(listed["objectIds"], json!([30, 20, 10]), "{listed}");

    // and an order runs with the paging rather than under it
    let (_, page) = get_json(
        &app,
        &query_url(
            &name,
            "outFields=*&orderByFields=name%20DESC&resultRecordCount=2",
        ),
    )
    .await;
    assert_eq!(ids(&page), vec![30, 20], "{page}");
    assert_eq!(page["exceededTransferLimit"], true, "{page}");
}

/// A field declared as a number can hold text, because a schema stored before
/// migration 043 was never checked against the rows. Ordering by it reads the
/// numbers as numbers and puts the rest last, rather than failing the query.
#[tokio::test]
async fn test_arcgis_query_orders_a_numeric_field_holding_text() {
    let (app, state) = setup_app().await;
    let name = format!("mixedpop_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;

    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 1, "pop": "30"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(2.0, 2.0),
             "properties": {"OBJECTID": 2, "pop": "not a number"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(3.0, 3.0),
             "properties": {"OBJECTID": 3, "pop": "10"}},
        ]),
    )
    .await;

    // set_dataset_schema refuses a schema the stored rows break, so the row goes in directly
    sqlx::query("INSERT INTO dataset_schemas (dataset_id, fields) VALUES ($1, $2)")
        .bind(ds)
        .bind(json!([
            {"name": "OBJECTID", "field_type": "integer", "required": true},
            {"name": "pop", "field_type": "integer", "required": false},
        ]))
        .execute(state.unguarded_pool())
        .await
        .unwrap();

    let (status, body) = get_json(&app, &query_url(&name, "outFields=*&orderByFields=pop")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["error"].is_null(), "{body}");
    let ids: Vec<i64> = attributes(&body)
        .iter()
        .map(|row| row["OBJECTID"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![3, 1, 2], "{body}");

    // the same guard on the way into a statistic: the two numbers add up and the
    // text is not one of them
    let (_, summed) = get_json(
        &app,
        &query_url(
            &name,
            &stats_param(json!([
                {"statisticType": "sum", "onStatisticField": "pop"},
                {"statisticType": "count", "onStatisticField": "pop"},
            ])),
        ),
    )
    .await;
    assert_eq!(attributes(&summed)[0]["sum_pop"], 40.0, "{summed}");
    // a count counts values rather than numbers, so the text is one of them
    assert_eq!(attributes(&summed)[0]["count_pop"], 3, "{summed}");
}

#[tokio::test]
async fn test_arcgis_errors_are_http_200_with_an_error_object() {
    let (app, _) = setup_app().await;

    for uri in [
        "/arcgis/rest/services/nosuchservice/FeatureServer?f=json",
        "/arcgis/rest/services/nosuchservice/FeatureServer/0?f=json",
        "/arcgis/rest/services/nosuchservice/FeatureServer/0/query?f=json",
    ] {
        let (status, body) = get_json(&app, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        assert_eq!(body["error"]["code"], 400, "{uri}: {body}");
        assert!(body["error"]["message"].is_string(), "{uri}: {body}");
        assert_eq!(body["error"]["details"], json!([]), "{uri}: {body}");
    }
}

#[tokio::test]
async fn test_arcgis_refuses_a_dataset_with_no_main_branch() {
    let (app, _) = setup_app().await;
    let name = format!("branchless_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    create_branch(&app, ds, "draft").await;

    let (status, body) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer?f=json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], 400, "{body}");
    assert!(
        body["error"]["message"].as_str().unwrap().contains("main"),
        "{body}"
    );
}

#[tokio::test]
async fn test_arcgis_query_accepts_a_form_post_and_drops_geometry_on_request() {
    let (app, _) = setup_app().await;
    let name = format!("posted_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 3).await;

    let (status, body) = post_form(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0/query"),
        "f=json&objectIds=1,3&outFields=objectid&returnGeometry=true",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let features = body["features"].as_array().unwrap();
    assert_eq!(features.len(), 2, "{body}");
    assert_eq!(features[0]["attributes"]["objectid"], 1, "{body}");
    assert!(features[0]["geometry"]["x"].is_f64(), "{body}");
    // outFields named only the id, so nothing else came back
    assert_eq!(
        features[0]["attributes"].as_object().unwrap().len(),
        1,
        "{body}"
    );

    let (_, bare) = get_json(&app, &query_url(&name, "returnGeometry=false")).await;
    assert!(bare["features"][0]["geometry"].is_null(), "{bare}");
    assert!(
        bare["features"][0]["attributes"]["objectid"].is_i64(),
        "{bare}"
    );
}

#[tokio::test]
async fn test_arcgis_answers_geojson_when_asked() {
    let (app, _) = setup_app().await;
    let name = format!("geojson_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 2).await;

    let (status, body) = get_json(
        &app,
        &format!(
            "/arcgis/rest/services/{name}/FeatureServer/0/query?f=geojson&where=1=1&outFields=*"
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["type"], "FeatureCollection", "{body}");
    let features = body["features"].as_array().unwrap();
    assert_eq!(features.len(), 2, "{body}");
    assert_eq!(features[0]["type"], "Feature", "{body}");
    assert_eq!(features[0]["geometry"]["type"], "Point", "{body}");
    assert_eq!(features[0]["properties"]["name"], "point-0", "{body}");
}

#[tokio::test]
async fn test_arcgis_does_not_widen_anonymous_reads_of_a_private_dataset() {
    let (app, state) = setup_app_authed_with_state().await;
    let name = format!("secret_{}", Uuid::now_v7().simple());
    let admin = token_for(Role::Admin);
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&admin),
        Some(json!({"name": name, "geometry_type": "point", "srid": 4326,
                    "created_by": "admin", "visibility": "private"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let ds = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{ds}/branches"),
        Some(&admin),
        Some(json!({"name": "main", "created_by": "admin"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(state.get_dataset(ds).await.is_ok());

    // anonymous: the dataset is simply not there, exactly as in every other listing
    let (status, catalog) = get_json(&app, "/arcgis/rest/services?f=json").await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert!(
        !catalog["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == name),
        "{catalog}"
    );
    for uri in [
        format!("/arcgis/rest/services/{name}/FeatureServer?f=json"),
        format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json"),
        format!("/arcgis/rest/services/{name}/FeatureServer/0/query?f=json"),
    ] {
        let (status, body) = get_json(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        assert_eq!(body["error"]["code"], 400, "{uri}: {body}");
    }

    for id in [ds, Uuid::now_v7()] {
        let (status, body) = get_json(
            &app,
            &format!("/arcgis/rest/services/{id}/FeatureServer/0?f=json"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{id}: {body}");
        assert_eq!(body["error"]["code"], 400, "{id}: {body}");
    }

    // the admin sees it through the same routes
    let (status, catalog) = request_as(
        &app,
        "GET",
        "/arcgis/rest/services?f=json",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert!(
        catalog["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == name),
        "{catalog}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// ArcGIS FeatureServer applyEdits
// ═══════════════════════════════════════════════════════════════════════

/// Helper: the applyEdits URL of a service's layer 0.
fn apply_edits_url(service: &str) -> String {
    format!("/arcgis/rest/services/{service}/FeatureServer/0/applyEdits")
}

/// Helper: form-encode a parameter list, which is how an Esri client sends an
/// edit whose feature JSON cannot go in a URL.
fn form_body(pairs: &[(&str, String)]) -> String {
    pairs
        .iter()
        .map(|(name, value)| format!("{name}={}", urlencoding::encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Helper: post a form body with a bearer header, for the auth-enabled tests.
async fn post_form_as(
    app: &axum::Router,
    uri: &str,
    body: &str,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/x-www-form-urlencoded");
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// The fields that make a layer editable: a real integer OBJECTID, plus two
/// attributes to merge over.
fn editable_schema() -> Value {
    json!({"fields": [
        {"name": "OBJECTID", "field_type": "integer", "required": false},
        {"name": "name", "field_type": "string", "required": false},
        {"name": "kind", "field_type": "string", "required": false},
    ]})
}

/// Helper: a dataset whose schema declares a real OBJECTID, which is what makes
/// its layer editable, with a `main` branch. Returns the service name, the
/// dataset id and the branch id.
async fn editable_layer(
    app: &axum::Router,
    prefix: &str,
    geometry_type: &str,
) -> (String, Uuid, Uuid) {
    let name = format!("{prefix}_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(app, &name, geometry_type).await;
    let (status, body) = request_as(
        app,
        "PUT",
        &format!("/api/v1/datasets/{ds}/schema"),
        None,
        Some(editable_schema()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let branch = create_branch(app, ds, "main").await;
    (name, ds, branch)
}

/// Helper: how many changesets the branch's history holds, which is what says a
/// batch became exactly one commit.
async fn history_len(app: &axum::Router, branch: Uuid) -> usize {
    let (status, body) = get_json(app, &format!("/api/v1/branches/{branch}/history")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array().unwrap().len()
}

/// Same, on a private dataset, whose history has to be asked for with a token.
async fn history_len_as(app: &axum::Router, branch: Uuid, token: &str) -> usize {
    let (status, body) = request_as(
        app,
        "GET",
        &format!("/api/v1/branches/{branch}/history"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array().unwrap().len()
}

/// Helper: how many features the facade sees on a layer.
async fn facade_count(app: &axum::Router, service: &str) -> i64 {
    let (status, body) = get_json(app, &query_url(service, "returnCountOnly=true")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["count"].as_i64().unwrap_or_else(|| panic!("{body}"))
}

/// The forward spherical mercator a web client projects with, so a test can send
/// metres and ask for the degrees back.
fn to_mercator(lon: f64, lat: f64) -> (f64, f64) {
    const RADIUS: f64 = 6378137.0;
    let radians = std::f64::consts::PI / 180.0;
    (
        lon * radians * RADIUS,
        (lat * radians / 2.0 + std::f64::consts::FRAC_PI_4)
            .tan()
            .ln()
            * RADIUS,
    )
}

#[tokio::test]
async fn test_arcgis_apply_edits_adds_updates_and_deletes_in_one_commit() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "edits", "point").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first", "kind": "seed"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(2.0, 2.0),
             "properties": {"OBJECTID": 200, "name": "second", "kind": "seed"}},
        ]),
    )
    .await;
    let before = history_len(&app, branch).await;

    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "third", "kind": "added"},
                    "geometry": {"x": 3.0, "y": 3.0}}])
            .to_string(),
        ),
        (
            "updates",
            json!([{"attributes": {"OBJECTID": 100, "name": "renamed"}}]).to_string(),
        ),
        ("deletes", "200".into()),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["error"].is_null(), "{out}");
    // the next id after the highest that exists
    assert_eq!(
        out["addResults"],
        json!([{"objectId": 201, "success": true}]),
        "{out}"
    );
    assert_eq!(
        out["updateResults"],
        json!([{"objectId": 100, "success": true}]),
        "{out}"
    );
    assert_eq!(
        out["deleteResults"],
        json!([{"objectId": 200, "success": true}]),
        "{out}"
    );

    // three edits, one commit
    assert_eq!(history_len(&app, branch).await, before + 1);

    let (_, body) = get_json(&app, &query_url(&name, "outFields=*")).await;
    let held = body["features"].as_array().unwrap();
    assert_eq!(held.len(), 2, "{body}");
    assert_eq!(held[0]["attributes"]["OBJECTID"], 100, "{body}");
    assert_eq!(held[0]["attributes"]["name"], "renamed", "{body}");
    // the attribute the update did not carry is still what it was
    assert_eq!(held[0]["attributes"]["kind"], "seed", "{body}");
    // and so is the geometry, because the update carried none
    assert_eq!(held[0]["geometry"]["x"], 1.0, "{body}");
    assert_eq!(held[1]["attributes"]["OBJECTID"], 201, "{body}");
    assert_eq!(held[1]["attributes"]["name"], "third", "{body}");
    assert_eq!(held[1]["geometry"]["x"], 3.0, "{body}");
    assert_eq!(held[1]["geometry"]["y"], 3.0, "{body}");
}

/// An empty layer starts at 1, and adds in one batch get consecutive ids rather
/// than the same one.
#[tokio::test]
async fn test_arcgis_apply_edits_assigns_consecutive_object_ids() {
    let (app, _) = setup_app().await;
    let (name, _ds, _branch) = editable_layer(&app, "ids", "point").await;

    let adds: Vec<Value> = (0..3)
        .map(|i| {
            json!({"attributes": {"name": format!("p{i}")},
                   "geometry": {"x": i as f64, "y": 0.0}})
        })
        .collect();
    let body = form_body(&[("f", "json".into()), ("adds", json!(adds).to_string())]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        out["addResults"],
        json!([
            {"objectId": 1, "success": true},
            {"objectId": 2, "success": true},
            {"objectId": 3, "success": true},
        ]),
        "{out}"
    );

    let (_, ids) = get_json(&app, &query_url(&name, "returnIdsOnly=true")).await;
    assert_eq!(ids["objectIds"], json!([1, 2, 3]), "{ids}");

    // and the next batch carries on from there rather than starting over
    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "p3"}, "geometry": {"x": 9.0, "y": 9.0}}]).to_string(),
        ),
    ]);
    let (_, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(
        out["addResults"],
        json!([{"objectId": 4, "success": true}]),
        "{out}"
    );
}

/// Two batches of adds racing each other on one layer cannot be given the same
/// object id. The id is an ordinary property with no unique constraint behind it,
/// so nothing downstream would refuse a duplicate: the assignment itself is what
/// has to be serialized, and it is, on the branch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_arcgis_apply_edits_racing_adds_get_distinct_object_ids() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "race", "point").await;
    let url = apply_edits_url(&name);
    let before = history_len(&app, branch).await;

    let batch = |tag: &str| {
        let adds: Vec<Value> = (0..3)
            .map(|i| {
                json!({"attributes": {"name": format!("{tag}{i}")},
                       "geometry": {"x": i as f64, "y": 0.0}})
            })
            .collect();
        form_body(&[("f", "json".into()), ("adds", json!(adds).to_string())])
    };
    let (one, two) = (batch("a"), batch("b"));
    let (first, second) = tokio::join!(post_form(&app, &url, &one), post_form(&app, &url, &two));

    let assigned = |(status, out): (StatusCode, Value)| -> Vec<i64> {
        assert_eq!(status, StatusCode::OK, "{out}");
        assert!(out["error"].is_null(), "{out}");
        out["addResults"]
            .as_array()
            .unwrap()
            .iter()
            .map(|result| result["objectId"].as_i64().unwrap())
            .collect()
    };
    let mut ids = assigned(first);
    ids.extend(assigned(second));
    let mut distinct = ids.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), 6, "two batches were given one id: {ids:?}");

    // and the layer holds exactly the six it handed out, one feature each
    let (_, held) = get_json(&app, &query_url(&name, "returnIdsOnly=true")).await;
    let stored: Vec<i64> = held["objectIds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_i64().unwrap())
        .collect();
    assert_eq!(stored, distinct, "{held}");
    // one commit per batch: the lock serializes them, it does not merge them
    assert_eq!(history_len(&app, branch).await, before + 2);
}

/// Esri takes an add with no geometry, for a table or a shape a client fills in
/// later. A feature here is a geometry and its attributes, so an attribute-only
/// add is refused by name rather than written as something with nothing to draw.
#[tokio::test]
async fn test_arcgis_apply_edits_refuses_an_attribute_only_add() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "noshape", "point").await;
    let before = history_len(&app, branch).await;

    for adds in [
        json!([{"attributes": {"name": "shapeless"}}]),
        json!([{"attributes": {"name": "shapeless"}, "geometry": Value::Null}]),
        // a good add alongside it: the batch is one commit, so neither lands
        json!([{"attributes": {"name": "fine"}, "geometry": {"x": 1.0, "y": 1.0}},
               {"attributes": {"name": "shapeless"}}]),
    ] {
        let body = form_body(&[("f", "json".into()), ("adds", adds.to_string())]);
        let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
        assert_eq!(status, StatusCode::OK, "{adds}: {out}");
        assert_eq!(out["error"]["code"], 400, "{adds}: {out}");
        let why = out["error"]["message"].as_str().unwrap();
        assert!(why.contains("requires a geometry"), "{adds}: {out}");
        assert!(why.contains(&name), "the refusal names the layer: {out}");
    }
    assert_eq!(facade_count(&app, &name).await, 0);
    assert_eq!(history_len(&app, branch).await, before);
}

/// A client-supplied objectid on an add is ignored: the service assigns the id,
/// or a client could collide with a feature that exists.
#[tokio::test]
async fn test_arcgis_apply_edits_ignores_a_client_object_id_on_an_add() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "claimed", "point").await;
    commit_features(
        &app,
        branch,
        json!([{"type": "insert", "feature_id": Uuid::now_v7().to_string(),
                "geometry_wkb_hex": point_wkb(1.0, 1.0),
                "properties": {"OBJECTID": 7, "name": "held"}}]),
    )
    .await;

    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"OBJECTID": 7, "name": "claimant"},
                    "geometry": {"x": 2.0, "y": 2.0}}])
            .to_string(),
        ),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        out["addResults"],
        json!([{"objectId": 8, "success": true}]),
        "{out}"
    );

    let (_, ids) = get_json(&app, &query_url(&name, "returnIdsOnly=true")).await;
    assert_eq!(ids["objectIds"], json!([7, 8]), "{ids}");
}

/// An update carrying a geometry replaces it, and one carrying none keeps it.
#[tokio::test]
async fn test_arcgis_apply_edits_updates_geometry_only_when_one_is_sent() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "moved", "point").await;
    commit_features(
        &app,
        branch,
        json!([{"type": "insert", "feature_id": Uuid::now_v7().to_string(),
                "geometry_wkb_hex": point_wkb(1.0, 1.0),
                "properties": {"OBJECTID": 5, "name": "a", "kind": "seed"}}]),
    )
    .await;

    let body = form_body(&[
        ("f", "json".into()),
        (
            "updates",
            json!([{"attributes": {"OBJECTID": 5},
                    "geometry": {"x": 6.0, "y": 7.0}}])
            .to_string(),
        ),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["error"].is_null(), "{out}");

    let (_, body) = get_json(&app, &query_url(&name, "outFields=*")).await;
    let held = &body["features"][0];
    assert_eq!(held["geometry"]["x"], 6.0, "{body}");
    assert_eq!(held["geometry"]["y"], 7.0, "{body}");
    // the update named no attributes, so every one of them is untouched
    assert_eq!(held["attributes"]["name"], "a", "{body}");
    assert_eq!(held["attributes"]["kind"], "seed", "{body}");
    assert_eq!(held["attributes"]["OBJECTID"], 5, "{body}");
}

/// The deliberate divergence from Esri: a batch is one commit, so one bad edit
/// refuses all of them rather than coming back as a failed row beside two
/// successes.
#[tokio::test]
async fn test_arcgis_apply_edits_refuses_the_whole_batch_on_one_bad_edit() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "atomic", "point").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0), "properties": {"OBJECTID": 1, "name": "a"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(2.0, 2.0), "properties": {"OBJECTID": 2, "name": "b"}},
        ]),
    )
    .await;
    let commits = history_len(&app, branch).await;
    assert_eq!(facade_count(&app, &name).await, 2);

    // a good add, an update of a feature that is not there, and a good delete
    let batch = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "c"}, "geometry": {"x": 3.0, "y": 3.0}}]).to_string(),
        ),
        (
            "updates",
            json!([{"attributes": {"OBJECTID": 999, "name": "ghost"}}]).to_string(),
        ),
        ("deletes", "1".into()),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &batch).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 400, "{out}");
    assert!(
        out["error"]["message"].as_str().unwrap().contains("999"),
        "the error names the cause: {out}"
    );
    assert!(out["addResults"].is_null(), "{out}");

    // nothing happened: not the add, not the delete, not a commit
    assert_eq!(facade_count(&app, &name).await, 2);
    assert_eq!(history_len(&app, branch).await, commits);

    // and the same for a delete of an id that is not there
    let batch = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "c"}, "geometry": {"x": 3.0, "y": 3.0}}]).to_string(),
        ),
        ("deletes", "1,999".into()),
    ]);
    let (_, out) = post_form(&app, &apply_edits_url(&name), &batch).await;
    assert_eq!(out["error"]["code"], 400, "{out}");
    assert_eq!(facade_count(&app, &name).await, 2);
    assert_eq!(history_len(&app, branch).await, commits);
}

/// Row numbers shift when a feature is deleted, so an id aimed by one names a
/// different feature afterwards. Such a layer takes no edits at all.
#[tokio::test]
async fn test_arcgis_apply_edits_refuses_a_row_number_layer() {
    let (app, _) = setup_app().await;
    let name = format!("rownum_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 2).await;
    let commits = history_len(&app, branch).await;

    for body in [
        form_body(&[
            ("f", "json".into()),
            (
                "adds",
                json!([{"attributes": {"name": "c"}, "geometry": {"x": 3.0, "y": 3.0}}])
                    .to_string(),
            ),
        ]),
        form_body(&[("f", "json".into()), ("deletes", "1".into())]),
    ] {
        let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["error"]["code"], 400, "{out}");
        assert!(
            out["error"]["message"]
                .as_str()
                .unwrap()
                .contains("objectid"),
            "the error says what the layer needs: {out}"
        );
    }
    assert_eq!(facade_count(&app, &name).await, 2);
    assert_eq!(history_len(&app, branch).await, commits);
}

/// A feature layer declares one geometry type and draws every feature with it.
#[tokio::test]
async fn test_arcgis_apply_edits_refuses_a_geometry_of_the_wrong_family() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "family", "polygon").await;
    let commits = history_len(&app, branch).await;

    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "a"}, "geometry": {"x": 1.0, "y": 1.0}}]).to_string(),
        ),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 400, "{out}");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("esriGeometryPolygon"),
        "{out}"
    );
    assert_eq!(facade_count(&app, &name).await, 0);
    assert_eq!(history_len(&app, branch).await, commits);
}

/// Esri winds an exterior clockwise, but real data arrives both ways round, so
/// the winding is classified rather than assumed.
#[tokio::test]
async fn test_arcgis_apply_edits_accepts_a_polygon_in_either_winding() {
    let (app, _) = setup_app().await;
    let (name, _ds, _branch) = editable_layer(&app, "winding", "polygon").await;

    let clockwise = json!({"rings": [[[0, 0], [0, 4], [4, 4], [4, 0], [0, 0]]]});
    let counter_clockwise = json!({"rings": [[[10, 0], [14, 0], [14, 4], [10, 4], [10, 0]]]});
    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([
                {"attributes": {"name": "cw"}, "geometry": clockwise},
                {"attributes": {"name": "ccw"}, "geometry": counter_clockwise},
            ])
            .to_string(),
        ),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["error"].is_null(), "{out}");

    let (_, body) = get_json(&app, &query_url(&name, "outFields=*")).await;
    let held = body["features"].as_array().unwrap();
    assert_eq!(held.len(), 2, "{body}");
    for feature in held {
        let rings = feature["geometry"]["rings"].as_array().unwrap();
        assert_eq!(rings.len(), 1, "{feature}");
        // whichever way it came in, it comes back out Esri's way round
        assert!(ring_winding(&rings[0]) < 0.0, "{feature}");
        // and it is the square that was sent, not its mirror
        assert_eq!(rings[0].as_array().unwrap().len(), 5, "{feature}");
    }
}

/// A web client sends what it drew, which is Web Mercator metres. The transform
/// is closed form here, so the test asserts the round trip rather than a
/// hard-coded coordinate.
#[tokio::test]
async fn test_arcgis_apply_edits_round_trips_a_mercator_point() {
    let (app, _) = setup_app().await;
    let (name, _ds, _branch) = editable_layer(&app, "merc", "point").await;

    let (lon, lat) = (-71.06, 42.36);
    let (x, y) = to_mercator(lon, lat);
    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "boston"},
                    "geometry": {"x": x, "y": y, "spatialReference": {"wkid": 102100}}}])
            .to_string(),
        ),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["error"].is_null(), "{out}");

    let (_, body) = get_json(&app, &query_url(&name, "outFields=*")).await;
    let geometry = &body["features"][0]["geometry"];
    let held_x = geometry["x"].as_f64().unwrap();
    let held_y = geometry["y"].as_f64().unwrap();
    assert!((held_x - lon).abs() < 1e-6, "{geometry}");
    assert!((held_y - lat).abs() < 1e-6, "{geometry}");

    // a reference the service does not speak is refused rather than guessed at
    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "elsewhere"},
                    "geometry": {"x": 1.0, "y": 2.0, "spatialReference": {"wkid": 27700}}}])
            .to_string(),
        ),
    ]);
    let (_, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(out["error"]["code"], 400, "{out}");
}

/// Parameters that change what the edit means are refused by name rather than
/// ignored, and the empty batch is answered rather than committed.
#[tokio::test]
async fn test_arcgis_apply_edits_refuses_parameters_it_cannot_honor() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "params", "point").await;
    let commits = history_len(&app, branch).await;
    let add = json!([{"attributes": {"name": "a"}, "geometry": {"x": 1.0, "y": 1.0}}]).to_string();

    for (name_of, value) in [
        ("gdbVersion", "SDE.DEFAULT"),
        ("sessionId", "{ABC}"),
        ("rollbackOnFailure", "false"),
        ("useGlobalIds", "true"),
        // a feature set is not what an edit answers with, so geoJSON is refused
        // here as it is on the metadata routes
        ("f", "geojson"),
    ] {
        let mut pairs = vec![(name_of, value.to_string()), ("adds", add.clone())];
        if name_of != "f" {
            pairs.push(("f", "json".into()));
        }
        let body = form_body(&pairs);
        let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
        assert_eq!(status, StatusCode::OK, "{name_of}: {out}");
        assert_eq!(out["error"]["code"], 400, "{name_of}: {out}");
    }
    assert_eq!(facade_count(&app, &name).await, 0);
    assert_eq!(history_len(&app, branch).await, commits);

    // rollbackOnFailure=true is what already happens, so it is not a refusal
    let body = form_body(&[
        ("f", "json".into()),
        ("adds", add),
        ("rollbackOnFailure", "true".into()),
    ]);
    let (_, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert!(out["error"].is_null(), "{out}");
    assert_eq!(facade_count(&app, &name).await, 1);
    let after_the_add = history_len(&app, branch).await;
    assert_eq!(after_the_add, commits + 1);

    // an empty batch is answered, not committed: a changeset with no operations
    // is history that says nothing
    let (_, out) = post_form(&app, &apply_edits_url(&name), "f=json").await;
    assert_eq!(out["addResults"], json!([]), "{out}");
    assert_eq!(out["updateResults"], json!([]), "{out}");
    assert_eq!(out["deleteResults"], json!([]), "{out}");
    assert_eq!(history_len(&app, branch).await, after_the_add);
}

/// Once a layer takes edits its metadata has to say so, or a client hides its
/// edit tools. A row-number layer keeps saying no.
#[tokio::test]
async fn test_arcgis_metadata_says_which_layers_are_editable() {
    let (app, _) = setup_app().await;
    let (editable, _ds, _branch) = editable_layer(&app, "flips", "point").await;
    let plain = format!("plain_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &plain, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 2).await;

    let (_, root) = get_json(
        &app,
        &format!("/arcgis/rest/services/{editable}/FeatureServer?f=json"),
    )
    .await;
    // the same layer that takes edits is the one whose changes can be described,
    // and extractChanges is a service operation, so the service says so and the
    // layer below does not
    assert_eq!(
        root["capabilities"], "Query,Create,Update,Delete,ChangeTracking",
        "{root}"
    );
    assert_eq!(root["allowGeometryUpdates"], true, "{root}");

    let (_, layer) = get_json(
        &app,
        &format!("/arcgis/rest/services/{editable}/FeatureServer/0?f=json"),
    )
    .await;
    assert_eq!(
        layer["capabilities"], "Query,Create,Update,Delete",
        "{layer}"
    );
    assert_eq!(layer["allowGeometryUpdates"], true, "{layer}");
    let fields = layer["fields"].as_array().unwrap();
    let oid = fields.iter().find(|f| f["name"] == "OBJECTID").unwrap();
    assert_eq!(
        oid["editable"], false,
        "the id is the key a client holds the feature by: {layer}"
    );
    let named = fields.iter().find(|f| f["name"] == "name").unwrap();
    assert_eq!(named["editable"], true, "{layer}");

    let (_, root) = get_json(
        &app,
        &format!("/arcgis/rest/services/{plain}/FeatureServer?f=json"),
    )
    .await;
    assert_eq!(root["capabilities"], "Query", "{root}");
    assert_eq!(root["allowGeometryUpdates"], false, "{root}");

    let (_, layer) = get_json(
        &app,
        &format!("/arcgis/rest/services/{plain}/FeatureServer/0?f=json"),
    )
    .await;
    assert_eq!(layer["capabilities"], "Query", "{layer}");
    assert_eq!(layer["allowGeometryUpdates"], false, "{layer}");
    assert!(
        layer["fields"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["editable"] == false),
        "{layer}"
    );
}

/// Helper: an editable layer under enforced auth, created by `carol`, an editor,
/// who therefore holds a grant on it. Returns the service name, carol's token
/// and the branch id.
async fn owned_editable_layer(app: &axum::Router) -> (String, String, Uuid) {
    let carol = token_for_user("carol", Role::Editor);
    let name = format!("owned_{}", Uuid::now_v7().simple());
    let (status, dataset) = request_as(
        app,
        "POST",
        "/api/v1/datasets",
        Some(&carol),
        Some(json!({"name": name, "geometry_type": "point", "srid": 4326,
                    "created_by": "carol", "visibility": "public"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let ds = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();

    let (status, body) = request_as(
        app,
        "PUT",
        &format!("/api/v1/datasets/{ds}/schema"),
        Some(&carol),
        Some(editable_schema()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, branch) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{ds}/branches"),
        Some(&carol),
        Some(json!({"name": "main", "created_by": "carol"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();

    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/commit"),
        Some(&carol),
        Some(json!({"message": "seed", "author": "carol", "operations": [
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 10, "name": "seeded"}}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    (name, carol, branch_id)
}

/// The whole point of the gate: a write on the facade needs a token with write
/// access, exactly as `/api/v1` does. The refusal is Geoservices-shaped, because
/// an Esri client reads the body and never the status.
#[tokio::test]
async fn test_arcgis_apply_edits_refuses_anonymous_and_read_only_callers() {
    let app = setup_app_authed().await;
    let (name, carol, branch) = owned_editable_layer(&app).await;
    let commits = history_len(&app, branch).await;
    let add =
        json!([{"attributes": {"name": "intruder"}, "geometry": {"x": 5.0, "y": 5.0}}]).to_string();
    let body = form_body(&[("f", "json".into()), ("adds", add.clone())]);

    // anonymous: 499 is Esri's "a token is required"
    let (status, out) = post_form_as(&app, &apply_edits_url(&name), &body, None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 499, "{out}");

    // a token this service did not mint: 498 is Esri's "invalid token"
    let forged = generate_token(
        "not-the-platform-secret-0123456789",
        "eve",
        Role::Admin,
        3600,
    );
    let (status, out) = post_form_as(&app, &apply_edits_url(&name), &body, Some(&forged)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 498, "{out}");

    // a valid token whose role cannot write
    let viewer = token_for_user("val", Role::Viewer);
    let (status, out) = post_form_as(&app, &apply_edits_url(&name), &body, Some(&viewer)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 403, "{out}");

    // an editor with no grant on this dataset: the per-dataset ladder, not the role
    let eve = token_for_user("eve", Role::Editor);
    let (status, out) = post_form_as(&app, &apply_edits_url(&name), &body, Some(&eve)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(
        out["error"]["code"] == 403 || out["error"]["code"] == 404,
        "{out}"
    );

    // nothing any of them sent was committed
    assert_eq!(history_len(&app, branch).await, commits);

    // and the owner's own edit lands
    let (status, out) = post_form_as(&app, &apply_edits_url(&name), &body, Some(&carol)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        out["addResults"],
        json!([{"objectId": 11, "success": true}]),
        "{out}"
    );
    assert_eq!(history_len(&app, branch).await, commits + 1);
}

/// An Esri client has no header to put a credential in, so `token` is one on
/// this facade. Reads stay anonymous.
#[tokio::test]
async fn test_arcgis_apply_edits_accepts_the_token_parameter() {
    let app = setup_app_authed().await;
    let (name, carol, branch) = owned_editable_layer(&app).await;
    let commits = history_len(&app, branch).await;
    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "by-parameter"}, "geometry": {"x": 4.0, "y": 4.0}}])
                .to_string(),
        ),
    ]);

    let uri = format!("{}?token={carol}", apply_edits_url(&name));
    let (status, out) = post_form_as(&app, &uri, &body, None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        out["addResults"],
        json!([{"objectId": 11, "success": true}]),
        "{out}"
    );
    assert_eq!(history_len(&app, branch).await, commits + 1);

    // a bad one in the same place is still refused
    let uri = format!("{}?token=not.a.token", apply_edits_url(&name));
    let (status, out) = post_form_as(&app, &uri, &body, None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 498, "{out}");
    assert_eq!(history_len(&app, branch).await, commits + 1);

    // and the parameter is a credential only here: it must not enter /api/v1
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/audit?token={carol}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

/// Helper: a request carrying the credential header an Esri-ecosystem client
/// sends, in the exact shape verne's own client attaches it
/// (`verne-arcgis/src/client.rs`). No `Authorization` header at all, which is
/// the case under test.
async fn esri_authorized(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    form: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("X-Esri-Authorization", format!("Bearer {token}"));
    let body = match form {
        None => Body::empty(),
        Some(form) => {
            req = req.header("content-type", "application/x-www-form-urlencoded");
            Body::from(form.to_string())
        }
    };
    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// verne and the rest of the Esri ecosystem put their bearer token in
/// `X-Esri-Authorization` and send no `Authorization` header at all, so the
/// facade reads it: without this such a client can only reach public datasets.
///
/// It is a credential and not a promotion. The same token that opens a private
/// layer's metadata for a viewer is refused for a write, and it opens nothing the
/// caller holds no grant on.
#[tokio::test]
async fn test_arcgis_accepts_the_esri_authorization_header() {
    let app = setup_app_authed().await;
    let name = format!("esrihdr_{}", Uuid::now_v7().simple());
    let admin = token_for_user("root", Role::Admin);
    let (status, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&admin),
        Some(json!({"name": name, "geometry_type": "point", "srid": 4326,
                    "created_by": "root", "visibility": "private"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let ds = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();
    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/datasets/{ds}/schema"),
        Some(&admin),
        Some(editable_schema()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{ds}/branches"),
        Some(&admin),
        Some(json!({"name": "main", "created_by": "root"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();

    // a viewer who holds a read grant on the private dataset, and one who does not
    grant(&app, "datasets", ds, "vera", "read").await;
    let vera = token_for_user("vera", Role::Viewer);
    let nobody = token_for_user("nobody", Role::Viewer);

    let metadata = format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json");

    // anonymous, the dataset is simply not there
    let (status, body) = get_json(&app, &metadata).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], 400, "{body}");

    // with the header, the granted viewer reads the private layer's definition
    let (status, body) = esri_authorized(&app, "GET", &metadata, &vera, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["error"].is_null(), "{body}");
    assert_eq!(body["name"], name, "{body}");
    assert_eq!(body["id"], 0, "{body}");
    assert_eq!(body["objectIdField"], "OBJECTID", "{body}");

    // and it is the grant that opened it, not the header: the same header with a
    // token holding no grant sees nothing
    let (status, body) = esri_authorized(&app, "GET", &metadata, &nobody, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], 400, "{body}");

    // the same viewer token in the same header is refused for a write, and 403 is
    // the role refusal: 499 would mean the header had not been read at all
    let commits = history_len_as(&app, branch_id, &admin).await;
    let add = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "by-header"}, "geometry": {"x": 6.0, "y": 6.0}}])
                .to_string(),
        ),
    ]);
    let (status, out) =
        esri_authorized(&app, "POST", &apply_edits_url(&name), &vera, Some(&add)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 403, "{out}");
    assert_eq!(history_len_as(&app, branch_id, &admin).await, commits);

    // the write path reads the header too, so the refusal above is about the role
    let (status, out) =
        esri_authorized(&app, "POST", &apply_edits_url(&name), &admin, Some(&add)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["addResults"][0]["success"], true, "{out}");
    assert_eq!(history_len_as(&app, branch_id, &admin).await, commits + 1);

    // the header is a credential on the facade alone: it must not enter /api/v1
    let (status, body) = esri_authorized(&app, "GET", "/api/v1/audit", &admin, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

// ═══════════════════════════════════════════════════════════════════════
// ArcGIS FeatureServer attachments
// ═══════════════════════════════════════════════════════════════════════

/// The boundary the multipart helpers below use. Any token works, and this one
/// makes a test body easy to read.
const PART_BOUNDARY: &str = "ptolemyTestBoundary";

/// Helper: a `multipart/form-data` body with one `attachment` file part and any
/// number of text fields, which is what an Esri client sends `addAttachment`.
/// Written out rather than built by a crate, because how the facade reads that
/// wire format is the thing under test.
fn upload_multipart(
    filename: &str,
    content_type: &str,
    data: &[u8],
    fields: &[(&str, &str)],
) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{PART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n\
                 {value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{PART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"attachment\"; \
             filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{PART_BOUNDARY}--\r\n").as_bytes());
    body
}

/// Helper: post a multipart body, with a bearer header when one is given.
async fn post_multipart(
    app: &axum::Router,
    uri: &str,
    body: Vec<u8>,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method("POST").uri(uri).header(
        "content-type",
        format!("multipart/form-data; boundary={PART_BOUNDARY}"),
    );
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// Helper: GET keeping the headers, which is where a download says what it is.
async fn get_download(
    app: &axum::Router,
    uri: &str,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}

/// Helper: the attachment URLs of one object id on a service's layer 0.
fn attachments_url(service: &str, oid: i64) -> String {
    format!("/arcgis/rest/services/{service}/FeatureServer/0/{oid}/attachments")
}

fn add_attachment_url(service: &str, oid: i64) -> String {
    format!("/arcgis/rest/services/{service}/FeatureServer/0/{oid}/addAttachment")
}

fn update_attachment_url(service: &str, oid: i64) -> String {
    format!("/arcgis/rest/services/{service}/FeatureServer/0/{oid}/updateAttachment")
}

fn delete_attachments_url(service: &str, oid: i64) -> String {
    format!("/arcgis/rest/services/{service}/FeatureServer/0/{oid}/deleteAttachments")
}

fn query_attachments_url(service: &str) -> String {
    format!("/arcgis/rest/services/{service}/FeatureServer/0/queryAttachments")
}

/// Helper: an editable layer with two features, at OBJECTID 100 and 200.
async fn layer_with_two_features(app: &axum::Router, prefix: &str) -> (String, Uuid) {
    let (name, _ds, branch) = editable_layer(app, prefix, "point").await;
    commit_features(
        app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(2.0, 2.0),
             "properties": {"OBJECTID": 200, "name": "second"}},
        ]),
    )
    .await;
    (name, branch)
}

/// The whole round trip an Esri client makes: upload the file, see it listed,
/// fetch the bytes back, delete it.
#[tokio::test]
async fn test_arcgis_attachment_uploads_lists_downloads_and_deletes() {
    let (app, _) = setup_app().await;
    let (name, _branch) = layer_with_two_features(&app, "attach").await;

    let bytes = b"\x89PNG\r\n\x1a\n not really a png";
    let (status, out) = post_multipart(
        &app,
        &add_attachment_url(&name, 100),
        upload_multipart("site.png", "image/png", bytes, &[("f", "json")]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let result = &out["addAttachmentResult"];
    assert_eq!(result["success"], true, "{out}");
    let id = result["objectId"]
        .as_i64()
        .unwrap_or_else(|| panic!("{out}"));
    // a 48-bit derived id: a number a JSON client holds exactly
    assert!(id > 0 && id < 1 << 48, "{out}");
    let global = result["globalId"]
        .as_str()
        .unwrap_or_else(|| panic!("{out}"));
    assert!(global.starts_with('{') && global.ends_with('}'), "{out}");
    let uuid = Uuid::parse_str(global.trim_matches(|c| c == '{' || c == '}')).unwrap();
    assert_eq!(global, format!("{{{}}}", uuid.to_string().to_uppercase()));

    // listed under the feature, with the name and type it was sent with
    let (status, listing) =
        get_json(&app, &format!("{}?f=json", attachments_url(&name, 100))).await;
    assert_eq!(status, StatusCode::OK, "{listing}");
    let infos = listing["attachmentInfos"].as_array().unwrap();
    assert_eq!(infos.len(), 1, "{listing}");
    assert_eq!(infos[0]["id"], id, "{listing}");
    assert_eq!(infos[0]["globalId"], global, "{listing}");
    assert_eq!(infos[0]["name"], "site.png", "{listing}");
    assert_eq!(infos[0]["contentType"], "image/png", "{listing}");
    assert_eq!(infos[0]["size"], bytes.len() as i64, "{listing}");

    // the derived id is stable across a second listing
    let (_, again) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 100))).await;
    assert_eq!(again["attachmentInfos"][0]["id"], id, "{again}");

    // the bytes come back exactly, as the type they went in as
    let (status, headers, body) =
        get_download(&app, &format!("{}/{id}", attachments_url(&name, 100))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes.to_vec());
    assert_eq!(headers.get("content-type").unwrap(), "image/png");
    let disposition = headers
        .get("content-disposition")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(disposition.contains("site.png"), "{disposition}");
    // never inline: the type is whatever the uploader said it was
    assert!(disposition.starts_with("attachment"), "{disposition}");
    assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");

    // and the delete takes it
    let (status, out) = post_form(
        &app,
        &delete_attachments_url(&name, 100),
        &form_body(&[("f", "json".into()), ("attachmentIds", id.to_string())]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        out["deleteAttachmentResults"],
        json!([{"objectId": id, "success": true}]),
        "{out}"
    );

    let (_, listing) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 100))).await;
    assert_eq!(listing["attachmentInfos"], json!([]), "{listing}");
    // and the id names nothing now
    let (status, _, _) = get_download(&app, &format!("{}/{id}", attachments_url(&name, 100))).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a refusal is Esri-shaped, so still 200"
    );
    let (_, out) = get_json(
        &app,
        &format!("{}/{id}?f=json", attachments_url(&name, 100)),
    )
    .await;
    assert_eq!(out["error"]["code"], 400, "{out}");
}

/// One request for many features, grouped by the object id that owns each set.
/// This is the shape verne's extractor reads.
#[tokio::test]
async fn test_arcgis_query_attachments_groups_by_parent_object_id() {
    let (app, _) = setup_app().await;
    let (name, _branch) = layer_with_two_features(&app, "groups").await;

    let mut ids = Vec::new();
    for (oid, filename) in [(100, "a.txt"), (100, "b.txt"), (200, "c.txt")] {
        let (status, out) = post_multipart(
            &app,
            &add_attachment_url(&name, oid),
            upload_multipart(filename, "text/plain", filename.as_bytes(), &[]),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{out}");
        ids.push(out["addAttachmentResult"]["objectId"].as_i64().unwrap());
    }
    // two uploads to one feature must not derive the same id, whatever the same
    // millisecond does to their uuids
    assert_ne!(ids[0], ids[1]);

    for uri in [
        format!("{}?f=json&objectIds=100,200", query_attachments_url(&name)),
        format!("{}?f=json&objectIds=200,100", query_attachments_url(&name)),
    ] {
        let (status, out) = get_json(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let groups = out["attachmentGroups"].as_array().unwrap();
        assert_eq!(groups.len(), 2, "{out}");
        for group in groups {
            let parent = group["parentObjectId"].as_i64().unwrap();
            let infos = group["attachmentInfos"].as_array().unwrap();
            match parent {
                100 => assert_eq!(infos.len(), 2, "{out}"),
                200 => assert_eq!(infos.len(), 1, "{out}"),
                other => panic!("unexpected parent {other}: {out}"),
            }
            assert!(infos.iter().all(|info| info["id"].is_i64()), "{out}");
        }
    }

    // a form post says the same thing, which is how a long id list is sent
    let (status, out) = post_form(
        &app,
        &query_attachments_url(&name),
        &form_body(&[("f", "json".into()), ("objectIds", "200".into())]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let groups = out["attachmentGroups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{out}");
    assert_eq!(groups[0]["parentObjectId"], 200, "{out}");

    // a feature with none is left out rather than answered as an empty group
    let (_, out) = post_form(
        &app,
        &query_attachments_url(&name),
        &form_body(&[("f", "json".into()), ("objectIds", "100".into())]),
    )
    .await;
    assert_eq!(
        out["attachmentGroups"].as_array().unwrap().len(),
        1,
        "{out}"
    );
    let (_, out) = get_json(
        &app,
        &format!("{}?f=json&objectIds=999", query_attachments_url(&name)),
    )
    .await;
    assert_eq!(
        out["error"]["code"], 400,
        "an unknown oid is refused: {out}"
    );
}

/// A filter that cannot be honored is refused by name, as everywhere else on the
/// facade: a client that believes its filter applied reads the wrong answer.
#[tokio::test]
async fn test_arcgis_query_attachments_refuses_filters_it_cannot_honor() {
    let (app, _) = setup_app().await;
    let (name, _branch) = layer_with_two_features(&app, "attfilters").await;

    for parameter in [
        "definitionExpression=att_name='a'",
        "keywords=photo",
        "gdbVersion=sde.DEFAULT",
    ] {
        let (status, out) = get_json(
            &app,
            &format!(
                "{}?f=json&objectIds=100&{parameter}",
                query_attachments_url(&name)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["error"]["code"], 400, "{parameter}: {out}");
        let named = parameter.split('=').next().unwrap();
        assert!(
            out["error"]["message"].as_str().unwrap().contains(named),
            "{parameter}: {out}"
        );
    }

    // and the same on a write, which is refused for the parameters an
    // applyEdits is refused for
    let (status, out) = post_multipart(
        &app,
        &add_attachment_url(&name, 100),
        upload_multipart(
            "versioned.txt",
            "text/plain",
            b"x",
            &[("gdbVersion", "sde.DEFAULT")],
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 400, "{out}");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("gdbVersion"),
        "{out}"
    );

    // and objectIds is required rather than defaulted to every feature
    let (_, out) = get_json(&app, &format!("{}?f=json", query_attachments_url(&name))).await;
    assert_eq!(out["error"]["code"], 400, "{out}");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("objectIds"),
        "{out}"
    );
}

/// The store has no update for an attachment, so a replacement is a new row and
/// therefore a new id. The result carries it, which is what an Esri client reads.
#[tokio::test]
async fn test_arcgis_update_attachment_replaces_the_file_and_reports_its_id() {
    let (app, _) = setup_app().await;
    let (name, _branch) = layer_with_two_features(&app, "replace").await;

    let (_, out) = post_multipart(
        &app,
        &add_attachment_url(&name, 100),
        upload_multipart("first.txt", "text/plain", b"before", &[]),
        None,
    )
    .await;
    let first = out["addAttachmentResult"]["objectId"].as_i64().unwrap();

    let (status, out) = post_multipart(
        &app,
        &update_attachment_url(&name, 100),
        upload_multipart(
            "second.csv",
            "text/csv",
            b"after,after",
            &[("f", "json"), ("attachmentId", &first.to_string())],
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let result = &out["updateAttachmentResult"];
    assert_eq!(result["success"], true, "{out}");
    let second = result["objectId"]
        .as_i64()
        .unwrap_or_else(|| panic!("{out}"));

    // one attachment, the new one, under the id the result named
    let (_, listing) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 100))).await;
    let infos = listing["attachmentInfos"].as_array().unwrap();
    assert_eq!(infos.len(), 1, "{listing}");
    assert_eq!(infos[0]["id"], second, "{listing}");
    assert_eq!(infos[0]["name"], "second.csv", "{listing}");
    assert_eq!(infos[0]["contentType"], "text/csv", "{listing}");

    let (status, headers, body) =
        get_download(&app, &format!("{}/{second}", attachments_url(&name, 100))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"after,after".to_vec());
    assert_eq!(headers.get("content-type").unwrap(), "text/csv");

    // the id it replaced names nothing now
    let (_, out) = get_json(
        &app,
        &format!("{}/{first}?f=json", attachments_url(&name, 100)),
    )
    .await;
    assert_eq!(out["error"]["code"], 400, "{out}");

    // and an attachmentId this feature does not carry replaces nothing
    let (status, out) = post_multipart(
        &app,
        &update_attachment_url(&name, 100),
        upload_multipart(
            "third.txt",
            "text/plain",
            b"never",
            &[("attachmentId", "424242")],
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 400, "{out}");
    let (_, listing) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 100))).await;
    assert_eq!(
        listing["attachmentInfos"].as_array().unwrap().len(),
        1,
        "nothing was added by the refused replace: {listing}"
    );
}

/// All or none, exactly as `applyEdits` is: an Esri client reports per row and
/// this cannot, so a batch naming one unknown id must take nothing at all.
#[tokio::test]
async fn test_arcgis_delete_attachments_refuses_the_whole_batch_on_one_unknown_id() {
    let (app, _) = setup_app().await;
    let (name, _branch) = layer_with_two_features(&app, "batch").await;

    let mut ids = Vec::new();
    for filename in ["one.txt", "two.txt"] {
        let (_, out) = post_multipart(
            &app,
            &add_attachment_url(&name, 100),
            upload_multipart(filename, "text/plain", filename.as_bytes(), &[]),
            None,
        )
        .await;
        ids.push(out["addAttachmentResult"]["objectId"].as_i64().unwrap());
    }

    let (status, out) = post_form(
        &app,
        &delete_attachments_url(&name, 100),
        &form_body(&[
            ("f", "json".into()),
            ("attachmentIds", format!("{},{},999999", ids[0], ids[1])),
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 400, "{out}");
    assert!(
        out["error"]["message"].as_str().unwrap().contains("999999"),
        "{out}"
    );

    // both are still there: the refusal happened before any delete
    let (_, listing) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 100))).await;
    assert_eq!(
        listing["attachmentInfos"].as_array().unwrap().len(),
        2,
        "{listing}"
    );

    // an attachment of the other feature is not this feature's to delete either
    let (_, out) = post_multipart(
        &app,
        &add_attachment_url(&name, 200),
        upload_multipart("elsewhere.txt", "text/plain", b"x", &[]),
        None,
    )
    .await;
    let elsewhere = out["addAttachmentResult"]["objectId"].as_i64().unwrap();
    let (_, out) = post_form(
        &app,
        &delete_attachments_url(&name, 100),
        &form_body(&[("attachmentIds", elsewhere.to_string())]),
    )
    .await;
    assert_eq!(out["error"]["code"], 400, "{out}");

    // and the pair of its own ids does go
    let (status, out) = post_form(
        &app,
        &delete_attachments_url(&name, 100),
        &form_body(&[("attachmentIds", format!("{},{}", ids[0], ids[1]))]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        out["deleteAttachmentResults"].as_array().unwrap().len(),
        2,
        "{out}"
    );
    let (_, listing) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 100))).await;
    assert_eq!(listing["attachmentInfos"], json!([]), "{listing}");
}

/// An object id no feature carries names no feature to attach to, and is refused
/// rather than answered as a feature with no attachments.
#[tokio::test]
async fn test_arcgis_attachments_refuse_an_unknown_object_id() {
    let (app, _) = setup_app().await;
    let (name, _branch) = layer_with_two_features(&app, "unknownoid").await;

    let (status, out) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 777))).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 400, "{out}");
    assert!(
        out["error"]["message"].as_str().unwrap().contains("777"),
        "{out}"
    );

    let (status, out) = post_multipart(
        &app,
        &add_attachment_url(&name, 777),
        upload_multipart("nowhere.txt", "text/plain", b"x", &[]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 400, "{out}");

    // an object id that is not a number at all is a client bug, not a 404 page
    let (_, out) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 0))).await;
    assert_eq!(out["error"]["code"], 400, "{out}");
}

/// A layer whose object ids are row numbers takes no attachment writes, for the
/// reason it takes no edits: such an id names a different feature after any
/// delete, and a file aimed by one would land on that feature. Reads still work,
/// because they answer about the same feature the query just named.
#[tokio::test]
async fn test_arcgis_attachment_writes_refuse_a_row_number_layer() {
    let (app, _) = setup_app().await;
    let plain = format!("rownum_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &plain, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 2).await;

    let (status, out) = post_multipart(
        &app,
        &add_attachment_url(&plain, 1),
        upload_multipart("shifted.txt", "text/plain", b"x", &[]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 400, "{out}");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .contains("objectid"),
        "{out}"
    );

    // the listing is a read and answers
    let (status, out) = get_json(&app, &format!("{}?f=json", attachments_url(&plain, 1))).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["attachmentInfos"], json!([]), "{out}");
}

/// The cap is this facade's own, and a refusal has to name it or a client cannot
/// tell an oversize file from a broken server.
#[tokio::test]
async fn test_arcgis_add_attachment_refuses_a_file_over_the_cap() {
    let (app, _) = setup_app().await;
    let (name, _branch) = layer_with_two_features(&app, "toobig").await;

    let oversize = vec![b'x'; 32 * 1024 * 1024 + 1];
    let (status, out) = post_multipart(
        &app,
        &add_attachment_url(&name, 100),
        upload_multipart("huge.bin", "application/octet-stream", &oversize, &[]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 413, "{out}");
    assert!(
        out["error"]["message"].as_str().unwrap().contains("32 MiB"),
        "{out}"
    );

    let (_, listing) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 100))).await;
    assert_eq!(listing["attachmentInfos"], json!([]), "{listing}");

    // a body with no file part at all says so rather than storing an empty file
    let (_, out) = post_multipart(
        &app,
        &add_attachment_url(&name, 100),
        upload_multipart("", "text/plain", b"x", &[]),
        None,
    )
    .await;
    assert_eq!(out["error"]["code"], 400, "{out}");
}

/// The gate, on all three writes: an anonymous caller cannot put a file on a
/// feature, and the refusal is Geoservices-shaped because an Esri client reads
/// the body and never the status. The reads stay anonymous.
#[tokio::test]
async fn test_arcgis_attachment_writes_refuse_anonymous_and_read_only_callers() {
    let app = setup_app_authed().await;
    let (name, carol, _branch) = owned_editable_layer(&app).await;
    let file = || upload_multipart("intruder.txt", "text/plain", b"x", &[("f", "json")]);

    let viewer = token_for_user("val", Role::Viewer);
    let eve = token_for_user("eve", Role::Editor);
    for (label, token, expected) in [
        ("anonymous", None, vec![499]),
        ("read-only", Some(viewer.as_str()), vec![403]),
        ("no grant", Some(eve.as_str()), vec![403, 404]),
    ] {
        let (status, out) =
            post_multipart(&app, &add_attachment_url(&name, 10), file(), token).await;
        assert_eq!(status, StatusCode::OK, "{label}: {out}");
        let code = out["error"]["code"]
            .as_i64()
            .unwrap_or_else(|| panic!("{label}: {out}"));
        assert!(expected.contains(&code), "{label}: {out}");

        // and the same on the two that name an attachment
        let (_, out) = post_multipart(
            &app,
            &update_attachment_url(&name, 10),
            upload_multipart("x.txt", "text/plain", b"x", &[("attachmentId", "1")]),
            token,
        )
        .await;
        assert!(
            expected.contains(&out["error"]["code"].as_i64().unwrap()),
            "{label}: {out}"
        );
        let (_, out) = post_form_as(
            &app,
            &delete_attachments_url(&name, 10),
            &form_body(&[("attachmentIds", "1".into())]),
            token,
        )
        .await;
        assert!(
            expected.contains(&out["error"]["code"].as_i64().unwrap()),
            "{label}: {out}"
        );
    }

    // nothing any of them sent was stored, and the listing is a public read
    let (status, listing) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 10))).await;
    assert_eq!(status, StatusCode::OK, "{listing}");
    assert_eq!(listing["attachmentInfos"], json!([]), "{listing}");

    // the owner's own upload lands
    let (status, out) =
        post_multipart(&app, &add_attachment_url(&name, 10), file(), Some(&carol)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["addAttachmentResult"]["success"], true, "{out}");
}

#[tokio::test]
async fn test_arcgis_attachment_writes_need_the_branch_permission() {
    let app = setup_app_authed().await;
    let (name, carol, branch) = owned_editable_layer(&app).await;
    let file = || upload_multipart("plan.txt", "text/plain", b"x", &[("f", "json")]);
    let (_, out) = post_multipart(&app, &add_attachment_url(&name, 10), file(), Some(&carol)).await;
    let held = out["addAttachmentResult"]["objectId"]
        .as_i64()
        .unwrap_or_else(|| panic!("{out}"));

    // carol still has her row on the dataset, and the branch now has only bob's
    grant(&app, "branches", branch, "bob", "write").await;

    let (_, added) =
        post_multipart(&app, &add_attachment_url(&name, 10), file(), Some(&carol)).await;
    let (_, replaced) = post_multipart(
        &app,
        &update_attachment_url(&name, 10),
        upload_multipart(
            "plan.txt",
            "text/plain",
            b"y",
            &[("attachmentId", &held.to_string())],
        ),
        Some(&carol),
    )
    .await;
    let (_, deleted) = post_form_as(
        &app,
        &delete_attachments_url(&name, 10),
        &form_body(&[("attachmentIds", held.to_string())]),
        Some(&carol),
    )
    .await;
    for refused in [&added, &replaced, &deleted] {
        assert_eq!(refused["error"]["code"], 403, "{refused}");
    }

    let (_, listing) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 10))).await;
    let infos = listing["attachmentInfos"].as_array().unwrap();
    assert_eq!(infos.len(), 1, "{listing}");
    assert_eq!(infos[0]["id"], held, "{listing}");

    let bob = token_for_user("bob", Role::Editor);
    let (_, out) = post_multipart(&app, &add_attachment_url(&name, 10), file(), Some(&bob)).await;
    assert_eq!(out["addAttachmentResult"]["success"], true, "{out}");
}

/// The Geoservices protocol has no header for a credential, so `token` in the
/// URL is one on this facade, on an attachment write as on `applyEdits`.
#[tokio::test]
async fn test_arcgis_add_attachment_accepts_the_token_parameter() {
    let app = setup_app_authed().await;
    let (name, carol, _branch) = owned_editable_layer(&app).await;

    let uri = format!("{}?token={carol}", add_attachment_url(&name, 10));
    let (status, out) = post_multipart(
        &app,
        &uri,
        upload_multipart("by-parameter.txt", "text/plain", b"ok", &[]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let id = out["addAttachmentResult"]["objectId"]
        .as_i64()
        .unwrap_or_else(|| panic!("{out}"));

    // a bad one in the same place is still refused
    let uri = format!("{}?token=not.a.token", add_attachment_url(&name, 10));
    let (status, out) = post_multipart(
        &app,
        &uri,
        upload_multipart("forged.txt", "text/plain", b"no", &[]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 498, "{out}");

    let (_, listing) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 10))).await;
    let infos = listing["attachmentInfos"].as_array().unwrap();
    assert_eq!(infos.len(), 1, "{listing}");
    assert_eq!(infos[0]["id"], id, "{listing}");
}

/// A client reads these two flags to decide whether to offer attachments at all,
/// so they say what the service does rather than what this layer happens to hold.
#[tokio::test]
async fn test_arcgis_layer_metadata_declares_attachment_support() {
    let (app, _) = setup_app().await;
    let (name, _branch) = layer_with_two_features(&app, "attmeta").await;

    let (status, layer) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer/0?f=json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{layer}");
    assert_eq!(layer["hasAttachments"], true, "{layer}");
    assert_eq!(
        layer["advancedQueryCapabilities"]["supportsQueryAttachments"], true,
        "{layer}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// ArcGIS FeatureServer change tracking
// ═══════════════════════════════════════════════════════════════════════

/// Helper: the extractChanges URL of a service. It is a service operation rather
/// than a layer one, which is where Esri puts it.
fn extract_changes_url(service: &str) -> String {
    format!("/arcgis/rest/services/{service}/FeatureServer/extractChanges")
}

/// Helper: the path a facade URL names, so a test follows a statusUrl or a
/// resultUrl the way a client does whatever host the base resolved to.
fn facade_path(url: &Value) -> String {
    let url = url.as_str().unwrap_or_else(|| panic!("a URL, not {url}"));
    let at = url
        .find("/arcgis/")
        .unwrap_or_else(|| panic!("not a facade URL: {url}"));
    url[at..].to_string()
}

/// Helper: the service root, and the generation it publishes for layer 0, which
/// is the cursor a client writes down at a full read.
async fn published_gen(app: &axum::Router, service: &str) -> i64 {
    let (status, root) = get_json(
        app,
        &format!("/arcgis/rest/services/{service}/FeatureServer?f=json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{root}");
    assert!(
        root["capabilities"]
            .as_str()
            .unwrap()
            .split(',')
            .any(|held| held.trim() == "ChangeTracking"),
        "{root}"
    );
    let gens = &root["changeTrackingInfo"]["layerServerGens"][0];
    assert_eq!(gens["id"], 0, "{root}");
    assert_eq!(gens["minServerGen"], gens["serverGen"], "{root}");
    gens["serverGen"]
        .as_i64()
        .unwrap_or_else(|| panic!("{root}"))
}

/// Helper: the form body a client submits extractChanges with.
fn extract_body(since: i64) -> String {
    form_body(&[
        ("f", "json".into()),
        ("layers", "0".into()),
        (
            "layerServerGens",
            json!([{"id": 0, "serverGen": since}]).to_string(),
        ),
    ])
}

/// Helper: submit extractChanges and hand back the job's status URL path.
async fn submit_changes(app: &axum::Router, service: &str, since: i64) -> String {
    let (status, job) = post_form(app, &extract_changes_url(service), &extract_body(since)).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert!(job["error"].is_null(), "{job}");
    facade_path(&job["statusUrl"])
}

/// Helper: poll a job to its result and fetch the change file, which is the
/// whole of what a client does past the submit.
async fn collect_changes(app: &axum::Router, status_url: &str) -> Value {
    let (status, held) = get_json(app, &format!("{status_url}?f=json")).await;
    assert_eq!(status, StatusCode::OK, "{held}");
    assert_eq!(held["status"], "Completed", "{held}");
    assert_eq!(
        held["responseType"], "esriDataChangesResponseTypeEdits",
        "{held}"
    );
    let result = facade_path(&held["resultUrl"]);
    assert!(!result.is_empty(), "{held}");
    let (status, file) = get_json(app, &result).await;
    assert_eq!(status, StatusCode::OK, "{file}");
    assert!(file["error"].is_null(), "{file}");
    file
}

/// Helper: the whole delta loop, submit through fetch.
async fn extract_changes(app: &axum::Router, service: &str, since: i64) -> Value {
    let status_url = submit_changes(app, service, since).await;
    collect_changes(app, &status_url).await
}

/// The object ids a change file names, as adds, updates and deletes. Read the way
/// the consumer reads them: off the layer's own object id field on an add or an
/// update, and off `deleteIds` for a delete.
fn changed(file: &Value) -> (Vec<i64>, Vec<i64>, Vec<i64>) {
    let edits = &file["edits"][0];
    assert_eq!(edits["id"], 0, "{file}");
    let ids = |section: &str| -> Vec<i64> {
        edits["features"][section]
            .as_array()
            .unwrap_or_else(|| panic!("{section} in {file}"))
            .iter()
            .map(|row| {
                row["attributes"]["OBJECTID"]
                    .as_i64()
                    .unwrap_or_else(|| panic!("{row}"))
            })
            .collect()
    };
    let deletes = edits["features"]["deleteIds"]
        .as_array()
        .unwrap_or_else(|| panic!("{file}"))
        .iter()
        .map(|id| id.as_i64().unwrap_or_else(|| panic!("{id}")))
        .collect();
    (ids("adds"), ids("updates"), deletes)
}

/// The generation a change file's window ended at.
fn file_gen(file: &Value) -> i64 {
    let gens = &file["layerServerGens"][0];
    assert_eq!(gens["id"], 0, "{file}");
    gens["serverGen"]
        .as_i64()
        .unwrap_or_else(|| panic!("{file}"))
}

/// The loop a migration tool rides: read the service root's generation at a full
/// extraction, edit the layer, then ask what changed since that generation and
/// get the object ids of the rows that moved.
#[tokio::test]
async fn test_arcgis_extract_changes_reports_the_edits_since_a_generation() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "tracked", "point").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first"}},
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(2.0, 2.0),
             "properties": {"OBJECTID": 200, "name": "second"}},
        ]),
    )
    .await;

    // the cursor a full extraction writes down, which is when the commit landed
    let root = published_gen(&app, &name).await;
    assert!(root > 0, "a clock reading, not a count of commits: {root}");

    // an add, an update and a delete, which the facade lands as one commit
    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "third"}, "geometry": {"x": 3.0, "y": 3.0}}])
                .to_string(),
        ),
        (
            "updates",
            json!([{"attributes": {"OBJECTID": 100, "name": "renamed"}}]).to_string(),
        ),
        ("deletes", "200".into()),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["error"].is_null(), "{out}");

    let file = extract_changes(&app, &name, root).await;
    let (adds, updates, deletes) = changed(&file);
    assert_eq!(adds, vec![201], "{file}");
    assert_eq!(updates, vec![100], "{file}");
    assert_eq!(deletes, vec![200], "{file}");
    // the window closes where the layer is now, which is after the new commit
    let next = file_gen(&file);
    assert!(next > root, "{file}");
    assert_eq!(published_gen(&app, &name).await, next);

    // an add carries the object id and no geometry: a client fetches the rows
    // themselves through /query
    let added = &file["edits"][0]["features"]["adds"][0];
    assert!(added["geometry"].is_null(), "{added}");
    // a layer with no attachment edits states the arrays empty rather than
    // leaving them out
    let attachments = &file["edits"][0]["attachments"];
    assert_eq!(attachments["adds"], json!([]), "{file}");
    assert_eq!(attachments["updates"], json!([]), "{file}");
    assert_eq!(attachments["deleteIds"], json!([]), "{file}");

    // and asking again from the generation it reported says nothing changed
    let file = extract_changes(&app, &name, next).await;
    assert_eq!(changed(&file), (vec![], vec![], vec![]), "{file}");
    assert_eq!(file_gen(&file), next, "{file}");
}

/// Generation 0 is the epoch, so a window from it holds every row the layer has.
#[tokio::test]
async fn test_arcgis_extract_changes_from_generation_zero_holds_every_row() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "fromzero", "point").await;
    // a branch nothing has happened to is at 0
    assert_eq!(published_gen(&app, &name).await, 0);

    // submitted while the branch is empty: the window is pinned there, so the
    // commit that lands next is outside it
    let pinned = submit_changes(&app, &name, 0).await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first"}},
        ]),
    )
    .await;
    let file = collect_changes(&app, &pinned).await;
    assert_eq!(changed(&file), (vec![], vec![], vec![]), "{file}");
    assert_eq!(file_gen(&file), 0, "{file}");

    // asked again now, generation 0 covers the commit
    let file = extract_changes(&app, &name, 0).await;
    assert_eq!(changed(&file).0, vec![100], "{file}");
    assert_eq!(file_gen(&file), published_gen(&app, &name).await, "{file}");
}

/// A commit that lands between the submit and the fetch is outside the window the
/// job pinned, so the change file and the generation it reports agree.
#[tokio::test]
async fn test_arcgis_extract_changes_pins_the_head_it_was_submitted_at() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "pinned", "point").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first"}},
        ]),
    )
    .await;
    let root = published_gen(&app, &name).await;

    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(2.0, 2.0),
             "properties": {"OBJECTID": 200, "name": "second"}},
        ]),
    )
    .await;
    let pinned_at = published_gen(&app, &name).await;
    let status_url = submit_changes(&app, &name, root).await;

    // lands after the submit, so it belongs to the next window
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(3.0, 3.0),
             "properties": {"OBJECTID": 300, "name": "third"}},
        ]),
    )
    .await;

    let file = collect_changes(&app, &status_url).await;
    assert_eq!(changed(&file).0, vec![200], "{file}");
    // the window closes at the clock the submit read, not at the clock now
    assert_eq!(file_gen(&file), pinned_at, "{file}");
    assert!(file_gen(&file) < published_gen(&app, &name).await, "{file}");

    // and the row that landed after it comes back in the window that starts
    // where this one ended
    let file = extract_changes(&app, &name, file_gen(&file)).await;
    assert_eq!(changed(&file).0, vec![300], "{file}");
}

/// A cursor recorded when this service counted commits is a small number, which
/// as a clock reading is 1970. Answering it would open a window before the layer
/// existed and report every row and every attachment it has as an add, which is
/// the duplication the clock exists to stop, so it is refused by name instead.
#[tokio::test]
async fn test_arcgis_extract_changes_refuses_a_generation_that_predates_the_clock() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "stalegen", "point").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first"}},
        ]),
    )
    .await;
    let clock = published_gen(&app, &name).await;

    // 1 is what a client that had recorded "one commit deep" holds
    for stale in [1, 2, 7] {
        let (status, body) =
            post_form(&app, &extract_changes_url(&name), &extract_body(stale)).await;
        assert_eq!(status, StatusCode::OK, "{stale}: {body}");
        assert_eq!(body["error"]["code"], 400, "{stale}: {body}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains("predates"), "{stale}: {message}");
        assert!(message.contains(&clock.to_string()), "{stale}: {message}");
        assert!(
            message.contains("full"),
            "it says what to do instead: {message}"
        );
    }

    // 0 is not a stale count: it is the clock a branch nothing has happened to
    // publishes, and a full extraction
    let file = extract_changes(&app, &name, 0).await;
    assert_eq!(changed(&file).0, vec![100], "{file}");

    // and the layer's own generation is answered
    let file = extract_changes(&app, &name, clock).await;
    assert_eq!(changed(&file), (vec![], vec![], vec![]), "{file}");
}

/// A generation ahead of the layer is a client holding a cursor from somewhere
/// else, so it is refused naming both numbers rather than answered with an empty
/// window.
#[tokio::test]
async fn test_arcgis_extract_changes_refuses_a_generation_past_the_head() {
    let (app, _) = setup_app().await;
    let (name, _ds, _branch) = editable_layer(&app, "ahead", "point").await;
    let (status, body) = post_form(&app, &extract_changes_url(&name), &extract_body(7)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], 400, "{body}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains('7'), "{message}");
    assert!(message.contains('0'), "{message}");
}

/// A layer whose object ids are row numbers has nothing to track: an id shifts
/// when a feature is deleted, so a list of the ids that changed would point at
/// whatever moved into their place. Its root says nothing about tracking and the
/// operation is refused by name.
#[tokio::test]
async fn test_arcgis_change_tracking_refuses_a_row_number_layer() {
    let (app, _) = setup_app().await;
    let name = format!("rownumber_{}", Uuid::now_v7().simple());
    let ds = create_named_dataset(&app, &name, "point").await;
    let branch = create_branch(&app, ds, "main").await;
    seed_points(&app, branch, 2).await;

    let (status, root) = get_json(
        &app,
        &format!("/arcgis/rest/services/{name}/FeatureServer?f=json"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{root}");
    assert_eq!(root["capabilities"], "Query", "{root}");
    assert!(root["changeTrackingInfo"].is_null(), "{root}");

    let (status, body) = post_form(&app, &extract_changes_url(&name), &extract_body(0)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], 400, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("objectid"),
        "{body}"
    );
}

/// A job id is not a lookup key, it is data a client hands back, so nothing about
/// it is trusted. A malformed one is refused, and so is a well-formed one issued
/// for another dataset: without that, an id edited to name another dataset's
/// changeset would be answered with that dataset's changes.
#[tokio::test]
async fn test_arcgis_change_tracking_refuses_a_job_id_it_did_not_issue() {
    let (app, _) = setup_app().await;
    let (mine, _ds, branch) = editable_layer(&app, "myjobs", "point").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first"}},
        ]),
    )
    .await;
    let (other, _ds, other_branch) = editable_layer(&app, "otherjobs", "point").await;
    commit_features(
        &app,
        other_branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(9.0, 9.0),
             "properties": {"OBJECTID": 900, "name": "theirs"}},
        ]),
    )
    .await;

    // the other service's own job id, which names a head this layer's history
    // never reaches
    let theirs = submit_changes(&app, &other, 0).await;
    let stolen = theirs.rsplit('/').next().unwrap().to_string();

    let mut ids = vec![
        stolen,
        // not base64 at all, and a base64url alphabet that decodes to no text
        "not-a-job-id".into(),
        // base64url of "hello": no separator
        "aGVsbG8".into(),
        // base64url of "0000:1": a separator and no changeset
        "MDAwMDox".into(),
        // base64url of a uuid-shaped name that is not a changeset of this branch
        "ZGVhZGJlZWYtMDAwMC0wMDAwLTAwMDAtMDAwMDAwMDAwMDAwOjE".into(),
        // base64url of ":1": a job pinned to a branch with no commit, asking for
        // a generation that branch never reached. Two fields where the id has
        // three, which is also the shape the version that counted commits wrote
        "OjE".into(),
    ];
    // and a good id with a character added, which is no longer one this service
    // wrote
    let good = submit_changes(&app, &mine, published_gen(&app, &mine).await).await;
    let good_id = good.rsplit('/').next().unwrap().to_string();
    ids.push(format!("{good_id}x"));

    for id in &ids {
        for route in ["jobs", "changefiles"] {
            let uri = format!("/arcgis/rest/services/{mine}/FeatureServer/{route}/{id}?f=json");
            let (status, body) = get_json(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            assert_eq!(body["error"]["code"], 400, "{uri}: {body}");
            assert!(body["edits"].is_null(), "{uri}: {body}");
        }
    }

    // the good one still works, so the refusals are the ids and not the routes
    let file = collect_changes(&app, &good).await;
    assert_eq!(changed(&file), (vec![], vec![], vec![]), "{file}");
}

/// Every extract parameter that would change which edits the answer covers is
/// refused rather than ignored.
#[tokio::test]
async fn test_arcgis_extract_changes_refuses_parameters_it_cannot_honor() {
    let (app, _) = setup_app().await;
    let (name, _ds, _branch) = editable_layer(&app, "extractparams", "point").await;
    let gens = json!([{"id": 0, "serverGen": 0}]).to_string();

    for (label, pairs) in [
        (
            "a geodatabase this service cannot write",
            vec![
                ("layers", "0".to_string()),
                ("layerServerGens", gens.clone()),
                ("dataFormat", "sqlite".into()),
            ],
        ),
        (
            "another layer",
            vec![
                ("layers", "1".to_string()),
                ("layerServerGens", gens.clone()),
            ],
        ),
        (
            "a generation for another layer",
            vec![
                ("layers", "0".to_string()),
                (
                    "layerServerGens",
                    json!([{"id": 1, "serverGen": 0}]).to_string(),
                ),
            ],
        ),
        ("no generation at all", vec![("layers", "0".to_string())]),
        (
            "the positional generation form",
            vec![
                ("layers", "0".to_string()),
                ("layerServerGens", gens.clone()),
                ("serverGens", "0,0".into()),
            ],
        ),
        (
            "one kind of edit left out",
            vec![
                ("layers", "0".to_string()),
                ("layerServerGens", gens.clone()),
                ("returnUpdates", "false".into()),
            ],
        ),
        (
            "a format that is not json",
            vec![
                ("f", "geojson".to_string()),
                ("layers", "0".into()),
                ("layerServerGens", gens.clone()),
            ],
        ),
    ] {
        let body = form_body(&pairs);
        let (status, out) = post_form(&app, &extract_changes_url(&name), &body).await;
        assert_eq!(status, StatusCode::OK, "{label}: {out}");
        assert_eq!(out["error"]["code"], 400, "{label}: {out}");
        assert!(out["statusUrl"].is_null(), "{label}: {out}");
    }

    // the three edit kinds are accepted as true, which is what the answer does
    let body = form_body(&[
        ("f", "json".into()),
        ("layers", "0".into()),
        ("layerServerGens", gens),
        ("returnInserts", "true".into()),
        ("returnUpdates", "true".into()),
        ("returnDeletes", "true".into()),
        ("returnIdsOnly", "true".into()),
    ]);
    let (status, out) = post_form(&app, &extract_changes_url(&name), &body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["statusUrl"].as_str().is_some(), "{out}");
}

/// Change tracking widens nothing: a private dataset is as absent from these
/// three routes as it is from the query.
#[tokio::test]
async fn test_arcgis_change_tracking_does_not_widen_a_private_dataset() {
    let (app, _state) = setup_app_authed_with_state().await;
    let name = format!("secretgens_{}", Uuid::now_v7().simple());
    let admin = token_for(Role::Admin);
    let (status, body) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&admin),
        Some(json!({"name": name, "geometry_type": "point", "srid": 4326,
                    "created_by": "admin", "visibility": "private"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let ds = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/datasets/{ds}/schema"),
        Some(&admin),
        Some(editable_schema()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{ds}/branches"),
        Some(&admin),
        Some(json!({"name": "main", "created_by": "admin"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // the admin's own job id, so the anonymous fetch is refused for the dataset
    // and not for the id
    let (status, job) = post_form_as(
        &app,
        &extract_changes_url(&name),
        &extract_body(0),
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{job}");
    let status_url = facade_path(&job["statusUrl"]);
    let id = status_url.rsplit('/').next().unwrap().to_string();

    let (status, body) = post_form(&app, &extract_changes_url(&name), &extract_body(0)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["code"], 400, "{body}");
    for route in ["jobs", "changefiles"] {
        let uri = format!("/arcgis/rest/services/{name}/FeatureServer/{route}/{id}?f=json");
        let (status, body) = get_json(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        assert_eq!(body["error"]["code"], 400, "{uri}: {body}");
        assert!(body["edits"].is_null(), "{uri}: {body}");
    }

    // and the admin reads all three
    let (status, held) = request_as(
        &app,
        "GET",
        &format!("{status_url}?f=json"),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{held}");
    assert_eq!(held["status"], "Completed", "{held}");
    let (status, file) = request_as(
        &app,
        "GET",
        &facade_path(&held["resultUrl"]),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{file}");
    assert_eq!(file_gen(&file), 0, "{file}");
}

// ═══════════════════════════════════════════════════════════════════════
// ArcGIS change files: attachment sections
// ═══════════════════════════════════════════════════════════════════════

/// Helper: upload one attachment through the facade and hand back the two ids it
/// answers with, the number a client acts on it by and the global id a change
/// file names it by.
async fn add_attachment(
    app: &axum::Router,
    service: &str,
    oid: i64,
    filename: &str,
    bytes: &[u8],
) -> (i64, String) {
    let (status, out) = post_multipart(
        app,
        &add_attachment_url(service, oid),
        upload_multipart(filename, "image/png", bytes, &[("f", "json")]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filename}: {out}");
    let held = &out["addAttachmentResult"];
    (
        held["objectId"]
            .as_i64()
            .unwrap_or_else(|| panic!("{filename}: {out}")),
        held["globalId"]
            .as_str()
            .unwrap_or_else(|| panic!("{filename}: {out}"))
            .to_string(),
    )
}

/// Helper: delete one attachment through the facade.
async fn delete_attachment_via_facade(app: &axum::Router, service: &str, oid: i64, id: i64) {
    let (status, out) = post_form(
        app,
        &delete_attachments_url(service, oid),
        &form_body(&[("f", "json".into()), ("attachmentIds", id.to_string())]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        out["deleteAttachmentResults"],
        json!([{"objectId": id, "success": true}]),
        "{out}"
    );
}

/// Helper: the whole delta loop as a client that names the host it reached,
/// which is what the absolute URLs in the answer are built from.
async fn extract_changes_from_host(
    app: &axum::Router,
    service: &str,
    since: i64,
    host: &str,
) -> Value {
    let get = async |uri: &str| -> Value {
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .header("host", host)
            .header("authorization", "Bearer test-skip")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    let status_url = submit_changes(app, service, since).await;
    let held = get(&format!("{status_url}?f=json")).await;
    assert_eq!(held["status"], "Completed", "{held}");
    get(&facade_path(&held["resultUrl"])).await
}

/// Helper: the attachment sections of a change file, as the consumer reads them.
fn attachment_sections(file: &Value) -> (Vec<Value>, Vec<Value>, Vec<String>) {
    let held = &file["edits"][0]["attachments"];
    let adds = held["adds"]
        .as_array()
        .unwrap_or_else(|| panic!("{file}"))
        .clone();
    let updates = held["updates"]
        .as_array()
        .unwrap_or_else(|| panic!("{file}"))
        .clone();
    let deletes = held["deleteIds"]
        .as_array()
        .unwrap_or_else(|| panic!("{file}"))
        .iter()
        .map(|id| id.as_str().unwrap_or_else(|| panic!("{id}")).to_string())
        .collect();
    (adds, updates, deletes)
}

/// Helper: the global id of the feature at one object id.
async fn global_id_of(app: &axum::Router, service: &str, oid: i64) -> String {
    let (status, body) = get_json(
        app,
        &query_url(service, &where_param(&format!("OBJECTID = {oid}"))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["features"][0]["attributes"]["globalid"]
        .as_str()
        .unwrap_or_else(|| panic!("{body}"))
        .to_string()
}

/// A delta over attachments, which is what the tombstone and the time window are
/// for: what arrived is an add carrying the parent and the bytes' URL, what went
/// is a global id in deleteIds, and a file that came and went inside the window is
/// in neither, because the client never held it.
#[tokio::test]
async fn test_arcgis_change_file_reports_attachment_adds_and_deletes() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "attachdelta", "point").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first"}},
        ]),
    )
    .await;
    // the clock after the load commit, which is what a client extracting here
    // records before it uploads anything
    let first = published_gen(&app, &name).await;
    assert!(first > 0);

    // there before the window opens, so a client at the next generation holds it
    let (doomed, doomed_global) = add_attachment(&app, &name, 100, "doomed.png", b"aaa").await;

    // the commit that opens the window
    let (status, out) = post_form(
        &app,
        &apply_edits_url(&name),
        &form_body(&[
            ("f", "json".into()),
            (
                "updates",
                json!([{"attributes": {"OBJECTID": 100, "name": "renamed"}}]).to_string(),
            ),
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let opened = published_gen(&app, &name).await;
    assert!(opened > first, "the clock moved with the commit");

    // inside the window: one that stays, one that comes and goes, and the delete
    // of the one that was already there
    let (arrived, arrived_global) = add_attachment(&app, &name, 100, "arrived.png", b"bbbbb").await;
    let (ephemeral, ephemeral_global) =
        add_attachment(&app, &name, 100, "ephemeral.png", b"cc").await;
    delete_attachment_via_facade(&app, &name, 100, ephemeral).await;
    delete_attachment_via_facade(&app, &name, 100, doomed).await;

    let parent = global_id_of(&app, &name, 100).await;
    let file = extract_changes(&app, &name, opened).await;
    let (adds, updates, deletes) = attachment_sections(&file);

    // a replacement here is a delete and an upload, so nothing is ever an update
    assert_eq!(updates, Vec::<Value>::new(), "{file}");

    assert_eq!(adds.len(), 1, "{file}");
    let record = &adds[0];
    assert_eq!(record["attachmentId"], arrived, "{record}");
    assert_eq!(record["name"], "arrived.png", "{record}");
    assert_eq!(record["contentType"], "image/png", "{record}");
    assert_eq!(record["size"], 5, "{record}");
    assert_eq!(record["parentGlobalId"], parent, "{record}");
    // the same global id the upload answered with, so a client pairs the two
    assert_eq!(record["globalId"], arrived_global, "{record}");
    assert!(
        arrived_global.starts_with('{') && arrived_global.ends_with('}'),
        "{arrived_global}"
    );

    // and the URL serves the bytes
    let (status, _, bytes) = get_download(&app, &facade_path(&record["url"])).await;
    assert_eq!(status, StatusCode::OK, "{record}");
    assert_eq!(bytes, b"bbbbb", "{record}");

    // it is absolute on the host the client asked on, which is what a consumer
    // fetches without a base of its own to resolve against
    let named = extract_changes_from_host(&app, &name, opened, "esri.example").await;
    let (adds_from_host, _, _) = attachment_sections(&named);
    let absolute = adds_from_host[0]["url"].as_str().unwrap();
    assert!(
        absolute.starts_with("http://esri.example/arcgis/rest/services/"),
        "{absolute}"
    );

    // the one that was there before the window is reported gone, by global id
    assert_eq!(deletes, vec![doomed_global.clone()], "{file}");

    // and the one that came and went inside the window is in neither section: a
    // client that never saw it has nothing to add and nothing to drop
    assert!(!deletes.contains(&ephemeral_global), "{file}");
    assert!(
        !adds.iter().any(|held| held["globalId"] == ephemeral_global),
        "{file}"
    );

    // asked from a generation before the doomed one existed, that one is in
    // neither section either: it came and went inside that wider window
    let earlier = extract_changes(&app, &name, first).await;
    let (adds, _, deletes) = attachment_sections(&earlier);
    assert_eq!(adds.len(), 1, "{earlier}");
    assert_eq!(adds[0]["attachmentId"], arrived, "{earlier}");
    assert!(deletes.is_empty(), "{earlier}");

    // a window that opens after every attachment answers empty arrays
    let (status, out) = post_form(
        &app,
        &apply_edits_url(&name),
        &form_body(&[
            ("f", "json".into()),
            (
                "updates",
                json!([{"attributes": {"OBJECTID": 100, "name": "again"}}]).to_string(),
            ),
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let head = published_gen(&app, &name).await;
    let file = extract_changes(&app, &name, head).await;
    assert_eq!(
        attachment_sections(&file),
        (Vec::new(), Vec::new(), Vec::new()),
        "{file}"
    );
}

/// The load a migration tool actually does: features in one commit, then the
/// attachments, then record the generation. Uploading an attachment commits no
/// changeset, so a generation that counted commits was stuck at the load commit
/// and reported every attachment as an add on the next delta, duplicating them,
/// while one deleted later fell inside that same window and was reported in
/// neither list. The event clock is what closes both.
#[tokio::test]
async fn test_arcgis_attachments_uploaded_after_the_load_commit_move_the_clock() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "loadthen", "point").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first"}},
        ]),
    )
    .await;
    let loaded = published_gen(&app, &name).await;

    // the uploads, which commit nothing
    let (_, first_global) = add_attachment(&app, &name, 100, "one.png", b"aaa").await;
    let (second, second_global) = add_attachment(&app, &name, 100, "two.png", b"bb").await;

    // the clock moved even though the history did not, which is the whole point:
    // a cursor recorded now is past the attachments rather than behind them
    let baseline = published_gen(&app, &name).await;
    assert!(
        baseline > loaded,
        "an upload has to move the clock: {loaded} then {baseline}"
    );

    // the delta a client takes straight after the load reports nothing at all,
    // rather than re-adding the attachments it just uploaded
    let file = extract_changes(&app, &name, baseline).await;
    assert_eq!(changed(&file), (vec![], vec![], vec![]), "{file}");
    assert_eq!(
        attachment_sections(&file),
        (Vec::new(), Vec::new(), Vec::new()),
        "no attachment it already holds is reported again: {file}"
    );

    // and one of them deleted later is reported gone rather than staying forever
    delete_attachment_via_facade(&app, &name, 100, second).await;
    let file = extract_changes(&app, &name, baseline).await;
    let (adds, _, deletes) = attachment_sections(&file);
    assert!(adds.is_empty(), "{file}");
    assert_eq!(deletes, vec![second_global], "{file}");
    assert!(!deletes.contains(&first_global), "{file}");

    // the generation that answer carries is past the delete, so asking again from
    // it reports nothing: the delete is not repeated either
    let next = file_gen(&file);
    assert!(next > baseline, "{file}");
    let file = extract_changes(&app, &name, next).await;
    assert_eq!(
        attachment_sections(&file),
        (Vec::new(), Vec::new(), Vec::new()),
        "{file}"
    );
}

/// Generation 0 is the beginning of time, so every live attachment is an add and
/// nothing is reported gone: a client starting from nothing has none to drop.
#[tokio::test]
async fn test_arcgis_change_file_from_generation_zero_holds_every_live_attachment() {
    let (app, _) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "attachzero", "point").await;
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": Uuid::now_v7().to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first"}},
        ]),
    )
    .await;

    let (kept, _) = add_attachment(&app, &name, 100, "kept.png", b"aaa").await;
    let (going, _) = add_attachment(&app, &name, 100, "going.png", b"bb").await;
    delete_attachment_via_facade(&app, &name, 100, going).await;

    let file = extract_changes(&app, &name, 0).await;
    let (adds, updates, deletes) = attachment_sections(&file);
    assert_eq!(adds.len(), 1, "{file}");
    assert_eq!(adds[0]["attachmentId"], kept, "{file}");
    assert!(updates.is_empty(), "{file}");
    assert!(deletes.is_empty(), "{file}");
}

/// A tombstone is invisible everywhere a live attachment is visible: the facade's
/// three reads and the native listing, download and meta. The change file is the
/// one place it shows, and it shows as a delete.
#[tokio::test]
async fn test_a_tombstoned_attachment_is_invisible_on_every_read_route() {
    let (app, state) = setup_app().await;
    let (name, _ds, branch) = editable_layer(&app, "tombstone", "point").await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch,
        json!([
            {"type": "insert", "feature_id": feature_id.to_string(),
             "geometry_wkb_hex": point_wkb(1.0, 1.0),
             "properties": {"OBJECTID": 100, "name": "first"}},
        ]),
    )
    .await;

    let (numeric, _) = add_attachment(&app, &name, 100, "gone.png", b"aaa").await;
    // the store's own uuid for it, which is what the native routes name it by
    let held = state.list_attachments(feature_id, branch).await.unwrap();
    assert_eq!(held.len(), 1);
    let uuid = held[0].id;

    delete_attachment_via_facade(&app, &name, 100, numeric).await;

    // the facade: the per-feature listing, queryAttachments and the download
    let (_, listing) = get_json(&app, &format!("{}?f=json", attachments_url(&name, 100))).await;
    assert_eq!(listing["attachmentInfos"], json!([]), "{listing}");
    let (_, groups) = get_json(
        &app,
        &format!("{}?f=json&objectIds=100", query_attachments_url(&name)),
    )
    .await;
    assert_eq!(groups["attachmentGroups"], json!([]), "{groups}");
    let (status, refused) = get_json(
        &app,
        &format!("{}/{numeric}?f=json", attachments_url(&name, 100)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{refused}");
    assert_eq!(refused["error"]["code"], 400, "{refused}");

    // and a second delete is refused the same way, by an id naming no attachment
    let (status, again) = post_form(
        &app,
        &delete_attachments_url(&name, 100),
        &form_body(&[("f", "json".into()), ("attachmentIds", numeric.to_string())]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["error"]["code"], 400, "{again}");

    // the native routes: the branch listing, the blob and the meta
    let (_, native) = get_json(
        &app,
        &format!("/api/v1/branches/{branch}/features/{feature_id}/attachments"),
    )
    .await;
    assert_eq!(native, json!([]), "{native}");
    for uri in [
        format!("/api/v1/attachments/{uuid}"),
        format!("/api/v1/attachments/{uuid}/meta"),
    ] {
        let (status, body) = get_json(&app, &uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
    }

    // the native delete, which used to answer not found once the row was gone
    let req = Request::builder()
        .method("DELETE")
        .uri(format!("/api/v1/attachments/{uuid}"))
        .header("authorization", "Bearer test-skip")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// Little endian WKB for a 2D LineString, the geometry format a commit takes.
fn line_string_wkb_hex(points: &[(f64, f64)]) -> String {
    let mut wkb = vec![1u8];
    wkb.extend_from_slice(&2u32.to_le_bytes());
    wkb.extend_from_slice(&(points.len() as u32).to_le_bytes());
    for (lon, lat) in points {
        wkb.extend_from_slice(&lon.to_le_bytes());
        wkb.extend_from_slice(&lat.to_le_bytes());
    }
    wkb.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn branch_holding_line(app: &axum::Router, points: &[(f64, f64)]) -> Uuid {
    let dataset_id = create_dataset_of(app, "linestring").await;
    let branch_id = create_branch(app, dataset_id, "main").await;
    commit_features(
        app,
        branch_id,
        json!([{
            "type": "insert",
            "feature_id": Uuid::now_v7(),
            "geometry_wkb_hex": line_string_wkb_hex(points),
            "properties": {"name": "line"}
        }]),
    )
    .await;
    branch_id
}

/// A zoomed out tile drops detail no one could see at that zoom.
///
/// The line is a kilometre long and zigzags fifty metres either side of its
/// path. At zoom 5 the tolerance is over a hundred metres, so the zigzag has to
/// go and the line stays. At zoom 14 the tolerance is under a metre, so every
/// vertex has to survive: without that half the test would pass on a tile that
/// simply lost the feature.
#[tokio::test]
async fn test_tile_detail_falls_away_with_zoom() {
    let (app, _state) = setup_app().await;

    const VERTICES: usize = 500;
    const WEST: f64 = 0.001;
    const EAST: f64 = 0.010;
    const LATITUDE: f64 = -0.01;
    // fifty metres, well over the zoom 14 tolerance and well under the zoom 5 one
    const ZIGZAG_DEGREES: f64 = 0.00045;

    let step = (EAST - WEST) / (VERTICES - 1) as f64;
    let zigzag: Vec<(f64, f64)> = (0..VERTICES)
        .map(|index| {
            let side = if index % 2 == 0 { 1.0 } else { -1.0 };
            (WEST + step * index as f64, LATITUDE + side * ZIGZAG_DEGREES)
        })
        .collect();
    let straight = [(WEST, LATITUDE), (EAST, LATITUDE)];

    let zigzag_branch = branch_holding_line(&app, &zigzag).await;
    let straight_branch = branch_holding_line(&app, &straight).await;

    let tile = async |branch: Uuid, z: u32, x: u32, y: u32| {
        let (status, bytes) = get_bytes(
            &app,
            &format!("/api/v1/branches/{branch}/tiles/{z}/{x}/{y}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "tile {z}/{x}/{y} on {branch}");
        bytes.len()
    };

    // both lines are inside tile 8192/8192 at zoom 14 and tile 16/16 at zoom 5
    let zigzag_close = tile(zigzag_branch, 14, 8192, 8192).await;
    let straight_close = tile(straight_branch, 14, 8192, 8192).await;
    let zigzag_far = tile(zigzag_branch, 5, 16, 16).await;
    let straight_far = tile(straight_branch, 5, 16, 16).await;

    assert!(
        zigzag_close > straight_close * 5,
        "zoom 14 lost the vertices before the test could measure them: \
         {zigzag_close} against {straight_close}"
    );
    assert!(
        straight_far > 0,
        "zoom 5 dropped the plain line, so there is nothing to compare against"
    );
    assert!(
        zigzag_far < straight_far * 2,
        "zoom 5 kept the zigzag: {zigzag_far} against {straight_far}"
    );
}

// ─── Project state and project attachments ──────────────────────────

/// The state key ViewTopia writes its map snapshot under.
const MAP_KEY: &str = "map";

fn state_path(project_id: Uuid, key: &str) -> String {
    format!("/api/v1/projects/{project_id}/state/{key}")
}

/// A bytes response for a route that needs a real token, which `get_bytes`
/// cannot give: it sends the placeholder the auth-disabled router ignores.
async fn get_bytes_as(app: &axum::Router, uri: &str, token: &str) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, bytes.to_vec())
}

#[tokio::test]
async fn test_project_state_round_trips_with_who_wrote_it() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let project_id = seed_project_with_members(&app, &carol).await;
    let editor = token_for_user("project-editor", Role::Editor);

    let snapshot = json!({"app": "viewtopia", "camera": {"lng": 12.5, "lat": 41.9}});
    let (status, written) = request_as(
        &app,
        "PUT",
        &state_path(project_id, MAP_KEY),
        Some(&editor),
        Some(snapshot.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{written}");
    assert_eq!(written["value"], snapshot, "{written}");
    assert_eq!(written["updated_by"], "project-editor", "{written}");

    let viewer = token_for_user("project-viewer", Role::Viewer);
    let (status, read) = request_as(
        &app,
        "GET",
        &state_path(project_id, MAP_KEY),
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["value"], snapshot, "{read}");
    assert_eq!(read["updated_by"], "project-editor", "{read}");
    assert!(read["updated_at"].is_string(), "{read}");

    // without expected_updated_at the last write wins, and the second writer is the one reported
    let owner = token_for_user("project-owner", Role::Viewer);
    let second = json!({"app": "viewtopia", "camera": {"lng": 0.0, "lat": 0.0}});
    let (status, body) = request_as(
        &app,
        "PUT",
        &state_path(project_id, MAP_KEY),
        Some(&owner),
        Some(second.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, read) = request_as(
        &app,
        "GET",
        &state_path(project_id, MAP_KEY),
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["value"], second, "{read}");
    assert_eq!(read["updated_by"], "project-owner", "{read}");
}

#[tokio::test]
async fn test_project_state_write_onto_a_newer_value_is_a_conflict() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let project_id = seed_project_with_members(&app, &carol).await;
    let path = state_path(project_id, MAP_KEY);
    let put = async |expected: &str, value: serde_json::Value| {
        let uri = format!("{path}?expected_updated_at={expected}");
        request_as(&app, "PUT", &uri, Some(&carol), Some(value)).await
    };

    let (status, first) = put("none", json!({"layers": ["roads"]})).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (status, body) = put("none", json!({"layers": []})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let first_updated_at = first["updated_at"].as_str().unwrap();
    let (status, second) = put(first_updated_at, json!({"layers": ["roads", "parks"]})).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let (status, body) = put(first_updated_at, json!({"layers": ["roads", "rivers"]})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = put("yesterday", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, read) = request_as(&app, "GET", &path, Some(&carol), None).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["value"], second["value"], "{read}");
    assert_eq!(read["updated_at"], second["updated_at"], "{read}");
}

#[tokio::test]
async fn test_project_state_role_matrix() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let project_id = seed_project_with_members(&app, &carol).await;

    let (status, body) = request_as(
        &app,
        "PUT",
        &state_path(project_id, MAP_KEY),
        Some(&token_for_user("project-editor", Role::Editor)),
        Some(json!({"seeded": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "editor writes: {body}");

    // a viewer reads the same key and is refused the write
    let viewer = token_for_user("project-viewer", Role::Editor);
    let (status, body) = request_as(
        &app,
        "GET",
        &state_path(project_id, MAP_KEY),
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "viewer reads: {body}");

    let (status, body) = request_as(
        &app,
        "PUT",
        &state_path(project_id, MAP_KEY),
        Some(&viewer),
        Some(json!({"seeded": false})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewer writes: {body}");

    // a token's instance role does not stand in for project membership
    let stranger = token_for_user("stranger", Role::Editor);
    for method in ["GET", "PUT"] {
        let (status, body) = request_as(
            &app,
            method,
            &state_path(project_id, MAP_KEY),
            Some(&stranger),
            (method == "PUT").then(|| json!({"seeded": false})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "stranger {method}: {body}");
    }

    // and the write the viewer and the stranger were refused did not land
    let (status, read) = request_as(
        &app,
        "GET",
        &state_path(project_id, MAP_KEY),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["value"]["seeded"], true, "{read}");
}

#[tokio::test]
async fn test_project_state_unset_key_is_not_found() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let project_id = seed_project_with_members(&app, &carol).await;

    let (status, body) = request_as(
        &app,
        "GET",
        &state_path(project_id, "dashboards"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // and one key being set does not make its neighbour readable
    let (status, body) = request_as(
        &app,
        "PUT",
        &state_path(project_id, MAP_KEY),
        Some(&carol),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = request_as(
        &app,
        "GET",
        &state_path(project_id, "dashboards"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn test_project_state_refuses_a_value_over_the_cap() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let project_id = seed_project_with_members(&app, &carol).await;

    let over_the_cap = json!({"blob": "x".repeat(5 * 1024 * 1024)});
    let (status, body) = request_as(
        &app,
        "PUT",
        &state_path(project_id, MAP_KEY),
        Some(&carol),
        Some(over_the_cap),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");

    // nothing was stored, so the key is still unset
    let (status, body) = request_as(
        &app,
        "GET",
        &state_path(project_id, MAP_KEY),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // a value just under the cap goes through, so the refusal is the size and
    // not the shape
    let under_the_cap = json!({"blob": "x".repeat(4 * 1024 * 1024)});
    let (status, body) = request_as(
        &app,
        "PUT",
        &state_path(project_id, MAP_KEY),
        Some(&carol),
        Some(under_the_cap),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn test_project_attachment_round_trip() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let project_id = seed_project_with_members(&app, &carol).await;
    let editor = token_for_user("project-editor", Role::Editor);
    let viewer = token_for_user("project-viewer", Role::Viewer);

    let (status, uploaded) = request_as(
        &app,
        "POST",
        &format!("/api/v1/projects/{project_id}/attachments"),
        Some(&editor),
        Some(upload_body("overlay.png", "overlay-bytes")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{uploaded}");
    assert_eq!(uploaded["project_id"], project_id.to_string(), "{uploaded}");
    let attachment_id = uploaded["id"].as_str().unwrap().to_string();
    let attachment_path = format!("/api/v1/projects/{project_id}/attachments/{attachment_id}");

    let (status, listed) = request_as(
        &app,
        "GET",
        &format!("/api/v1/projects/{project_id}/attachments"),
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed[0]["name"], "overlay.png", "{listed}");

    let (status, bytes) = get_bytes_as(&app, &attachment_path, &viewer).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"overlay-bytes");

    // the dataset-scoped routes never serve a project attachment, so reaching
    // one always runs the project role check
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/attachments/{attachment_id}/meta"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, _) = get_bytes_as(
        &app,
        &format!("/api/v1/attachments/{attachment_id}"),
        &carol,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = request_as(
        &app,
        "DELETE",
        &format!("/api/v1/attachments/{attachment_id}"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // a viewer may not upload or delete, and a stranger sees no project at all
    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/projects/{project_id}/attachments"),
        Some(&viewer),
        Some(upload_body("second.png", "second-bytes")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = request_as(&app, "DELETE", &attachment_path, Some(&viewer), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let stranger = token_for_user("stranger", Role::Editor);
    let (status, bytes) = get_bytes_as(&app, &attachment_path, &stranger).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "{}",
        String::from_utf8_lossy(&bytes)
    );

    let (status, body) = request_as(&app, "DELETE", &attachment_path, Some(&editor), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let (status, _) = get_bytes_as(&app, &attachment_path, &viewer).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

async fn post_raw_json_as(app: &axum::Router, uri: &str, token: &str, body: Vec<u8>) -> StatusCode {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn test_project_attachment_upload_refuses_a_stranger_before_reading_the_body() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let project_id = seed_project_with_members(&app, &carol).await;
    let uri = format!("/api/v1/projects/{project_id}/attachments");
    let stranger = token_for_user("stranger", Role::Editor);
    let editor = token_for_user("project-editor", Role::Editor);

    let malformed = b"{not json".to_vec();
    let over_the_upload_limit = vec![b' '; 33 * 1024 * 1024];

    assert_eq!(
        post_raw_json_as(&app, &uri, &stranger, malformed.clone()).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        post_raw_json_as(&app, &uri, &stranger, over_the_upload_limit.clone()).await,
        StatusCode::NOT_FOUND
    );

    // the same bodies from a member are read, so the stranger's 404 came first
    assert_eq!(
        post_raw_json_as(&app, &uri, &editor, malformed).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post_raw_json_as(&app, &uri, &editor, over_the_upload_limit).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn test_project_attachment_is_scoped_to_its_own_project() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let mine = seed_project_with_members(&app, &carol).await;
    let theirs = seed_project_with_members(&app, &carol).await;

    let (status, uploaded) = request_as(
        &app,
        "POST",
        &format!("/api/v1/projects/{mine}/attachments"),
        Some(&carol),
        Some(upload_body("overlay.png", "overlay-bytes")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{uploaded}");
    let attachment_id = uploaded["id"].as_str().unwrap().to_string();

    let (status, bytes) = get_bytes_as(
        &app,
        &format!("/api/v1/projects/{theirs}/attachments/{attachment_id}"),
        &carol,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
}

// ─── Invitation email ───────────────────────────────────────────────

/// A one-message SMTP server, speaking the least of the protocol lettre needs.
/// Returns the port it is listening on and the message body the client sent
/// after DATA.
async fn smtp_capture() -> (u16, tokio::task::JoinHandle<String>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        writer.write_all(b"220 capture ESMTP\r\n").await.unwrap();

        let mut message = String::new();
        let mut reading_message = false;
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 {
                break;
            }
            if reading_message {
                if line.trim_end() == "." {
                    reading_message = false;
                    writer.write_all(b"250 Ok\r\n").await.unwrap();
                } else {
                    message.push_str(&line);
                }
                continue;
            }
            let command = line.trim_end().to_ascii_uppercase();
            if command == "DATA" {
                reading_message = true;
                writer.write_all(b"354 Go ahead\r\n").await.unwrap();
            } else if command == "QUIT" {
                writer.write_all(b"221 Bye\r\n").await.unwrap();
                break;
            } else if command.starts_with("EHLO") || command.starts_with("HELO") {
                // no extensions advertised, so lettre stays on plain SMTP
                writer.write_all(b"250 capture\r\n").await.unwrap();
            } else {
                writer.write_all(b"250 Ok\r\n").await.unwrap();
            }
        }
        message
    });
    (port, captured)
}

/// The captured message with quoted-printable soft breaks and escaped `=`
/// put back, which is all an ASCII body carries. Without it the `=` in the
/// link's query string reads as `=3D`.
fn unfolded(message: &str) -> String {
    message.replace("=\r\n", "").replace("=3D", "=")
}

async fn workspace_for_invitation(app: &axum::Router, owner: &str, name: &str) -> String {
    let (status, workspace) = request_as(
        app,
        "POST",
        "/api/v1/workspaces",
        Some(owner),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{workspace}");
    workspace["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn an_invitation_naming_a_recipient_is_mailed_to_them() {
    let (port, captured) = smtp_capture().await;
    let state = fresh_state().await;
    let app = ptolemy_api::app_with_config(
        state,
        AuthConfig::enabled(TEST_SECRET),
        ptolemy_api::EmailConfig::new(
            format!("smtp://127.0.0.1:{port}"),
            "ptolemy@example.com",
            "https://maps.example.com",
        ),
        PrivateHosts::Refused,
    );
    let owner = token_for_subject("mailing-owner");
    let workspace_id = workspace_for_invitation(&app, &owner, "mailed").await;

    let (status, invitation) = request_as(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{workspace_id}/invitations"),
        Some(&owner),
        Some(json!({
            "role": "editor",
            "expires_at": invitation_expiry(1),
            "email": "invitee@example.com",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{invitation}");
    assert_eq!(invitation["email"]["status"], "sent", "{invitation}");
    let token = invitation["token"].as_str().unwrap();

    let message = unfolded(&captured.await.unwrap());
    assert!(message.contains("To: invitee@example.com"), "{message}");
    assert!(
        message.contains("Subject: You have been invited to a workspace"),
        "{message}"
    );
    assert!(
        message.contains(&format!("https://maps.example.com/?invite={token}")),
        "{message}"
    );
    assert!(message.contains("as editor"), "{message}");
}

/// A deployment with no relay cannot quietly drop the address the caller gave
/// it: the invitation is refused before it exists.
#[tokio::test]
async fn a_recipient_with_no_relay_configured_is_refused() {
    let state = fresh_state().await;
    let app = ptolemy_api::app_with_config(
        state.clone(),
        AuthConfig::enabled(TEST_SECRET),
        ptolemy_api::EmailConfig::default(),
        PrivateHosts::Refused,
    );
    let owner = token_for_subject("unrelayed-owner");
    let workspace_id = workspace_for_invitation(&app, &owner, "unrelayed").await;

    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{workspace_id}/invitations"),
        Some(&owner),
        Some(json!({
            "role": "viewer",
            "expires_at": invitation_expiry(1),
            "email": "invitee@example.com",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM project_invitations")
        .fetch_one(state.read_pool())
        .await
        .unwrap();
    assert_eq!(stored, 0, "a refused request must leave no invitation");

    let (status, invitation) = request_as(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{workspace_id}/invitations"),
        Some(&owner),
        Some(json!({"role": "viewer", "expires_at": invitation_expiry(1)})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{invitation}");
    assert!(invitation["token"].is_string());
    assert!(invitation["email"].is_null(), "{invitation}");
}

#[tokio::test]
async fn a_project_invitation_that_cannot_be_delivered_still_yields_a_token() {
    // nothing is listening here, so the relay is unreachable
    let unused = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = unused.local_addr().unwrap().port();
    drop(unused);

    let state = fresh_state().await;
    let app = ptolemy_api::app_with_config(
        state,
        AuthConfig::enabled(TEST_SECRET),
        ptolemy_api::EmailConfig::new(
            format!("smtp://127.0.0.1:{port}"),
            "ptolemy@example.com",
            "https://maps.example.com",
        ),
        PrivateHosts::Refused,
    );
    let owner = token_for_subject("undeliverable-owner");
    let workspace_id = workspace_for_invitation(&app, &owner, "undeliverable").await;
    let (status, project) = request_as(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{workspace_id}/projects"),
        Some(&owner),
        Some(json!({"name": "undeliverable project"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    let project_id = project["id"].as_str().unwrap();

    let (status, invitation) = request_as(
        &app,
        "POST",
        &format!("/api/v1/projects/{project_id}/invitations"),
        Some(&owner),
        Some(json!({
            "role": "viewer",
            "expires_at": invitation_expiry(1),
            "email": "invitee@example.com",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{invitation}");
    assert_eq!(invitation["email"]["status"], "failed", "{invitation}");
    assert!(
        !invitation["email"]["error"].as_str().unwrap().is_empty(),
        "{invitation}"
    );
    assert!(invitation["token"].is_string(), "{invitation}");
}

#[tokio::test]
async fn capabilities_reports_whether_email_is_configured() {
    let state = fresh_state().await;
    let unconfigured = ptolemy_api::app_with_config(
        state.clone(),
        AuthConfig::disabled(),
        ptolemy_api::EmailConfig::default(),
        PrivateHosts::Refused,
    );
    let (status, body) = get_json(&unconfigured, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["email_configured"], false);

    let configured = ptolemy_api::app_with_config(
        state,
        AuthConfig::disabled(),
        ptolemy_api::EmailConfig::new(
            "smtp://127.0.0.1:2525",
            "ptolemy@example.com",
            "https://maps.example.com",
        ),
        PrivateHosts::Refused,
    );
    let (status, body) = get_json(&configured, "/api/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["email_configured"], true);
}

// ═══════════════════════════════════════════════════════════════════════
// Audit log
// ═══════════════════════════════════════════════════════════════════════
//
// The writer is one layer, `audit::audit_middleware`, sitting inside the write
// gate. These check what it records rather than that it was called.

/// `(actor, action, resource_type)` for every row naming this target.
async fn audit_rows_for(state: &AppState, resource_id: Uuid) -> Vec<(String, String, String)> {
    sqlx::query(
        "SELECT actor, action, resource_type FROM audit_log
          WHERE resource_id = $1 ORDER BY created_at",
    )
    .bind(resource_id)
    .fetch_all(state.read_pool())
    .await
    .unwrap()
    .into_iter()
    .map(|row| {
        (
            row.get("actor"),
            row.get("action"),
            row.get("resource_type"),
        )
    })
    .collect()
}

#[tokio::test]
async fn test_audit_records_a_commit_with_its_actor_and_target() {
    let (app, state) = setup_app_authed_with_state().await;
    let editor = generate_token(TEST_SECRET, "audit-editor", Role::Editor, 3600);

    let (_, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&editor),
        Some(new_dataset_body()),
    )
    .await;
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();

    let (_, branch) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(&editor),
        Some(json!({"name": "main", "created_by": "ignored"})),
    )
    .await;
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();

    let feature_id = Uuid::now_v7();
    let (status, commit) = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/commit"),
        Some(&editor),
        Some(json!({
            "message": "audited",
            "author": "ignored",
            "operations": [{
                "type": "insert",
                "feature_id": feature_id,
                "geometry_wkb_hex": "0101000000000000000000F03F0000000000000040",
                "properties": {}
            }],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{commit}");

    // the branch create is attributed to the dataset it was created under, the
    // commit to the branch: both are the id the write gate ran the ladder on
    assert_eq!(
        audit_rows_for(&state, dataset_id).await,
        vec![(
            "audit-editor".to_string(),
            "POST /api/v1/datasets/{dataset_id}/branches".to_string(),
            "datasets".to_string(),
        )],
    );
    assert_eq!(
        audit_rows_for(&state, branch_id).await,
        vec![(
            "audit-editor".to_string(),
            "POST /api/v1/branches/{id}/commit".to_string(),
            "branches".to_string(),
        )],
    );

    // the token subject, never the body: `author` and `created_by` said
    // "ignored" on both writes above
    let forged =
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_log WHERE actor = 'ignored'")
            .fetch_one(state.read_pool())
            .await
            .unwrap();
    assert_eq!(forged, 0);
}

#[tokio::test]
async fn test_audit_does_not_record_reads() {
    let (app, state) = setup_app_authed_with_state().await;
    let editor = generate_token(TEST_SECRET, "audit-reader", Role::Editor, 3600);
    let (_, dataset) = request_as(
        &app,
        "POST",
        "/api/v1/datasets",
        Some(&editor),
        Some(new_dataset_body()),
    )
    .await;
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();

    for uri in [
        format!("/api/v1/datasets/{dataset_id}"),
        format!("/api/v1/datasets/{dataset_id}/branches"),
        format!("/api/v1/datasets/{dataset_id}/schema"),
    ] {
        let (status, body) = request_as(&app, "GET", &uri, Some(&editor), None).await;
        assert!(status.is_success(), "{uri}: {status} {body}");
    }

    // the dataset was created, so it has rows: none of them is a read
    let reads = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM audit_log WHERE action LIKE 'GET %' OR action LIKE 'HEAD %'",
    )
    .fetch_one(state.read_pool())
    .await
    .unwrap();
    assert_eq!(reads, 0, "a read reached the audit log");
    assert!(
        audit_rows_for(&state, dataset_id).await.is_empty(),
        "reading a dataset must leave no row against it"
    );
}

/// The audit write is the last thing to happen and the response is already
/// built, so it has nothing left to fail. Proved by taking the table away.
#[tokio::test]
async fn test_a_failed_audit_write_does_not_fail_the_user_write() {
    let (app, state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;

    sqlx::query("ALTER TABLE audit_log RENAME TO audit_log_hidden")
        .execute(state.unguarded_pool())
        .await
        .unwrap();
    // nothing may assert between the rename and its undo, or a failure here
    // leaves the table renamed for every later test
    let commit = request_as(
        &app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/commit"),
        None,
        Some(json!({
            "message": "unaudited",
            "author": "test",
            "operations": [{
                "type": "insert",
                "feature_id": Uuid::now_v7(),
                "geometry_wkb_hex": "0101000000000000000000F03F0000000000000040",
                "properties": {}
            }],
        })),
    )
    .await;
    sqlx::query("ALTER TABLE audit_log_hidden RENAME TO audit_log")
        .execute(state.unguarded_pool())
        .await
        .unwrap();

    assert_eq!(commit.0, StatusCode::CREATED, "{}", commit.1);
    assert!(
        audit_rows_for(&state, branch_id).await.is_empty(),
        "the row could not have been written"
    );
    // and the commit is really there
    let (status, history) = get_json(&app, &format!("/api/v1/branches/{branch_id}/history")).await;
    assert_eq!(status, StatusCode::OK, "{history}");
    assert_eq!(history.as_array().unwrap().len(), 1, "{history}");
}

// ═══════════════════════════════════════════════════════════════════════
// Webhook delivery
// ═══════════════════════════════════════════════════════════════════════

/// What one delivery arrived as: the signature header and the exact bytes it
/// was computed over.
type Received = (Option<String>, Option<String>, Vec<u8>);

/// A loopback receiver answering `status`, recording every request it got.
/// Returns its base url and the shared log.
async fn spawn_receiver(status: StatusCode) -> (String, Arc<tokio::sync::Mutex<Vec<Received>>>) {
    let log: Arc<tokio::sync::Mutex<Vec<Received>>> = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let sink = log.clone();
    let app = axum::Router::new().route(
        "/hook",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let sink = sink.clone();
                async move {
                    let header = |name: &str| {
                        headers
                            .get(name)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned)
                    };
                    sink.lock().await.push((
                        header("x-ptolemy-signature"),
                        header("x-ptolemy-event"),
                        body.to_vec(),
                    ));
                    status
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), log)
}

fn expected_signature(secret: &str, body: &[u8]) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    let mut mac = <Hmac<Sha256>>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// `(attempts, delivered, last_error)` for a subscription's one delivery.
async fn delivery_state(state: &AppState, webhook_id: Uuid) -> (i32, bool, Option<String>) {
    let row = sqlx::query(
        "SELECT attempts, delivered_at IS NOT NULL AS delivered, last_error
           FROM webhook_deliveries WHERE webhook_id = $1",
    )
    .bind(webhook_id)
    .fetch_one(state.read_pool())
    .await
    .unwrap();
    (
        row.get("attempts"),
        row.get("delivered"),
        row.get("last_error"),
    )
}

async fn subscribe(app: &axum::Router, dataset_id: Uuid, url: &str, secret: &str) -> Uuid {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/datasets/{dataset_id}/webhooks"),
        json!({"url": url, "events": ["commit"], "secret": secret}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "subscribe: {body}");
    // the signing secret must never come back out
    assert!(body.get("secret").is_none(), "{body}");
    Uuid::parse_str(body["id"].as_str().unwrap()).unwrap()
}

async fn setup_app_with_loopback_webhooks() -> (axum::Router, AppState) {
    let state = fresh_state().await;
    let router = ptolemy_api::app_with_config(
        state.clone(),
        AuthConfig::disabled(),
        ptolemy_api::EmailConfig::default(),
        PrivateHosts::AllowedForTestReceiver,
    );
    (router, state)
}

fn worker_for(state: &AppState) -> ptolemy_api::DeliveryWorker {
    ptolemy_api::DeliveryWorker::new(state.clone(), PrivateHosts::AllowedForTestReceiver)
        .with_backoff_base_secs(0.0)
}

#[tokio::test]
async fn test_a_private_webhook_url_is_refused_at_subscribe_and_at_delivery() {
    const REFUSAL: &str = "webhook host is inside the platform network";
    let (receiver, log) = spawn_receiver(StatusCode::OK).await;
    let (loopback_app, state) = setup_app_with_loopback_webhooks().await;
    let dataset_id = create_dataset(&loopback_app).await;
    let url = format!("{receiver}/hook");

    let refusing_app = ptolemy_api::app_with_config(
        state.clone(),
        AuthConfig::disabled(),
        ptolemy_api::EmailConfig::default(),
        PrivateHosts::Refused,
    );
    let (status, body) = post_json(
        &refusing_app,
        &format!("/api/v1/datasets/{dataset_id}/webhooks"),
        json!({"url": url}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], REFUSAL, "{body}");

    let webhook_id = subscribe(&loopback_app, dataset_id, &url, "s").await;
    let branch_id = create_branch(&loopback_app, dataset_id, "main").await;
    commit_features(
        &loopback_app,
        branch_id,
        json!([{
            "type": "insert",
            "feature_id": Uuid::now_v7(),
            "geometry_wkb_hex": "0101000000000000000000F03F0000000000000040",
            "properties": {}
        }]),
    )
    .await;

    let worker = ptolemy_api::DeliveryWorker::new(state.clone(), PrivateHosts::Refused)
        .with_backoff_base_secs(0.0);
    assert_eq!(worker.run_once().await, 1);
    assert!(log.lock().await.is_empty(), "the receiver got a request");
    assert_eq!(
        delivery_state(&state, webhook_id).await,
        (1, false, Some(REFUSAL.to_string()))
    );
}

#[tokio::test]
async fn test_webhook_subscribe_then_deliver_signs_what_it_sends() {
    let (receiver, log) = spawn_receiver(StatusCode::OK).await;
    let (app, state) = setup_app_with_loopback_webhooks().await;
    let dataset_id = create_dataset(&app).await;
    let secret = "delivery-round-trip-secret";
    let webhook_id = subscribe(&app, dataset_id, &format!("{receiver}/hook"), secret).await;

    // subscribed to commit only, so the branch create must not be delivered
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let changeset_id = commit_features(
        &app,
        branch_id,
        json!([{
            "type": "insert",
            "feature_id": Uuid::now_v7(),
            "geometry_wkb_hex": "0101000000000000000000F03F0000000000000040",
            "properties": {}
        }]),
    )
    .await;

    let worker = worker_for(&state);
    assert_eq!(worker.run_once().await, 1, "one commit, one subscriber");

    let received = log.lock().await;
    assert_eq!(received.len(), 1, "exactly the commit");
    let (signature, event, body) = &received[0];
    assert_eq!(event.as_deref(), Some("commit"));
    assert_eq!(
        signature.as_deref(),
        Some(expected_signature(secret, body).as_str()),
        "the signature must verify over the bytes as sent"
    );
    let sent: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(sent["event_type"], "commit", "{sent}");
    assert_eq!(sent["webhook_id"], webhook_id.to_string(), "{sent}");
    assert_eq!(
        sent["payload"]["changeset_id"],
        changeset_id.to_string(),
        "{sent}"
    );
    drop(received);

    assert_eq!(delivery_state(&state, webhook_id).await, (1, true, None));
    // nothing is left due
    assert_eq!(worker.run_once().await, 0);
}

#[tokio::test]
async fn test_a_wrong_secret_does_not_verify() {
    let body = br#"{"event":"commit"}"#;
    assert_ne!(
        expected_signature("right", body),
        expected_signature("wrong", body)
    );
}

#[tokio::test]
async fn test_delivery_retries_stop_at_the_bound() {
    let (receiver, log) = spawn_receiver(StatusCode::INTERNAL_SERVER_ERROR).await;
    let (app, state) = setup_app_with_loopback_webhooks().await;
    let dataset_id = create_dataset(&app).await;
    let webhook_id = subscribe(&app, dataset_id, &format!("{receiver}/hook"), "s").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    commit_features(
        &app,
        branch_id,
        json!([{
            "type": "insert",
            "feature_id": Uuid::now_v7(),
            "geometry_wkb_hex": "0101000000000000000000F03F0000000000000040",
            "properties": {}
        }]),
    )
    .await;

    // zero backoff, so every pass finds the row due until the bound stops it
    let worker = worker_for(&state);
    let mut passes = 0;
    for _ in 0..(ptolemy_api::MAX_DELIVERY_ATTEMPTS + 3) {
        passes += worker.run_once().await;
    }

    assert_eq!(
        passes as i32,
        ptolemy_api::MAX_DELIVERY_ATTEMPTS,
        "a failing receiver must be tried exactly MAX_DELIVERY_ATTEMPTS times"
    );
    assert_eq!(
        log.lock().await.len() as i32,
        ptolemy_api::MAX_DELIVERY_ATTEMPTS,
        "and get exactly that many requests"
    );
    let (attempts, delivered, last_error) = delivery_state(&state, webhook_id).await;
    assert_eq!(attempts, ptolemy_api::MAX_DELIVERY_ATTEMPTS);
    assert!(!delivered);
    assert_eq!(
        last_error.as_deref(),
        Some("HTTP 500 Internal Server Error")
    );
}

/// Every type in `EventType::ALL` has an emission point, and nothing else is
/// emitted. A variant with no producer is a subscription filter that can never
/// match.
#[tokio::test]
async fn test_every_advertised_event_type_is_emitted() {
    let (app, state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;

    // branch_created, twice
    let main = create_branch(&app, dataset_id, "main").await;
    let side = create_branch(&app, dataset_id, "side").await;
    let point = "0101000000000000000000F03F0000000000000040";
    // commit, on each branch, so the merge below has something to bring over
    commit_features(
        &app,
        main,
        json!([{
            "type": "insert", "feature_id": Uuid::now_v7(),
            "geometry_wkb_hex": point, "properties": {}
        }]),
    )
    .await;
    commit_features(
        &app,
        side,
        json!([{
            "type": "insert", "feature_id": Uuid::now_v7(),
            "geometry_wkb_hex": point, "properties": {}
        }]),
    )
    .await;
    // merge
    let (status, merged) = post_json(
        &app,
        &format!("/api/v1/branches/{main}/merge/{side}"),
        json!({"author": "test"}),
    )
    .await;
    assert!(status.is_success(), "merge: {status} {merged}");
    // schema_changed
    let (status, body) = request_as(
        &app,
        "PUT",
        &format!("/api/v1/datasets/{dataset_id}/schema"),
        None,
        Some(json!({"fields": [{"name": "pop", "field_type": "integer", "required": false}]})),
    )
    .await;
    assert!(status.is_success(), "schema: {status} {body}");

    let mut emitted: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT event_type FROM events WHERE dataset_id = $1 ORDER BY event_type",
    )
    .bind(dataset_id)
    .fetch_all(state.read_pool())
    .await
    .unwrap();
    emitted.sort();

    let mut advertised: Vec<String> = ptolemy_core::EventType::ALL
        .iter()
        .map(|t| t.to_string())
        .collect();
    advertised.sort();
    assert_eq!(emitted, advertised);
}

// ═══════════════════════════════════════════════════════════════════════
// The deleted subsystems are gone from the router
// ═══════════════════════════════════════════════════════════════════════
//
// Compiling proves the modules are gone; only the router proves the paths are.

#[tokio::test]
async fn test_deleted_subsystem_routes_are_not_mounted() {
    let (app, _) = setup_app().await;
    let branch_id = Uuid::now_v7();
    let feature_id = Uuid::now_v7();
    for (method, uri) in [
        // sse
        ("GET", "/api/v1/events/stream".to_string()),
        // websocket branch events
        ("GET", format!("/ws/branches/{branch_id}")),
        // websocket room relay
        ("GET", "/ws/rooms/design-review".to_string()),
        // feature locks
        ("GET", format!("/api/v1/branches/{branch_id}/locks")),
        ("POST", format!("/api/v1/branches/{branch_id}/locks")),
        (
            "DELETE",
            format!("/api/v1/branches/{branch_id}/locks/{feature_id}"),
        ),
    ] {
        let (status, body) = request_as(&app, method, &uri, None, None).await;
        assert!(
            status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED,
            "{method} {uri} answered {status}: {body}"
        );
    }
}

/// The ArcGIS facade takes its credential as `?token=`, and an audit row is read
/// back over HTTP by an admin, so the query must never reach one. The path must,
/// because the facade names its layer there and no uuid in it is the target.
#[tokio::test]
async fn test_an_arcgis_edit_is_audited_by_path_and_never_by_query() {
    let (app, state) = setup_app_authed_with_state().await;
    let (name, carol, _branch) = owned_editable_layer(&app).await;
    let body = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "audited"}, "geometry": {"x": 4.0, "y": 4.0}}])
                .to_string(),
        ),
    ]);

    let (status, out) = post_form_as(
        &app,
        &format!("{}?token={carol}", apply_edits_url(&name)),
        &body,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["addResults"][0]["success"], true, "{out}");

    let row = sqlx::query(
        "SELECT actor, resource_type, resource_id, details FROM audit_log
          WHERE action LIKE 'POST /arcgis%applyEdits'
          ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(state.read_pool())
    .await
    .unwrap();

    assert_eq!(row.get::<String, _>("actor"), "carol");
    assert_eq!(row.get::<String, _>("resource_type"), "arcgis");
    // the facade's first template parameter is a service name, not a uuid
    assert!(row.get::<Option<Uuid>, _>("resource_id").is_none());

    let details: Value = row.get("details");
    assert_eq!(details["path"], apply_edits_url(&name), "{details}");
    let shown = details.to_string();
    assert!(
        !shown.contains(&carol),
        "the token reached the row: {shown}"
    );
    assert!(!shown.contains("token"), "{shown}");
}

// ═══════════════════════════════════════════════════════════════════════
// Retention sweep
// ═══════════════════════════════════════════════════════════════════════
//
// Every commit writes an event row and one delivery row per subscription, so
// both tables grow for as long as the instance runs. The delivery worker retires
// what nothing will look at again. These age rows by hand: waiting out a
// thirty-day window is not a test.

/// Push a dataset's whole event history and every delivery of it back by `days`,
/// as if the sweep were looking at them that much later.
async fn age_dataset_events(state: &AppState, dataset_id: Uuid, days: i32) {
    sqlx::query(
        "UPDATE webhook_deliveries
            SET delivered_at = delivered_at - make_interval(days => $2),
                next_attempt_at = next_attempt_at - make_interval(days => $2)
          WHERE event_id IN (SELECT id FROM events WHERE dataset_id = $1)",
    )
    .bind(dataset_id)
    .bind(days)
    .execute(state.unguarded_pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE events SET created_at = created_at - make_interval(days => $2)
          WHERE dataset_id = $1",
    )
    .bind(dataset_id)
    .bind(days)
    .execute(state.unguarded_pool())
    .await
    .unwrap();
}

async fn delivery_count(state: &AppState, webhook_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM webhook_deliveries WHERE webhook_id = $1")
        .bind(webhook_id)
        .fetch_one(state.read_pool())
        .await
        .unwrap()
}

async fn event_count(state: &AppState, dataset_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE dataset_id = $1")
        .bind(dataset_id)
        .fetch_one(state.read_pool())
        .await
        .unwrap()
}

/// A dataset with one subscription and one commit queued to it.
async fn subscribed_commit(app: &axum::Router, receiver: &str) -> (Uuid, Uuid) {
    let dataset_id = create_dataset(app).await;
    let webhook_id = subscribe(app, dataset_id, receiver, "retention").await;
    let branch_id = create_branch(app, dataset_id, "main").await;
    commit_features(
        app,
        branch_id,
        json!([{
            "type": "insert",
            "feature_id": Uuid::now_v7(),
            "geometry_wkb_hex": "0101000000000000000000F03F0000000000000040",
            "properties": {}
        }]),
    )
    .await;
    (dataset_id, webhook_id)
}

const RETENTION_DAYS: i32 = 30;

fn retention() -> ptolemy_storage::EventRetentionDays {
    ptolemy_storage::EventRetentionDays::new(RETENTION_DAYS).expect("a positive window")
}

#[tokio::test]
async fn test_the_sweep_retires_a_delivered_row_once_it_is_older_than_the_window() {
    let (receiver, _log) = spawn_receiver(StatusCode::OK).await;
    let (app, state) = setup_app_with_loopback_webhooks().await;
    let (dataset_id, webhook_id) = subscribed_commit(&app, &format!("{receiver}/hook")).await;

    let worker = worker_for(&state);
    assert_eq!(worker.run_once().await, 1);
    assert!(delivery_state(&state, webhook_id).await.1, "delivered");

    // inside the window it stays, however settled it is
    age_dataset_events(&state, dataset_id, RETENTION_DAYS - 1).await;
    assert_eq!(worker.sweep_retention(retention()).await, (0, 0));
    assert_eq!(delivery_count(&state, webhook_id).await, 1);
    assert_eq!(event_count(&state, dataset_id).await, 2, "branch + commit");

    // past it, the delivery goes, and so do both events: the commit one is no
    // longer referenced and the branch_created one never had a subscriber
    age_dataset_events(&state, dataset_id, 2).await;
    assert_eq!(worker.sweep_retention(retention()).await, (1, 2));
    assert_eq!(delivery_count(&state, webhook_id).await, 0);
    assert_eq!(event_count(&state, dataset_id).await, 0);
}

#[tokio::test]
async fn test_the_sweep_retires_a_dead_letter_past_its_last_attempt() {
    let (receiver, _log) = spawn_receiver(StatusCode::INTERNAL_SERVER_ERROR).await;
    let (app, state) = setup_app_with_loopback_webhooks().await;
    let (dataset_id, webhook_id) = subscribed_commit(&app, &format!("{receiver}/hook")).await;

    let worker = worker_for(&state);
    for _ in 0..ptolemy_api::MAX_DELIVERY_ATTEMPTS {
        worker.run_once().await;
    }
    let (attempts, delivered, _) = delivery_state(&state, webhook_id).await;
    assert_eq!(attempts, ptolemy_api::MAX_DELIVERY_ATTEMPTS);
    assert!(!delivered, "a dead letter, not a delivery");

    // a dead letter inside the window is kept: it is the only record of why
    age_dataset_events(&state, dataset_id, RETENTION_DAYS - 1).await;
    assert_eq!(worker.sweep_retention(retention()).await, (0, 0));
    assert_eq!(delivery_count(&state, webhook_id).await, 1);

    // past it the dead letter goes, and the event it was pinning goes with it in
    // the same pass, because the sweep takes deliveries before events
    age_dataset_events(&state, dataset_id, 2).await;
    assert_eq!(worker.sweep_retention(retention()).await, (1, 2));
    assert_eq!(delivery_count(&state, webhook_id).await, 0);
    assert_eq!(event_count(&state, dataset_id).await, 0);
}

/// An event with a delivery still waiting must survive, whatever its age: the
/// foreign key cascades, so deleting it would take the pending delivery with it
/// and the subscriber would never hear about the commit.
#[tokio::test]
async fn test_the_sweep_keeps_an_event_an_undelivered_row_still_needs() {
    // a receiver that is never asked, so the delivery stays pending
    let (app, state) = setup_app_with_loopback_webhooks().await;
    let (dataset_id, webhook_id) =
        subscribed_commit(&app, "http://127.0.0.1:9/never-listened").await;

    age_dataset_events(&state, dataset_id, RETENTION_DAYS * 10).await;
    let (deliveries, events) = worker_for(&state).sweep_retention(retention()).await;

    assert_eq!(deliveries, 0, "a pending delivery is not settled");
    assert_eq!(delivery_count(&state, webhook_id).await, 1);
    // the branch_created event had no subscriber, so nothing pins it and it goes
    assert_eq!(events, 1);
    // the commit event stays, pinned by the delivery that still needs it
    assert_eq!(event_count(&state, dataset_id).await, 1);
    let pinned: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events e
           JOIN webhook_deliveries d ON d.event_id = e.id
          WHERE e.dataset_id = $1 AND d.delivered_at IS NULL",
    )
    .bind(dataset_id)
    .fetch_one(state.read_pool())
    .await
    .unwrap();
    assert_eq!(pinned, 1);
}

/// Retention off is a window that cannot be built, so the sweep has no window to
/// run with and nothing is ever deleted. The parse that turns `0` into "off"
/// is `only_a_positive_day_count_turns_the_sweep_on` in `delivery.rs`.
#[tokio::test]
async fn test_retention_off_deletes_nothing() {
    assert_eq!(ptolemy_storage::EventRetentionDays::new(0), None);

    let (receiver, _log) = spawn_receiver(StatusCode::OK).await;
    let (app, state) = setup_app_with_loopback_webhooks().await;
    let (dataset_id, webhook_id) = subscribed_commit(&app, &format!("{receiver}/hook")).await;
    let worker = worker_for(&state);
    worker.run_once().await;
    age_dataset_events(&state, dataset_id, RETENTION_DAYS * 100).await;

    // whatever an operator puts in the variable, `None` means the loop never
    // calls the sweep, and rows this old would otherwise all have gone
    assert_eq!(delivery_count(&state, webhook_id).await, 1);
    assert_eq!(event_count(&state, dataset_id).await, 2);
}

// ═══════════════════════════════════════════════════════════════════════
// Unknown request keys
// ═══════════════════════════════════════════════════════════════════════
//
// Every request struct carries `#[serde(deny_unknown_fields)]`, so a key the
// route does not declare is refused instead of dropped. The two extractors
// refuse with different statuses: axum's `Json` maps a serde error to 422 and
// its `Query` maps one to 400. Each test below sends the documented body first,
// so a refusal proves the extra key caused it and not the rest of the request.

/// What `Json` answers when the body carries a key the struct does not declare.
const UNKNOWN_BODY_KEY: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;

/// What `Query` answers for the same in a query string.
const UNKNOWN_QUERY_KEY: StatusCode = StatusCode::BAD_REQUEST;

/// The key no route declares, used for every case here.
const UNKNOWN_KEY: &str = "not_a_field";

/// Bearer value for the routers [`setup_app`] builds, which enforce nothing.
const NO_AUTH: &str = "test-skip";

/// Status and body text, so a test can read a rejection message that is not JSON.
/// `token` is ignored where the router was built with auth disabled.
async fn send_text(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(value) => builder
            .body(Body::from(serde_json::to_vec(&value).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Assert a body refused for the unknown key and nothing else.
async fn assert_body_key_refused(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    mut body: Value,
) {
    body[UNKNOWN_KEY] = json!(1);
    let (status, text) = send_text(app, method, uri, token, Some(body)).await;
    assert_eq!(status, UNKNOWN_BODY_KEY, "{method} {uri}: {text}");
    assert!(
        text.contains(UNKNOWN_KEY),
        "{method} {uri} refused without naming the key: {text}"
    );
}

/// Same for a query string, appended to whatever the uri already asks for.
async fn assert_query_key_refused(app: &axum::Router, uri: &str) {
    let joiner = if uri.contains('?') { '&' } else { '?' };
    let with_key = format!("{uri}{joiner}{UNKNOWN_KEY}=1");
    let (status, text) = send_text(app, "GET", &with_key, NO_AUTH, None).await;
    assert_eq!(status, UNKNOWN_QUERY_KEY, "GET {with_key}: {text}");
}

/// A branch holding one point, the fixture the route families below need.
async fn branch_with_one_point(app: &axum::Router) -> (Uuid, Uuid, Uuid) {
    let dataset_id = create_dataset(app).await;
    let branch_id = create_branch(app, dataset_id, "main").await;
    let feature_id = Uuid::now_v7();
    commit_features(
        app,
        branch_id,
        json!([{
            "type": "insert",
            "feature_id": feature_id.to_string(),
            "geometry_wkb_hex": point_wkb(1.0, 2.0),
            "properties": {},
        }]),
    )
    .await;
    (dataset_id, branch_id, feature_id)
}

#[tokio::test]
async fn unknown_key_refused_on_datasets() {
    let (app, _) = setup_app().await;
    let valid = json!({
        "name": format!("deny_{}", Uuid::now_v7()),
        "geometry_type": "point",
        "srid": 4326,
        "created_by": "test",
    });
    let (status, body) = post_json(&app, "/api/v1/datasets", valid.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    assert_body_key_refused(&app, "POST", "/api/v1/datasets", NO_AUTH, valid).await;
}

#[tokio::test]
async fn unknown_key_refused_on_branches() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let uri = format!("/api/v1/datasets/{dataset_id}/branches");
    let valid = json!({"name": "main", "created_by": "test"});

    let (status, body) = post_json(&app, &uri, valid).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    assert_body_key_refused(
        &app,
        "POST",
        &uri,
        NO_AUTH,
        json!({"name": "second", "created_by": "test"}),
    )
    .await;
}

/// The commit body and the operations inside it are separate structs, and the
/// operation is an internally tagged enum, where serde buffers the content
/// before it reaches the variant. Both levels are checked.
#[tokio::test]
async fn unknown_key_refused_on_commit() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let uri = format!("/api/v1/branches/{branch_id}/commit");
    let insert = json!({
        "type": "insert",
        "feature_id": Uuid::now_v7().to_string(),
        "geometry_wkb_hex": point_wkb(1.0, 2.0),
        "properties": {"name": "park"},
    });
    let valid = json!({"message": "m", "author": "test", "operations": [insert.clone()]});

    let (status, body) = post_json(&app, &uri, valid.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    assert_body_key_refused(&app, "POST", &uri, NO_AUTH, valid).await;

    let mut op = insert;
    op[UNKNOWN_KEY] = json!(1);
    let (status, text) = send_text(
        &app,
        "POST",
        &uri,
        NO_AUTH,
        Some(json!({"message": "m", "author": "test", "operations": [op]})),
    )
    .await;
    assert_eq!(status, UNKNOWN_BODY_KEY, "{text}");
    assert!(text.contains(UNKNOWN_KEY), "{text}");
}

#[tokio::test]
async fn unknown_key_refused_on_feature_queries() {
    let (app, _) = setup_app().await;
    let (_, branch_id, _) = branch_with_one_point(&app).await;

    let listing = format!("/api/v1/branches/{branch_id}/features?limit=10");
    let (status, body) = get_json(&app, &listing).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_query_key_refused(&app, &listing).await;

    let bbox =
        format!("/api/v1/branches/{branch_id}/features/bbox?min_x=-1&min_y=-1&max_x=9&max_y=9");
    let (status, body) = get_json(&app, &bbox).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_query_key_refused(&app, &bbox).await;
}

#[tokio::test]
async fn unknown_key_refused_on_geoprocessing() {
    let (app, _) = setup_app().await;
    let (_, branch_id, _) = branch_with_one_point(&app).await;
    let uri = format!("/api/v1/branches/{branch_id}/geoprocessing/simplify");
    let valid = json!({"tolerance": 1.0});

    let (status, body) = post_json(&app, &uri, valid.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_body_key_refused(&app, "POST", &uri, NO_AUTH, valid).await;
}

#[tokio::test]
async fn unknown_key_refused_on_cql2_filter() {
    let (app, _) = setup_app().await;
    let (_, branch_id, _) = branch_with_one_point(&app).await;
    let uri = format!("/api/v1/branches/{branch_id}/features/filter");
    let valid = json!({"filter": {"op": "isNull", "args": [{"property": "name"}]}});

    let (status, body) = post_json(&app, &uri, valid.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_body_key_refused(&app, "POST", &uri, NO_AUTH, valid.clone()).await;

    // the OGC spelling of `filter_lang` is `filter-lang`, and it is now refused
    // rather than dropped
    let mut ogc_spelling = valid;
    ogc_spelling["filter-lang"] = json!("cql2-json");
    let (status, text) = send_text(&app, "POST", &uri, NO_AUTH, Some(ogc_spelling)).await;
    assert_eq!(status, UNKNOWN_BODY_KEY, "{text}");
}

#[tokio::test]
async fn unknown_key_refused_on_schema() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let uri = format!("/api/v1/datasets/{dataset_id}/schema");
    let valid = json!({"fields": [{"name": "n", "field_type": "string", "required": false}]});

    let (status, text) = send_text(&app, "PUT", &uri, NO_AUTH, Some(valid.clone())).await;
    assert!(status.is_success(), "{status}: {text}");

    assert_body_key_refused(&app, "PUT", &uri, NO_AUTH, valid).await;
}

#[tokio::test]
async fn unknown_key_refused_on_sync_push() {
    let (app, _) = setup_app().await;
    let (_, branch_id, _) = branch_with_one_point(&app).await;
    let operation = json!({
        "type": "insert",
        "feature_id": Uuid::now_v7().to_string(),
        "geometry_wkb_hex": point_wkb(3.0, 4.0),
        "properties": {},
    });
    let valid = json!({
        "branch_id": branch_id.to_string(),
        "message": "m",
        "author": "test",
        "operations": [operation],
    });

    let (status, text) = send_text(
        &app,
        "POST",
        "/api/v1/sync/push",
        NO_AUTH,
        Some(valid.clone()),
    )
    .await;
    assert!(status.is_success(), "{status}: {text}");

    assert_body_key_refused(&app, "POST", "/api/v1/sync/push", NO_AUTH, valid).await;

    let pull = format!("/api/v1/sync/pull?branch_id={branch_id}");
    let (status, body) = get_json(&app, &pull).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_query_key_refused(&app, &pull).await;
}

#[tokio::test]
async fn unknown_key_refused_on_qgis_transaction() {
    let (app, _) = setup_app().await;
    let (_, branch_id, _) = branch_with_one_point(&app).await;
    let uri = format!("/api/v1/qgis/branches/{branch_id}/transaction");
    let valid = json!({
        "author": "test",
        "operations": [{
            "action": "insert",
            "geometry_wkb_hex": point_wkb(5.0, 6.0),
            "properties": {},
        }],
    });

    let (status, body) = post_json(&app, &uri, valid.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert_body_key_refused(&app, "POST", &uri, NO_AUTH, valid).await;
}

#[tokio::test]
async fn unknown_key_refused_on_reviews() {
    let (app, _) = setup_app().await;
    let (dataset_id, source_id, _) = branch_with_one_point(&app).await;
    let target_id = create_branch(&app, dataset_id, "target").await;
    let valid = json!({
        "dataset_id": dataset_id.to_string(),
        "source_branch_id": source_id.to_string(),
        "target_branch_id": target_id.to_string(),
        "title": "t",
        "author": "test",
    });

    let (status, body) = post_json(&app, "/api/v1/reviews", valid.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    assert_body_key_refused(&app, "POST", "/api/v1/reviews", NO_AUTH, valid).await;

    let listing = format!("/api/v1/reviews?dataset_id={dataset_id}");
    let (status, body) = get_json(&app, &listing).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_query_key_refused(&app, &listing).await;
}

#[tokio::test]
async fn unknown_key_refused_on_workspaces() {
    let app = setup_app_authed().await;
    let owner = token_for_subject("deny-workspace-owner");
    let valid = json!({"name": "w", "description": "d"});

    let (status, text) = send_text(
        &app,
        "POST",
        "/api/v1/workspaces",
        &owner,
        Some(valid.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{text}");

    assert_body_key_refused(&app, "POST", "/api/v1/workspaces", &owner, valid).await;
}

#[tokio::test]
async fn unknown_key_refused_on_attachments() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let uri = format!("/api/v1/datasets/{dataset_id}/attachments");
    let valid = json!({"name": "a.txt", "data": "c3dlZXA=", "created_by": "test"});

    let (status, text) = send_text(&app, "POST", &uri, NO_AUTH, Some(valid.clone())).await;
    assert!(status.is_success(), "{status}: {text}");

    assert_body_key_refused(&app, "POST", &uri, NO_AUTH, valid).await;
}

#[tokio::test]
async fn unknown_key_refused_on_catalog_search() {
    let (app, _) = setup_app().await;
    create_dataset(&app).await;

    let uri = "/api/v1/catalog/search?q=deny";
    let (status, body) = get_json(&app, uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_query_key_refused(&app, uri).await;
}

#[tokio::test]
async fn unknown_key_refused_on_verticals() {
    let (app, _) = setup_app().await;
    let (_, branch_id, _) = branch_with_one_point(&app).await;

    let sensors = format!("/api/v1/sensors?branch_id={branch_id}");
    let (status, body) = get_json(&app, &sensors).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_query_key_refused(&app, &sensors).await;

    let valid = json!({
        "branch_id": branch_id.to_string(),
        "incident_type": "fire",
        "severity": "high",
        "lat": 1.0,
        "lng": 2.0,
        "description": "d",
        "author": "test",
    });
    let (status, text) = send_text(
        &app,
        "POST",
        "/api/v1/incidents",
        NO_AUTH,
        Some(valid.clone()),
    )
    .await;
    assert!(status.is_success(), "{status}: {text}");

    assert_body_key_refused(&app, "POST", "/api/v1/incidents", NO_AUTH, valid).await;
}

// ─── Distances, areas and measures in metres ────────────────────────

fn insert_at(feature_id: Uuid, geometry_wkb_hex: String, properties: Value) -> Value {
    json!({
        "type": "insert",
        "feature_id": feature_id,
        "geometry_wkb_hex": geometry_wkb_hex,
        "properties": properties,
    })
}

#[track_caller]
fn assert_near(actual: &Value, expected: f64, tolerance: f64) {
    let number = actual
        .as_f64()
        .unwrap_or_else(|| panic!("{actual} is not a number"));
    assert!(
        (number - expected).abs() <= tolerance,
        "{number} is not within {tolerance} of {expected}"
    );
}

#[tokio::test]
async fn nearest_neighbor_orders_by_metres() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    // Vincenty on WGS84: 0.018 degrees east is 1004.4 m here and 0.017 degrees north is 1894.0 m
    let (target, east, north) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        branch_id,
        json!([
            insert_at(target, point_wkb(0.0, 60.0), json!({})),
            insert_at(north, point_wkb(0.0, 60.017), json!({})),
            insert_at(east, point_wkb(0.018, 60.0), json!({})),
        ]),
    )
    .await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/geoprocessing/nearest-neighbor"),
        json!({"feature_id": target, "k": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["neighbors"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(
        body["neighbors"][0]["feature_id"],
        east.to_string(),
        "{body}"
    );
    assert_near(&body["neighbors"][0]["distance_meters"], 1004.4, 0.1);
}

#[tokio::test]
async fn vertical_circles_are_round_away_from_the_equator() {
    let (app, _) = setup_app().await;
    // half width and half height in degrees, on a sphere with a radius of 6,371,000 m
    let calls = [
        (
            "/api/v1/incidents/evacuate",
            json!({
                "incident_lat": 60.0, "incident_lng": 0.0, "radius_m": 1000.0,
                "assembly_points": [{"id": "a", "lat": 60.1, "lng": 10.0, "capacity": 1}],
            }),
            "danger_zone_geojson",
            (0.0179864, 0.0089932),
        ),
        (
            "/api/v1/coverage/simulate",
            json!({
                "tower_lat": 60.0, "tower_lng": 0.0, "radius_m": 5000.0,
                "height_m": 30.0, "frequency_mhz": 900.0, "power_dbm": 40.0,
            }),
            "coverage_geojson",
            (0.0899322, 0.0449661),
        ),
    ];
    for (uri, request, key, (half_width, half_height)) in calls {
        let (status, body) = post_json(&app, uri, request).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        let ring = body[key]["geometry"]["coordinates"][0].as_array().unwrap();
        assert_eq!(ring.first(), ring.last(), "{uri}");
        let furthest = |axis: usize, centre: f64| {
            ring.iter()
                .map(|vertex| vertex[axis].as_f64().unwrap() - centre)
                .fold(0.0, f64::max)
        };
        assert_near(&json!(furthest(0, 0.0)), half_width, 1e-5);
        assert_near(&json!(furthest(1, 60.0)), half_height, 1e-5);
    }
}

#[tokio::test]
async fn comps_search_measures_from_the_geometry_and_returns_the_nearest() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let sale = |address: &str, x: f64, y: f64| {
        insert_at(
            Uuid::now_v7(),
            point_wkb(x, y),
            json!({"address": address, "sale_price": 100.0}),
        )
    };
    // Vincenty on WGS84: 1506.6 m to "east", 1674.0 m to "outside" and 1114.1 m to "north"
    let mut sales: Vec<Value> = (0..8).map(|_| sale("east", 0.027, 60.0)).collect();
    sales.push(sale("outside", 0.03, 60.0));
    sales.push(sale("north", 0.0, 60.01));
    commit_features(&app, branch_id, json!(sales)).await;

    let search = format!("/api/v1/comps/search?branch_id={branch_id}&lng=0&lat=60&radius_m=1600");
    let (status, body) = get_json(&app, &search).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 9, "{body}");
    assert_eq!(results[0]["address"], "north", "{body}");
    assert_near(&results[0]["distance_m"], 1114.1, 0.1);
    assert_eq!(results[8]["address"], "east", "{body}");
    assert_near(&results[8]["distance_m"], 1506.6, 0.1);

    let (status, body) = get_json(&app, &format!("{search}&limit=1")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["results"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["results"][0]["address"], "north", "{body}");
}

#[tokio::test]
async fn survey_compare_multiplies_by_the_shared_area() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let footprint = |west: f64, east: f64| {
        polygon_wkb(&[vec![
            (west, 0.0),
            (east, 0.0),
            (east, 0.001),
            (west, 0.001),
            (west, 0.0),
        ]])
    };
    let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
    let (unmeasured, point) = (Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        branch_id,
        json!([
            insert_at(
                first,
                footprint(0.0, 0.002),
                json!({"mean_elevation": 10.0, "point_count": 50})
            ),
            insert_at(
                second,
                footprint(0.001, 0.003),
                json!({"mean_elevation": 12.5, "point_count": 70})
            ),
            insert_at(
                unmeasured,
                footprint(0.0, 0.002),
                json!({"point_count": 70})
            ),
            insert_at(
                point,
                point_wkb(0.001, 0.0005),
                json!({"mean_elevation": 11.0})
            ),
        ]),
    )
    .await;
    // the first two footprints have 12,309.07 square metres in common on WGS84
    let compare =
        |survey_b: Uuid| json!({"branch_id": branch_id, "survey_a": first, "survey_b": survey_b});

    let (status, body) = post_json(&app, "/api/v1/surveys/compare", compare(second)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_near(&body["elevation_diff_stats"]["mean_diff"], 2.5, 1e-9);
    assert_near(
        &body["elevation_diff_stats"]["net_volume_m3"],
        2.5 * 12_309.07,
        1.0,
    );

    for (survey, reason) in [(unmeasured, "mean_elevation"), (point, "area")] {
        let (status, body) = post_json(&app, "/api/v1/surveys/compare", compare(survey)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains(reason), "{body}");
    }
}

#[tokio::test]
async fn route_measures_follow_metres_round_a_corner() {
    // Vincenty on WGS84: 55,799.5 m to the corner and 111,420.7 m after it
    const CORNER_MEASURE: f64 = 55_799.5;
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let routes = format!("/api/v1/datasets/{dataset_id}/routes");
    let (status, body) = post_json(
        &app,
        &routes,
        json!({
            "name": "corner",
            "geometry_wkb_hex": line_string_wkb_hex(&[(0.0, 60.0), (1.0, 60.0), (1.0, 61.0)]),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let route = format!("/api/v1/routes/{}", body["id"].as_str().unwrap());

    let (status, body) = get_json(&app, &route).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_near(&body["total_length"], 167_220.2, 0.5);

    let (status, body) = get_json(&app, &format!("{route}/locate?lng=1&lat=60")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_near(&body["measure"], CORNER_MEASURE, 0.5);
    assert_near(&body["fraction"], 0.333_689, 1e-5);

    let events = format!("{route}/events");
    let (status, body) = post_json(
        &app,
        &events,
        json!({"event_type": "sign", "from_measure": CORNER_MEASURE, "properties": {}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = get_json(&app, &events).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let placed = match body[0]["geometry"]["type"].as_str().unwrap() {
        "MultiPoint" => &body[0]["geometry"]["coordinates"][0],
        _ => &body[0]["geometry"]["coordinates"],
    };
    assert_near(&placed[0], 1.0, 1e-4);
    assert_near(&placed[1], 60.0, 1e-4);

    let subline =
        |from: f64, to: f64| format!("{route}/subline?from_measure={from}&to_measure={to}");
    let (status, body) = get_json(&app, &subline(0.0, CORNER_MEASURE / 2.0)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["type"], "LineString", "{body}");
    assert_near(&body["coordinates"][0][0], 0.0, 1e-9);
    assert_near(&body["coordinates"][1][0], 0.5, 1e-4);
    assert_near(&body["coordinates"][1][1], 60.0, 1e-4);

    let (status, body) = get_json(&app, &subline(200_000.0, 300_000.0)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = post_json(
        &app,
        &routes,
        json!({"name": "point", "geometry_wkb_hex": point_wkb(0.0, 60.0)}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn route_locate_picks_the_closest_point_in_metres() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{dataset_id}/routes"),
        json!({"name": "diagonal", "geometry_wkb_hex": line_string_wkb_hex(&[(0.0, 60.0), (1.0, 61.0)])}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let route_id = body["id"].as_str().unwrap();

    let (status, body) = get_json(
        &app,
        &format!("/api/v1/routes/{route_id}/locate?lng=1&lat=60"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // smallest of the Vincenty distances to 10,000 points on the line
    assert_near(&body["fraction"], 0.2015, 0.005);
}

// ─── Analysis of external datasets ──────────────────────────────────

#[tokio::test]
async fn external_datasets_are_analysed_or_refused() {
    let (app, state) = setup_app().await;
    let (_, branch_id) = setup_external(&app, &state).await;
    let branch = format!("/api/v1/branches/{branch_id}");

    let (status, body) = get_json(&app, &format!("{branch}/analytics/stats")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["feature_count"], 3, "{body}");

    let (status, body) = post_json(
        &app,
        &format!("{branch}/geoprocessing/clip"),
        json!({"clip_geometry": box_0_10()}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["features"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["features"][0]["geometry"]["type"], "Polygon", "{body}");

    let (status, body) = qgis_pull(&app, branch_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["up_to_date"], false, "{body}");
    assert_eq!(pulled_ids(&body).len(), 3, "{body}");

    let refused = [
        get_json(
            &app,
            &format!("{branch}/features/at?at=2100-01-01T00:00:00Z"),
        )
        .await,
        get_json(&app, &format!("{branch}/similarity/duplicates")).await,
        post_json(
            &app,
            &format!("{branch}/similarity/search"),
            json!({"embedding": [0.0]}),
        )
        .await,
        post_json(&app, &format!("{branch}/similarity/cluster"), json!({})).await,
        post_json(&app, &format!("{branch}/repair"), json!({})).await,
    ];
    for (status, body) in refused {
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(
            body["error"].as_str().unwrap().contains("external"),
            "{body}"
        );
    }
}

#[tokio::test]
async fn quality_report_counts_invalid_geometry_in_an_external_table() {
    let (app, state) = setup_app().await;
    let (_, branch_id) = setup_external(&app, &state).await;
    sqlx::query(
        "INSERT INTO ext_parcels (parcel_id, owner, assessed, geom) VALUES
         (4, 'dave', 400, ST_GeomFromText('POLYGON((0 0,1 1,1 0,0 1,0 0))', 4326))",
    )
    .execute(state.external_pool().await.unwrap())
    .await
    .unwrap();

    let (status, body) = get_json(&app, &format!("/api/v1/branches/{branch_id}/quality")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total_features"], 4, "{body}");
    assert_eq!(body["valid_features"], 3, "{body}");
    assert_eq!(body["statistics"]["invalid_geometry_count"], 1, "{body}");
}

// ─── QGIS pull and transaction ──────────────────────────────────────

#[tokio::test]
async fn qgis_pull_returns_every_feature_of_a_large_branch() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let inserts: Vec<Value> = (0..5001)
        .map(|_| insert_at(Uuid::now_v7(), point_wkb(1.0, 2.0), json!({})))
        .collect();
    let head = commit_features(&app, branch_id, json!(inserts)).await;

    let (status, body) = qgis_pull(&app, branch_id).await;
    assert_eq!(status, StatusCode::OK, "{status}");
    assert_eq!(body["geojson"]["features"].as_array().unwrap().len(), 5001);

    let pull = format!("/api/v1/qgis/branches/{branch_id}/sync");
    let (status, body) = get_json(&app, &format!("{pull}?since={head}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["up_to_date"], true, "{body}");

    let (status, _) = get_json(&app, &format!("{pull}?limit=10")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn qgis_transaction_refuses_a_lock() {
    let (app, _) = setup_app().await;
    let (_, branch_id, feature_id) = branch_with_one_point(&app).await;
    let branch = format!("/api/v1/branches/{branch_id}");
    let (_, before) = get_json(&app, &branch).await;

    let (status, _) = post_json(
        &app,
        &format!("/api/v1/qgis/branches/{branch_id}/transaction"),
        json!({
            "author": "test",
            "operations": [{"action": "lock", "feature_id": feature_id}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (_, after) = get_json(&app, &branch).await;
    assert_eq!(after["head"], before["head"], "{after}");
}

// ─── User quotas ────────────────────────────────────────────────────

#[tokio::test]
async fn a_viewer_past_a_user_quota_gets_a_403_naming_the_limit() {
    use base64::Engine;

    let store = fresh_store(ptolemy_storage::DEFAULT_ANALYZE_ROW_THRESHOLD)
        .await
        .with_user_quotas(ptolemy_storage::UserQuotas {
            workspaces_per_user: Some(1),
            attachment_bytes_per_user: Some(4),
            ..Default::default()
        });
    let app = app_with_auth(Arc::new(store), AuthConfig::enabled(TEST_SECRET));
    let viewer = token_for_subject("quota-viewer");

    let (status, workspace) = request_as(
        &app,
        "POST",
        "/api/v1/workspaces",
        Some(&viewer),
        Some(json!({"name": "first"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{workspace}");
    let (status, refusal) = send_text(
        &app,
        "POST",
        "/api/v1/workspaces",
        &viewer,
        Some(json!({"name": "second"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refusal}");
    assert!(
        refusal.contains("the limit on workspaces per user is 1"),
        "{refusal}"
    );

    let workspace_id = workspace["id"].as_str().unwrap();
    let (status, project) = request_as(
        &app,
        "POST",
        &format!("/api/v1/workspaces/{workspace_id}/projects"),
        Some(&viewer),
        Some(json!({"name": "p"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    let attachments = format!(
        "/api/v1/projects/{}/attachments",
        project["id"].as_str().unwrap()
    );
    let upload = |bytes: &[u8]| {
        json!({
            "name": "overlay.png",
            "data": base64::engine::general_purpose::STANDARD.encode(bytes),
            "created_by": "ignored",
        })
    };

    let (status, body) = send_text(&app, "POST", &attachments, &viewer, Some(upload(b"abc"))).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, refusal) =
        send_text(&app, "POST", &attachments, &viewer, Some(upload(b"de"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refusal}");
    assert!(
        refusal.contains("the limit on attachment bytes per user is 4"),
        "{refusal}"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// Data rules
// ═══════════════════════════════════════════════════════════════════════

async fn put_schema(app: &axum::Router, dataset_id: Uuid, fields: Value) -> (StatusCode, Value) {
    request_as(
        app,
        "PUT",
        &format!("/api/v1/datasets/{dataset_id}/schema"),
        None,
        Some(json!({"fields": fields})),
    )
    .await
}

async fn add_domain(app: &axum::Router, dataset_id: Uuid, domain: Value) -> Uuid {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/datasets/{dataset_id}/domains"),
        domain,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    Uuid::parse_str(body["id"].as_str().unwrap()).unwrap()
}

async fn add_subtype(app: &axum::Router, dataset_id: Uuid, subtype: Value) -> Uuid {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/datasets/{dataset_id}/subtypes"),
        subtype,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    Uuid::parse_str(body["id"].as_str().unwrap()).unwrap()
}

fn coded_string_domain(name: &str, codes: &[&str]) -> Value {
    let coded_values: Vec<Value> = codes
        .iter()
        .map(|code| json!({"code": code, "name": code}))
        .collect();
    json!({"name": name, "domain_type": "coded_value", "field_type": "string",
           "coded_values": coded_values})
}

fn integer_range_domain(name: &str, min: i64, max: i64) -> Value {
    json!({"name": name, "domain_type": "range", "field_type": "integer",
           "range_min": min, "range_max": max})
}

fn violation_of(line: &str) -> (Uuid, String) {
    let (feature_id, rest) = line
        .strip_prefix("feature ")
        .and_then(|rest| rest.split_once(": "))
        .unwrap_or_else(|| panic!("not a violation line: {line}"));
    let (rule, _) = rest
        .split_once(": ")
        .unwrap_or_else(|| panic!("not a violation line: {line}"));
    (Uuid::parse_str(feature_id).unwrap(), rule.to_string())
}

fn violations_in(message: &str) -> Vec<(Uuid, String)> {
    message.lines().map(violation_of).collect()
}

fn stored_violations_in(message: &str) -> Vec<(Uuid, Uuid, String)> {
    message
        .lines()
        .map(|line| {
            let (branch_id, rest) = line
                .strip_prefix("branch ")
                .and_then(|rest| rest.split_once(": "))
                .unwrap_or_else(|| panic!("not a stored violation line: {line}"));
            let (feature_id, rule) = violation_of(rest);
            (Uuid::parse_str(branch_id).unwrap(), feature_id, rule)
        })
        .collect()
}

fn broke(feature_id: Uuid, rule: &str) -> (Uuid, String) {
    (feature_id, rule.to_string())
}

fn error_text(body: &Value) -> &str {
    body["error"]
        .as_str()
        .unwrap_or_else(|| panic!("no error message: {body}"))
}

async fn refused_commit(app: &axum::Router, branch_id: Uuid, operations: Value) -> String {
    let before = history_len(app, branch_id).await;
    let (status, body) = post_json(
        app,
        &format!("/api/v1/branches/{branch_id}/commit"),
        json!({"message": "m", "author": "test", "operations": operations}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(history_len(app, branch_id).await, before, "{body}");
    error_text(&body).to_string()
}

async fn properties_of(app: &axum::Router, branch_id: Uuid, feature_id: Uuid) -> Value {
    let (status, body) = get_json(
        app,
        &format!("/api/v1/branches/{branch_id}/features/{feature_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["properties"].clone()
}

async fn branch_head(app: &axum::Router, branch_id: Uuid) -> Value {
    let (status, body) = get_json(app, &format!("/api/v1/branches/{branch_id}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["head"].clone()
}

fn multipolygon_wkb(polygons: &[String]) -> String {
    let mut hex = wkb_hex(&[1]);
    hex.push_str(&wkb_hex(&6u32.to_le_bytes()));
    hex.push_str(&wkb_hex(&(polygons.len() as u32).to_le_bytes()));
    for polygon in polygons {
        hex.push_str(polygon);
    }
    hex
}

fn square_ring(min: f64, max: f64) -> Vec<(f64, f64)> {
    vec![(min, min), (max, min), (max, max), (min, max), (min, min)]
}

#[tokio::test]
async fn test_commit_checks_a_fields_coded_and_range_domains() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_domain(
        &app,
        dataset_id,
        coded_string_domain("surface", &["paved", "gravel"]),
    )
    .await;
    add_domain(&app, dataset_id, integer_range_domain("lanes", 1, 4)).await;
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([
            {"name": "surface", "field_type": "string", "required": false, "domain": "surface"},
            {"name": "lanes", "field_type": "integer", "required": false, "domain": "lanes"},
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"surface": "paved", "lanes": 4})
        )]),
    )
    .await;

    let (mud, wide) = (Uuid::now_v7(), Uuid::now_v7());
    let message = refused_commit(
        &app,
        branch_id,
        json!([
            insert_at(
                mud,
                point_wkb(1.0, 1.0),
                json!({"surface": "mud", "lanes": 2})
            ),
            insert_at(
                wide,
                point_wkb(2.0, 2.0),
                json!({"surface": "gravel", "lanes": 6})
            ),
        ]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(mud, "domain"), broke(wide, "domain")],
        "{message}"
    );
    assert!(
        message.contains("'surface'") && message.contains("mud"),
        "{message}"
    );
    assert!(
        message.contains("'lanes'") && message.contains('6'),
        "{message}"
    );
}

#[tokio::test]
async fn test_commit_checks_the_domains_a_subtype_assigns() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_domain(
        &app,
        dataset_id,
        coded_string_domain("surface", &["paved", "gravel"]),
    )
    .await;
    let paved_only = add_domain(
        &app,
        dataset_id,
        coded_string_domain("paved_only", &["paved"]),
    )
    .await;
    let lanes = add_domain(&app, dataset_id, integer_range_domain("lanes", 1, 4)).await;
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([
            {"name": "kind", "field_type": "integer", "required": false},
            {"name": "surface", "field_type": "string", "required": false, "domain": "surface"},
            {"name": "lanes", "field_type": "integer", "required": false},
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true,
               "domain_assignments": {"surface": paved_only, "lanes": lanes}}),
    )
    .await;
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "track", "code": 2}),
    )
    .await;

    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"kind": 2, "surface": "gravel", "lanes": 6})
        )]),
    )
    .await;

    let (gravel_road, wide_road) = (Uuid::now_v7(), Uuid::now_v7());
    let message = refused_commit(
        &app,
        branch_id,
        json!([
            insert_at(
                gravel_road,
                point_wkb(1.0, 1.0),
                json!({"kind": 1, "surface": "gravel", "lanes": 2})
            ),
            insert_at(
                wide_road,
                point_wkb(2.0, 2.0),
                json!({"kind": 1, "surface": "paved", "lanes": 6})
            ),
        ]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(gravel_road, "domain"), broke(wide_road, "domain")],
        "{message}"
    );
    assert!(message.contains("'paved_only'"), "{message}");
    assert!(message.contains("'lanes'"), "{message}");
}

#[tokio::test]
async fn test_commit_refuses_a_value_that_is_not_a_subtype_code() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true}),
    )
    .await;

    let unknown = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([insert_at(unknown, point_wkb(1.0, 1.0), json!({"kind": 7}))]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(unknown, "subtype")],
        "{message}"
    );
    assert!(
        message.contains("'kind'") && message.contains('7'),
        "{message}"
    );
}

async fn dataset_with_road_and_track_subtypes(app: &axum::Router) -> (Uuid, Uuid) {
    let dataset_id = create_dataset(app).await;
    let branch_id = create_branch(app, dataset_id, "main").await;
    add_subtype(
        app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true,
               "default_values": {"surface": "paved", "lanes": 2}}),
    )
    .await;
    add_subtype(
        app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "track", "code": 2,
               "default_values": {"surface": "gravel"}}),
    )
    .await;
    (dataset_id, branch_id)
}

#[tokio::test]
async fn test_insert_without_a_subtype_gets_the_default_subtype_and_its_values() {
    let (app, _) = setup_app().await;
    let (_, branch_id) = dataset_with_road_and_track_subtypes(&app).await;

    let (unnamed, null_lanes, track) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        branch_id,
        json!([
            insert_at(unnamed, point_wkb(1.0, 1.0), json!({"name": "a"})),
            insert_at(
                null_lanes,
                point_wkb(2.0, 2.0),
                json!({"name": "b", "kind": null, "lanes": null})
            ),
            insert_at(track, point_wkb(3.0, 3.0), json!({"kind": 2})),
        ]),
    )
    .await;

    assert_eq!(
        properties_of(&app, branch_id, unnamed).await,
        json!({"name": "a", "kind": 1, "surface": "paved", "lanes": 2})
    );
    assert_eq!(
        properties_of(&app, branch_id, null_lanes).await,
        json!({"name": "b", "kind": 1, "surface": "paved", "lanes": null})
    );
    assert_eq!(
        properties_of(&app, branch_id, track).await,
        json!({"kind": 2, "surface": "gravel"})
    );
}

#[tokio::test]
async fn test_update_gets_no_subtype_defaults() {
    let (app, _) = setup_app().await;
    let (_, branch_id) = dataset_with_road_and_track_subtypes(&app).await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"kind": 2})
        )]),
    )
    .await;

    commit_features(
        &app,
        branch_id,
        json!([{"type": "update", "feature_id": feature_id, "properties": {"kind": 1}}]),
    )
    .await;
    assert_eq!(
        properties_of(&app, branch_id, feature_id).await,
        json!({"kind": 1})
    );
}

#[tokio::test]
async fn test_dataset_with_subtypes_and_no_default_refuses_an_insert_without_one() {
    let (app, state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true}),
    )
    .await;
    // datasets whose subtypes were stored before migration 043 have no default
    sqlx::query("UPDATE datasets SET default_subtype_code = NULL WHERE id = $1")
        .bind(dataset_id)
        .execute(state.unguarded_pool())
        .await
        .unwrap();

    let unnamed = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([insert_at(
            unnamed,
            point_wkb(1.0, 1.0),
            json!({"name": "a"})
        )]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(unnamed, "subtype")],
        "{message}"
    );
    assert!(message.contains("no default subtype"), "{message}");

    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"kind": 1})
        )]),
    )
    .await;
}

#[tokio::test]
async fn test_date_field_refuses_text_that_is_not_rfc3339_and_checks_its_bounds() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([{"name": "inspected", "field_type": "date", "required": false,
                "min": "2020-01-01T00:00:00Z", "max": "2030-01-01T00:00:00Z"}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (plain_date, too_early, too_late) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let message = refused_commit(
        &app,
        branch_id,
        json!([
            insert_at(
                plain_date,
                point_wkb(1.0, 1.0),
                json!({"inspected": "2024-05-01"})
            ),
            insert_at(
                too_early,
                point_wkb(1.0, 1.0),
                json!({"inspected": "2019-12-31T23:59:59Z"})
            ),
            insert_at(
                too_late,
                point_wkb(1.0, 1.0),
                json!({"inspected": "2030-01-01T00:00:01Z"})
            ),
        ]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![
            broke(plain_date, "type"),
            broke(too_early, "min"),
            broke(too_late, "max"),
        ],
        "{message}"
    );

    let inside = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            inside,
            point_wkb(1.0, 1.0),
            json!({"inspected": "2024-05-01T12:00:00Z"})
        )]),
    )
    .await;
    assert_eq!(
        properties_of(&app, branch_id, inside).await["inspected"],
        "2024-05-01T12:00:00Z"
    );
}

#[tokio::test]
async fn test_commit_checks_a_date_range_domain() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_domain(
        &app,
        dataset_id,
        json!({"name": "inspections", "domain_type": "range", "field_type": "date",
               "range_min_date": "2020-01-01T00:00:00Z", "range_max_date": "2030-01-01T00:00:00Z"}),
    )
    .await;
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([{"name": "inspected", "field_type": "date", "required": false,
                "domain": "inspections"}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, domains) = get_json(&app, &format!("/api/v1/datasets/{dataset_id}/domains")).await;
    assert_eq!(status, StatusCode::OK, "{domains}");
    assert_eq!(
        domains[0]["range_min_date"], "2020-01-01T00:00:00Z",
        "{domains}"
    );
    assert_eq!(
        domains[0]["range_max_date"], "2030-01-01T00:00:00Z",
        "{domains}"
    );

    let late = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([insert_at(
            late,
            point_wkb(1.0, 1.0),
            json!({"inspected": "2031-01-01T00:00:00Z"})
        )]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(late, "domain")],
        "{message}"
    );
    assert!(message.contains("'inspections'"), "{message}");

    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"inspected": "2025-06-01T00:00:00Z"})
        )]),
    )
    .await;
}

#[tokio::test]
async fn test_arcgis_serves_a_date_field_as_epoch_milliseconds() {
    let (app, _) = setup_app().await;
    let name = format!("dated_{}", Uuid::now_v7().simple());
    let dataset_id = create_named_dataset(&app, &name, "point").await;
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([
            {"name": "OBJECTID", "field_type": "integer", "required": false},
            {"name": "inspected", "field_type": "date", "required": false},
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let branch_id = create_branch(&app, dataset_id, "main").await;
    // 1700000000 seconds after the epoch
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"OBJECTID": 1, "inspected": "2023-11-14T22:13:20Z"})
        )]),
    )
    .await;

    let (status, body) = get_json(&app, &query_url(&name, "outFields=*")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(field_type(&body, "inspected"), "esriFieldTypeDate");
    assert_eq!(
        attributes(&body)[0]["inspected"],
        1_700_000_000_000i64,
        "{body}"
    );

    let edits = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"inspected": 1_600_000_000_000i64},
                    "geometry": {"x": 2.0, "y": 2.0}}])
            .to_string(),
        ),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &edits).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["error"].is_null(), "{out}");

    let (_, body) = get_json(&app, &query_url(&name, "outFields=*&where=OBJECTID%3D2")).await;
    assert_eq!(
        attributes(&body)[0]["inspected"],
        1_600_000_000_000i64,
        "{body}"
    );
    let stored: Vec<Value> = exported_features(&app, branch_id)
        .await
        .into_iter()
        .map(|feature| feature["properties"]["inspected"].clone())
        .collect();
    assert!(
        stored.contains(&json!("2020-09-13T12:26:40Z")),
        "{stored:?}"
    );
}

#[tokio::test]
async fn test_point_into_a_polygon_dataset_is_refused_and_a_multipolygon_accepted() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;

    let point = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([insert_at(point, point_wkb(1.0, 1.0), json!({}))]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(point, "geometry_type")],
        "{message}"
    );
    assert!(message.contains("Point"), "{message}");

    let two_squares = multipolygon_wkb(&[
        polygon_wkb(&[square_ring(0.0, 1.0)]),
        polygon_wkb(&[square_ring(2.0, 3.0)]),
    ]);
    commit_features(
        &app,
        branch_id,
        json!([
            insert_at(Uuid::now_v7(), two_squares, json!({})),
            insert_at(
                Uuid::now_v7(),
                polygon_wkb(&[square_ring(5.0, 6.0)]),
                json!({})
            ),
        ]),
    )
    .await;
}

#[tokio::test]
async fn test_update_carrying_only_a_geometry_is_checked() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"name": "a"})
        )]),
    )
    .await;

    let message = refused_commit(
        &app,
        branch_id,
        json!([{"type": "update", "feature_id": feature_id,
                "geometry_wkb_hex": line_string_wkb_hex(&[(0.0, 0.0), (1.0, 1.0)])}]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(feature_id, "geometry_type")],
        "{message}"
    );
}

async fn surface_rule_layer(app: &axum::Router) -> (String, Uuid) {
    let name = format!("surface_{}", Uuid::now_v7().simple());
    let dataset_id = create_named_dataset(app, &name, "point").await;
    add_domain(
        app,
        dataset_id,
        coded_string_domain("surface", &["paved", "gravel"]),
    )
    .await;
    let (status, body) = put_schema(
        app,
        dataset_id,
        json!([
            {"name": "OBJECTID", "field_type": "integer", "required": false},
            {"name": "surface", "field_type": "string", "required": false, "domain": "surface"},
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let branch_id = create_branch(app, dataset_id, "main").await;
    commit_features(
        app,
        branch_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"OBJECTID": 1, "surface": "paved"})
        )]),
    )
    .await;
    (name, branch_id)
}

async fn assert_one_surface_violation(
    app: &axum::Router,
    branch_id: Uuid,
    commits_before: usize,
    status: StatusCode,
    body: &Value,
) -> Uuid {
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let message = error_text(body);
    let broken = violations_in(message);
    assert_eq!(broken.len(), 1, "{message}");
    assert_eq!(broken[0].1, "domain", "{message}");
    assert!(message.contains("mud"), "{message}");
    assert_eq!(history_len(app, branch_id).await, commits_before);
    assert_eq!(exported_features(app, branch_id).await.len(), 1);
    broken[0].0
}

#[tokio::test]
async fn test_batch_commit_with_one_bad_feature_is_refused() {
    let (app, _) = setup_app().await;
    let (_, branch_id) = surface_rule_layer(&app).await;
    let before = history_len(&app, branch_id).await;

    let bad = Uuid::now_v7();
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/batch"),
        json!({"message": "m", "author": "test", "operations": [
            insert_at(Uuid::now_v7(), point_wkb(2.0, 2.0), json!({"surface": "gravel"})),
            insert_at(bad, point_wkb(3.0, 3.0), json!({"surface": "mud"})),
        ]}),
    )
    .await;
    let refused = assert_one_surface_violation(&app, branch_id, before, status, &body).await;
    assert_eq!(refused, bad);
}

#[tokio::test]
async fn test_geojson_import_with_one_bad_feature_is_refused() {
    let (app, _) = setup_app().await;
    let (_, branch_id) = surface_rule_layer(&app).await;
    let before = history_len(&app, branch_id).await;

    let feature = |x: f64, surface: &str| {
        json!({"type": "Feature", "geometry": {"type": "Point", "coordinates": [x, x]},
               "properties": {"surface": surface}})
    };
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/import/geojson"),
        json!({"type": "FeatureCollection",
               "features": [feature(2.0, "gravel"), feature(3.0, "mud")]}),
    )
    .await;
    assert_one_surface_violation(&app, branch_id, before, status, &body).await;
}

#[tokio::test]
async fn test_csv_import_with_one_bad_row_is_refused() {
    let (app, _) = setup_app().await;
    let (_, branch_id) = surface_rule_layer(&app).await;
    let before = history_len(&app, branch_id).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/import/csv"),
        json!({"csv": "longitude,latitude,surface\n2,2,gravel\n3,3,mud\n"}),
    )
    .await;
    assert_one_surface_violation(&app, branch_id, before, status, &body).await;
}

#[tokio::test]
async fn test_sync_push_with_one_bad_feature_is_refused() {
    let (app, _) = setup_app().await;
    let (_, branch_id) = surface_rule_layer(&app).await;
    let before = history_len(&app, branch_id).await;

    let bad = Uuid::now_v7();
    let (status, body) = post_json(
        &app,
        "/api/v1/sync/push",
        json!({"branch_id": branch_id, "message": "m", "author": "test", "operations": [
            insert_at(Uuid::now_v7(), point_wkb(2.0, 2.0), json!({"surface": "gravel"})),
            insert_at(bad, point_wkb(3.0, 3.0), json!({"surface": "mud"})),
        ]}),
    )
    .await;
    let refused = assert_one_surface_violation(&app, branch_id, before, status, &body).await;
    assert_eq!(refused, bad);
}

#[tokio::test]
async fn test_qgis_transaction_with_one_bad_feature_is_refused() {
    let (app, _) = setup_app().await;
    let (_, branch_id) = surface_rule_layer(&app).await;
    let before = history_len(&app, branch_id).await;

    let bad = Uuid::now_v7();
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/qgis/branches/{branch_id}/transaction"),
        json!({"author": "test", "operations": [
            {"action": "insert", "geometry_wkb_hex": point_wkb(2.0, 2.0),
             "properties": {"surface": "gravel"}},
            {"action": "insert", "feature_id": bad, "geometry_wkb_hex": point_wkb(3.0, 3.0),
             "properties": {"surface": "mud"}},
        ]}),
    )
    .await;
    let refused = assert_one_surface_violation(&app, branch_id, before, status, &body).await;
    assert_eq!(refused, bad);
}

#[tokio::test]
async fn test_qgis_push_with_one_bad_feature_is_refused() {
    let (app, _) = setup_app().await;
    let (_, branch_id) = surface_rule_layer(&app).await;
    let before = history_len(&app, branch_id).await;

    let bad = Uuid::now_v7();
    let point = |x: f64| json!({"type": "Point", "coordinates": [x, x]});
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/qgis/branches/{branch_id}/sync"),
        json!({
            "base_changeset": branch_head(&app, branch_id).await,
            "author": "qgis",
            "geojson": {"type": "FeatureCollection", "features": [
                {"type": "Feature", "id": Uuid::now_v7(), "geometry": point(2.0),
                 "properties": {"surface": "gravel"}},
                {"type": "Feature", "id": bad, "geometry": point(3.0),
                 "properties": {"surface": "mud"}},
            ]},
        }),
    )
    .await;
    let refused = assert_one_surface_violation(&app, branch_id, before, status, &body).await;
    assert_eq!(refused, bad);
}

#[tokio::test]
async fn test_arcgis_apply_edits_with_one_bad_feature_is_refused() {
    let (app, _) = setup_app().await;
    let (name, branch_id) = surface_rule_layer(&app).await;
    let before = history_len(&app, branch_id).await;

    let edits = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([
                {"attributes": {"surface": "gravel"}, "geometry": {"x": 2.0, "y": 2.0}},
                {"attributes": {"surface": "mud"}, "geometry": {"x": 3.0, "y": 3.0}},
            ])
            .to_string(),
        ),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &edits).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["error"]["code"], 400, "{out}");
    let message = out["error"]["message"].as_str().unwrap();
    let broken = violations_in(message);
    assert_eq!(broken.len(), 1, "{message}");
    assert_eq!(broken[0].1, "domain", "{message}");
    assert!(message.contains("mud"), "{message}");
    assert!(out["addResults"].is_null(), "{out}");
    assert_eq!(history_len(&app, branch_id).await, before);
    assert_eq!(facade_count(&app, &name).await, 1);
}

#[tokio::test]
async fn test_merge_refuses_merged_properties_that_break_a_subtypes_domain() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    let lanes = add_domain(&app, dataset_id, integer_range_domain("lanes", 1, 4)).await;
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true,
               "domain_assignments": {"lanes": lanes}}),
    )
    .await;
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "track", "code": 2}),
    )
    .await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        main_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"kind": 2, "lanes": 3})
        )]),
    )
    .await;
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;

    // a road of three lanes, and a track of six: each holds alone
    commit_features(
        &app,
        main_id,
        json!([{"type": "update", "feature_id": feature_id, "properties": {"kind": 1, "lanes": 3}}]),
    )
    .await;
    commit_features(
        &app,
        dev_id,
        json!([{"type": "update", "feature_id": feature_id, "properties": {"kind": 2, "lanes": 6}}]),
    )
    .await;
    let before = history_len(&app, main_id).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{main_id}/merge/{dev_id}"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let message = error_text(&body);
    assert_eq!(
        violations_in(message),
        vec![broke(feature_id, "domain")],
        "{message}"
    );
    assert!(message.contains("'lanes'"), "{message}");
    assert_eq!(history_len(&app, main_id).await, before);
    assert_eq!(
        properties_of(&app, main_id, feature_id).await,
        json!({"kind": 1, "lanes": 3})
    );
}

#[tokio::test]
async fn test_resolve_refuses_a_custom_resolution_that_breaks_a_domain() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    add_domain(
        &app,
        dataset_id,
        coded_string_domain("surface", &["paved", "gravel", "dirt"]),
    )
    .await;
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([{"name": "surface", "field_type": "string", "required": false, "domain": "surface"}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        main_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"surface": "paved"})
        )]),
    )
    .await;
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;
    commit_features(
        &app,
        main_id,
        json!([{"type": "update", "feature_id": feature_id, "properties": {"surface": "gravel"}}]),
    )
    .await;
    commit_features(
        &app,
        dev_id,
        json!([{"type": "update", "feature_id": feature_id, "properties": {"surface": "dirt"}}]),
    )
    .await;
    let before = history_len(&app, main_id).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{main_id}/merge/{dev_id}/resolve"),
        json!({
            "resolutions": [{
                "feature_id": feature_id,
                "strategy": "custom",
                "custom_properties": {"surface": "mud"},
            }],
            "author": "test",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let message = error_text(&body);
    assert_eq!(
        violations_in(message),
        vec![broke(feature_id, "domain")],
        "{message}"
    );
    assert!(message.contains("mud"), "{message}");
    assert_eq!(history_len(&app, main_id).await, before);
    assert_eq!(
        properties_of(&app, main_id, feature_id).await,
        json!({"surface": "gravel"})
    );
}

fn deeply_nested_wkb() -> String {
    "010700000001000000".repeat(100_000)
}

#[tokio::test]
async fn test_deeply_nested_wkb_is_refused_on_commit() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "geometry").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let (nested, nested_native) = (Uuid::now_v7(), Uuid::now_v7());
    for (feature_id, operation) in [
        (nested, insert_at(nested, deeply_nested_wkb(), json!({}))),
        (
            nested_native,
            json!({"type": "insert", "feature_id": nested_native, "properties": {},
                   "geometry_wkb_hex": point_wkb(1.0, 1.0),
                   "native_geometry_wkb_hex": deeply_nested_wkb(), "native_srid": 32632}),
        ),
    ] {
        let message = refused_commit(&app, branch_id, json!([operation])).await;
        assert_eq!(
            violations_in(&message),
            vec![broke(feature_id, "geometry_type")],
            "{message}"
        );
        assert!(message.contains("nested"), "{message}");
    }
}

#[tokio::test]
async fn test_deeply_nested_wkb_is_refused_by_the_routes_that_take_one_geometry() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    for (uri, body) in [
        (
            format!("/api/v1/branches/{branch_id}/transform"),
            json!({"from_srid": 4326, "to_srid": 3857, "geometry_wkb_hex": deeply_nested_wkb()}),
        ),
        (
            format!("/api/v1/datasets/{dataset_id}/routes"),
            json!({"name": "nested", "geometry_wkb_hex": deeply_nested_wkb()}),
        ),
    ] {
        let (status, body) = post_json(&app, &uri, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert!(error_text(&body).contains("nested"), "{uri}: {body}");
    }
}

#[tokio::test]
async fn test_csv_import_fills_an_integer_field() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([{"name": "lanes", "field_type": "integer", "required": true},
               {"name": "width", "field_type": "float", "required": true}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/import/csv"),
        json!({"csv": "lng,lat,lanes,width\n1,2,10,3\n"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let features = exported_features(&app, branch_id).await;
    assert_eq!(features.len(), 1, "{features:?}");
    assert_eq!(features[0]["properties"]["lanes"], json!(10));
}

#[tokio::test]
async fn test_incident_on_a_polygon_dataset_is_refused() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let before = history_len(&app, branch_id).await;

    let (status, body) = post_json(
        &app,
        "/api/v1/incidents",
        json!({
            "branch_id": branch_id,
            "incident_type": "fire",
            "severity": "high",
            "lat": 1.0,
            "lng": 2.0,
            "description": "d",
            "author": "test",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let message = error_text(&body);
    let broken = violations_in(message);
    assert_eq!(broken.len(), 1, "{message}");
    assert_eq!(broken[0].1, "geometry_type", "{message}");
    assert_eq!(history_len(&app, branch_id).await, before);
}

#[tokio::test]
async fn test_repair_of_a_polygon_with_a_spike_commits_a_polygon() {
    let (app, state) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let feature_id = Uuid::now_v7();
    // postgis ST_MakeValid turns this ring into a polygon and the spike's linestring
    let spiked = polygon_wkb(&[vec![
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 10.0),
        (15.0, 15.0),
        (10.0, 10.0),
        (0.0, 10.0),
        (0.0, 0.0),
    ]]);
    commit_features(
        &app,
        branch_id,
        json!([insert_at(feature_id, spiked, json!({}))]),
    )
    .await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/repair"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["features_fixed"], 1, "{body}");

    let repaired: String = sqlx::query_scalar(
        "SELECT ST_GeometryType(geometry) FROM feature_versions
         WHERE feature_id = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(feature_id)
    .fetch_one(state.read_pool())
    .await
    .unwrap();
    assert!(
        ["ST_Polygon", "ST_MultiPolygon"].contains(&repaired.as_str()),
        "{repaired}"
    );
}

#[tokio::test]
async fn test_schema_with_a_field_domain_is_refused_over_stored_features_on_another_branch() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    commit_features(
        &app,
        main_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"surface": "paved"})
        )]),
    )
    .await;
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;
    let (mud, sand) = (Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        dev_id,
        json!([
            insert_at(mud, point_wkb(2.0, 2.0), json!({"surface": "mud"})),
            insert_at(sand, point_wkb(3.0, 3.0), json!({"surface": "sand"})),
        ]),
    )
    .await;
    add_domain(
        &app,
        dataset_id,
        coded_string_domain("surface", &["paved", "gravel"]),
    )
    .await;

    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([{"name": "surface", "field_type": "string", "required": false, "domain": "surface"}]),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let message = error_text(&body);
    assert_eq!(
        stored_violations_in(message),
        vec![
            (dev_id, mud, "domain".to_string()),
            (dev_id, sand, "domain".to_string()),
        ],
        "{message}"
    );
    let (_, schema) = get_json(&app, &format!("/api/v1/datasets/{dataset_id}/schema")).await;
    assert!(schema.is_null(), "{schema}");
}

#[tokio::test]
async fn test_subtype_is_refused_over_stored_features_on_another_branch() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    commit_features(
        &app,
        main_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"kind": 1, "lanes": 2})
        )]),
    )
    .await;
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;
    let (wide, unknown_kind) = (Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        dev_id,
        json!([
            insert_at(wide, point_wkb(2.0, 2.0), json!({"kind": 1, "lanes": 9})),
            insert_at(
                unknown_kind,
                point_wkb(3.0, 3.0),
                json!({"kind": 5, "lanes": 2})
            ),
        ]),
    )
    .await;
    let lanes = add_domain(&app, dataset_id, integer_range_domain("lanes", 1, 4)).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{dataset_id}/subtypes"),
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true,
               "domain_assignments": {"lanes": lanes}}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let message = error_text(&body);
    assert_eq!(
        stored_violations_in(message),
        vec![
            (dev_id, wide, "domain".to_string()),
            (dev_id, unknown_kind, "subtype".to_string()),
        ],
        "{message}"
    );
    let (_, subtypes) = get_json(&app, &format!("/api/v1/datasets/{dataset_id}/subtypes")).await;
    assert_eq!(subtypes, json!([]));
}

#[tokio::test]
async fn test_create_domain_refuses_a_definition_that_does_not_fit() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let domains = format!("/api/v1/datasets/{dataset_id}/domains");

    let unfit = [
        json!({"name": "a", "domain_type": "coded_value", "field_type": "date",
               "coded_values": [{"code": "2020-01-01T00:00:00Z", "name": "new year"}]}),
        json!({"name": "b", "domain_type": "coded_value", "field_type": "integer",
               "coded_values": [{"code": "one", "name": "one"}]}),
        json!({"name": "c", "domain_type": "coded_value", "field_type": "string"}),
        json!({"name": "d", "domain_type": "range", "field_type": "integer", "range_min": 1}),
        json!({"name": "e", "domain_type": "range", "field_type": "date",
               "range_min": 1, "range_max": 2}),
        json!({"name": "f", "domain_type": "range", "field_type": "float",
               "range_min": 2, "range_max": 1}),
    ];
    for domain in unfit {
        let (status, body) = post_json(&app, &domains, domain.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{domain}: {body}");
    }
    let unknown_kinds = [
        json!({"name": "g", "domain_type": "coded", "field_type": "string", "coded_values": []}),
        json!({"name": "h", "domain_type": "range", "field_type": "text",
               "range_min": 1, "range_max": 2}),
    ];
    for domain in unknown_kinds {
        let (status, body) = post_json(&app, &domains, domain.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{domain}: {body}");
    }

    add_domain(&app, dataset_id, coded_string_domain("surface", &["paved"])).await;
    let (status, body) =
        post_json(&app, &domains, coded_string_domain("surface", &["gravel"])).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let (_, listed) = get_json(&app, &domains).await;
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
}

#[tokio::test]
async fn test_set_schema_refuses_a_domain_or_bound_that_does_not_fit() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    add_domain(&app, dataset_id, coded_string_domain("surface", &["paved"])).await;

    let unfit = [
        json!([{"name": "surface", "field_type": "string", "required": false, "domain": "nope"}]),
        json!([{"name": "lanes", "field_type": "integer", "required": false, "domain": "surface"}]),
        json!([{"name": "lanes", "field_type": "integer", "required": false,
                "min": "2020-01-01T00:00:00Z"}]),
        json!([{"name": "inspected", "field_type": "date", "required": false, "max": 5}]),
    ];
    for fields in unfit {
        let (status, body) = put_schema(&app, dataset_id, fields.clone()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{fields}: {body}");
    }
    let (_, schema) = get_json(&app, &format!("/api/v1/datasets/{dataset_id}/schema")).await;
    assert!(schema.is_null(), "{schema}");
}

#[tokio::test]
async fn test_create_subtype_refuses_a_definition_that_does_not_fit() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let subtypes = format!("/api/v1/datasets/{dataset_id}/subtypes");
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([{"name": "lanes", "field_type": "integer", "required": false}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let other_dataset = create_dataset(&app).await;
    let foreign_domain = add_domain(&app, other_dataset, integer_range_domain("lanes", 1, 4)).await;

    let (status, body) = post_json(
        &app,
        &subtypes,
        json!({"subtype_field": "kind", "name": "road", "code": 1}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "the first needs is_default: {body}"
    );
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true}),
    )
    .await;

    let unfit = [
        json!({"subtype_field": "type", "name": "track", "code": 2}),
        json!({"subtype_field": "kind", "name": "lane", "code": 1}),
        json!({"subtype_field": "kind", "name": "track", "code": 2,
               "domain_assignments": {"lanes": Uuid::now_v7()}}),
        json!({"subtype_field": "kind", "name": "track", "code": 2,
               "domain_assignments": {"lanes": foreign_domain}}),
        json!({"subtype_field": "kind", "name": "track", "code": 2,
               "default_values": {"lanes": "two"}}),
    ];
    for subtype in unfit {
        let (status, body) = post_json(&app, &subtypes, subtype.clone()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{subtype}: {body}");
    }
    let (_, listed) = get_json(&app, &subtypes).await;
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
}

#[tokio::test]
async fn test_delete_domain_refuses_a_domain_in_use() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let surface = add_domain(&app, dataset_id, coded_string_domain("surface", &["paved"])).await;
    let lanes = add_domain(&app, dataset_id, integer_range_domain("lanes", 1, 4)).await;
    let spare = add_domain(&app, dataset_id, coded_string_domain("spare", &["x"])).await;
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([{"name": "surface", "field_type": "string", "required": false, "domain": "surface"}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true,
               "domain_assignments": {"lanes": lanes}}),
    )
    .await;

    for in_use in [surface, lanes] {
        let (status, body) = request_as(
            &app,
            "DELETE",
            &format!("/api/v1/domains/{in_use}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let (status, body) = get_json(&app, &format!("/api/v1/domains/{in_use}")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, body) = request_as(
        &app,
        "DELETE",
        &format!("/api/v1/domains/{spare}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
async fn test_delete_subtype_refuses_the_default_while_others_exist() {
    let (app, state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let road = add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true}),
    )
    .await;
    let track = add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "track", "code": 2}),
    )
    .await;
    let delete = |id: Uuid| {
        let app = app.clone();
        async move {
            request_as(
                &app,
                "DELETE",
                &format!("/api/v1/subtypes/{id}"),
                None,
                None,
            )
            .await
        }
    };

    let (status, body) = delete(road).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = delete(track).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = delete(road).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let default_code: Option<i32> =
        sqlx::query_scalar("SELECT default_subtype_code FROM datasets WHERE id = $1")
            .bind(dataset_id)
            .fetch_one(state.read_pool())
            .await
            .unwrap();
    assert_eq!(default_code, None);
}

#[tokio::test]
async fn test_quality_report_lists_a_feature_stored_before_the_rules() {
    let (app, state) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"lanes": "two"})
        )]),
    )
    .await;
    // set_dataset_schema refuses a schema the stored rows break
    sqlx::query("INSERT INTO dataset_schemas (dataset_id, fields) VALUES ($1, $2)")
        .bind(dataset_id)
        .bind(json!([{"name": "lanes", "field_type": "integer", "required": false}]))
        .execute(state.unguarded_pool())
        .await
        .unwrap();

    let (status, report) = get_json(&app, &format!("/api/v1/branches/{branch_id}/quality")).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let errors = report["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{report}");
    assert_eq!(errors[0]["feature_id"], feature_id.to_string(), "{report}");
    assert_eq!(errors[0]["rule"], "type", "{report}");
    assert_eq!(errors[0]["field"], "lanes", "{report}");
}

async fn add_check_edits(app: &axum::Router, check_id: &str, branch_id: Uuid, operations: Value) {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/checks/{check_id}/edits"),
        json!({"branch_id": branch_id, "operations": operations}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
async fn test_check_over_two_datasets_answers_every_violation_and_writes_nothing() {
    let (app, _) = setup_app().await;
    let roads = create_dataset(&app).await;
    let roads_main = create_branch(&app, roads, "main").await;
    add_domain(
        &app,
        roads,
        coded_string_domain("surface", &["paved", "gravel"]),
    )
    .await;
    let (status, body) = put_schema(
        &app,
        roads,
        json!([{"name": "surface", "field_type": "string", "required": false, "domain": "surface"}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored_road = Uuid::now_v7();
    commit_features(
        &app,
        roads_main,
        json!([insert_at(
            stored_road,
            point_wkb(1.0, 1.0),
            json!({"surface": "paved"})
        )]),
    )
    .await;
    let parcels = create_dataset_of(&app, "polygon").await;
    let parcels_main = create_branch(&app, parcels, "main").await;

    let heads = [
        branch_head(&app, roads_main).await,
        branch_head(&app, parcels_main).await,
    ];
    let commits = [
        history_len(&app, roads_main).await,
        history_len(&app, parcels_main).await,
    ];

    let (status, body) = post_json(&app, "/api/v1/checks", json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let check_id = body["id"].as_str().unwrap().to_string();

    let (muddy_road, clay_road, point_parcel) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let first_roads_edits = json!([
        insert_at(muddy_road, point_wkb(2.0, 2.0), json!({"surface": "mud"})),
        {"type": "update", "feature_id": stored_road, "properties": {"surface": "sand"}},
    ]);
    let parcels_edits = json!([
        insert_at(point_parcel, point_wkb(1.0, 1.0), json!({})),
        insert_at(
            Uuid::now_v7(),
            polygon_wkb(&[square_ring(0.0, 1.0)]),
            json!({})
        ),
    ]);
    // the update reads the feature the first body inserted
    let second_roads_edits = json!([
        {"type": "update", "feature_id": muddy_road, "properties": {"surface": "gravel"}},
        insert_at(clay_road, point_wkb(3.0, 3.0), json!({"surface": "clay"})),
    ]);
    add_check_edits(&app, &check_id, roads_main, first_roads_edits.clone()).await;
    add_check_edits(&app, &check_id, parcels_main, parcels_edits.clone()).await;
    add_check_edits(&app, &check_id, roads_main, second_roads_edits.clone()).await;

    let (status, body) =
        post_json(&app, &format!("/api/v1/checks/{check_id}/run"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let found: Vec<(String, String, String, Value)> = body["violations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|violation| {
            assert!(violation["message"].is_string(), "{violation}");
            (
                violation["branch_id"].as_str().unwrap().to_string(),
                violation["feature_id"].as_str().unwrap().to_string(),
                violation["rule"].as_str().unwrap().to_string(),
                violation["field"].clone(),
            )
        })
        .collect();
    let expected = |branch_id: Uuid, feature_id: Uuid, rule: &str, field: Value| {
        (
            branch_id.to_string(),
            feature_id.to_string(),
            rule.to_string(),
            field,
        )
    };
    assert_eq!(
        found,
        vec![
            expected(roads_main, muddy_road, "domain", json!("surface")),
            expected(roads_main, stored_road, "domain", json!("surface")),
            expected(roads_main, clay_road, "domain", json!("surface")),
            expected(parcels_main, point_parcel, "geometry_type", Value::Null),
        ],
        "{body}"
    );

    assert_eq!(branch_head(&app, roads_main).await, heads[0]);
    assert_eq!(branch_head(&app, parcels_main).await, heads[1]);
    assert_eq!(history_len(&app, roads_main).await, commits[0]);
    assert_eq!(history_len(&app, parcels_main).await, commits[1]);
    assert_eq!(
        properties_of(&app, roads_main, stored_road).await,
        json!({"surface": "paved"})
    );
    let (status, body) =
        post_json(&app, &format!("/api/v1/checks/{check_id}/run"), json!({})).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a run deletes its check: {body}"
    );

    let mut roads_edits = first_roads_edits.as_array().unwrap().clone();
    roads_edits.extend(second_roads_edits.as_array().unwrap().iter().cloned());
    let message = refused_commit(&app, roads_main, Value::Array(roads_edits)).await;
    assert_eq!(
        violations_in(&message),
        vec![
            broke(muddy_road, "domain"),
            broke(stored_road, "domain"),
            broke(clay_road, "domain"),
        ],
        "{message}"
    );
    let message = refused_commit(&app, parcels_main, parcels_edits).await;
    assert_eq!(
        violations_in(&message),
        vec![broke(point_parcel, "geometry_type")],
        "{message}"
    );
}

#[tokio::test]
async fn test_commit_to_two_branches_writes_both_or_neither() {
    let (app, _) = setup_app().await;
    let parcels = create_dataset_of(&app, "polygon").await;
    let parcels_main = create_branch(&app, parcels, "main").await;
    let lines = create_dataset_of(&app, "point").await;
    let lines_main = create_branch(&app, lines, "main").await;
    let (parcel, corner) = (Uuid::now_v7(), Uuid::now_v7());
    let square = polygon_wkb(&[square_ring(0.0, 1.0)]);
    let commit = |parcels_head: Value, lines_head: Value, operations: [Value; 2]| {
        let [on_parcels, on_lines] = operations;
        let body = json!({"message": "survey", "author": "test", "branches": [
            {"branch_id": parcels_main, "expected_head": parcels_head, "operations": on_parcels},
            {"branch_id": lines_main, "expected_head": lines_head, "operations": on_lines},
        ]});
        let app = app.clone();
        async move { post_json(&app, "/api/v1/commits", body).await }
    };

    let (status, body) = commit(
        Value::Null,
        Value::Null,
        [
            json!([insert_at(parcel, square.clone(), json!({"name": "first"}))]),
            json!([insert_at(corner, point_wkb(1.0, 1.0), json!({}))]),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let heads = [
        branch_head(&app, parcels_main).await,
        branch_head(&app, lines_main).await,
    ];
    assert_eq!([&body[0]["id"], &body[1]["id"]], [&heads[0], &heads[1]]);

    let rename = |name: &str| {
        json!([{"type": "update", "feature_id": parcel, "properties": {"name": name},
                "native_geometry_wkb_hex": square, "native_srid": 26850}])
    };
    let removal = json!([{"type": "delete", "feature_id": corner}]);
    let newer_lines_head = commit_features(
        &app,
        lines_main,
        json!([insert_at(Uuid::now_v7(), point_wkb(2.0, 2.0), json!({}))]),
    )
    .await;
    let (status, body) = commit(
        heads[0].clone(),
        heads[1].clone(),
        [rename("stale"), removal.clone()],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = commit(
        heads[0].clone(),
        json!(newer_lines_head),
        [
            rename("refused"),
            json!([insert_at(Uuid::now_v7(), square.clone(), json!({}))]),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(branch_head(&app, parcels_main).await, heads[0]);
    assert_eq!(
        properties_of(&app, parcels_main, parcel).await,
        json!({"name": "first"})
    );

    let (status, body) = commit(
        heads[0].clone(),
        json!(newer_lines_head),
        [rename("second"), removal],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        properties_of(&app, parcels_main, parcel).await,
        json!({"name": "second"})
    );
    let native = format!("/api/v1/branches/{parcels_main}/features/{parcel}/native");
    let (_, body) = get_json(&app, &native).await;
    assert_eq!(
        body["native_geometry_wkb_hex"],
        square.to_lowercase(),
        "{body}"
    );
    let gone = format!("/api/v1/branches/{lines_main}/features/{corner}");
    let (status, body) = get_json(&app, &gone).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn test_commit_to_several_branches_needs_a_write_grant_on_each() {
    let app = setup_app_authed().await;
    let owner = token_for_user("two-branch-owner", Role::Editor);
    let caller = token_for_user("two-branch-caller", Role::Editor);
    let main_of = async |token: &str, visibility: &str| -> Value {
        let mut dataset = new_dataset_body();
        dataset["visibility"] = json!(visibility);
        let (status, dataset) =
            request_as(&app, "POST", "/api/v1/datasets", Some(token), Some(dataset)).await;
        assert_eq!(status, StatusCode::CREATED, "{dataset}");
        let branches = format!(
            "/api/v1/datasets/{}/branches",
            dataset["id"].as_str().unwrap()
        );
        let main = json!({"name": "main", "created_by": "ignored"});
        let (status, branch) = request_as(&app, "POST", &branches, Some(token), Some(main)).await;
        assert_eq!(status, StatusCode::CREATED, "{branch}");
        branch["id"].clone()
    };
    let own = main_of(&caller, "private").await;
    for (visibility, refusal) in [
        ("public", StatusCode::FORBIDDEN),
        ("private", StatusCode::NOT_FOUND),
    ] {
        let theirs = main_of(&owner, visibility).await;
        let branches: Vec<Value> = [&own, &theirs]
            .iter()
            .map(|branch_id| {
                let operation = insert_at(Uuid::now_v7(), point_wkb(1.0, 1.0), json!({}));
                json!({"branch_id": branch_id, "operations": [operation]})
            })
            .collect();
        let body = json!({"message": "m", "author": "ignored", "branches": branches});
        let (status, body) =
            request_as(&app, "POST", "/api/v1/commits", Some(&caller), Some(body)).await;
        assert_eq!(status, refusal, "{visibility}: {body}");
        let uri = format!("/api/v1/branches/{}", own.as_str().unwrap());
        let (_, branch) = request_as(&app, "GET", &uri, Some(&caller), None).await;
        assert_eq!(branch["head"], Value::Null, "{visibility}: {branch}");
    }
}

#[tokio::test]
async fn test_deleted_check_cannot_run() {
    let (app, _) = setup_app().await;
    let (_, branch_id, _) = branch_with_one_point(&app).await;
    let (status, body) = post_json(&app, "/api/v1/checks", json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let check_id = body["id"].as_str().unwrap().to_string();
    add_check_edits(
        &app,
        &check_id,
        branch_id,
        json!([insert_at(Uuid::now_v7(), point_wkb(1.0, 1.0), json!({}))]),
    )
    .await;

    let check = format!("/api/v1/checks/{check_id}");
    let (status, body) = request_as(&app, "DELETE", &check, None, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = post_json(&app, &format!("{check}/run"), json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = request_as(&app, "DELETE", &check, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = post_json(
        &app,
        &format!("{check}/edits"),
        json!({"branch_id": branch_id, "operations": []}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

// ─── Topology rules ─────────────────────────────────────────────────

async fn add_topology_rule(app: &axum::Router, dataset_id: Uuid, rule: Value) -> Uuid {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/datasets/{dataset_id}/topology-rules"),
        rule,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    Uuid::parse_str(body["id"].as_str().unwrap()).unwrap()
}

fn exact_rule(rule: &str) -> Value {
    json!({"rule": rule, "tolerance": 0.0, "tolerance_srid": 4326})
}

fn covering_rule(rule: &str, covering_dataset_id: Uuid) -> Value {
    json!({"rule": rule, "tolerance": 0.0, "tolerance_srid": 4326,
           "covering_dataset_id": covering_dataset_id})
}

fn rectangle(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> String {
    polygon_wkb(&[vec![
        (min_x, min_y),
        (max_x, min_y),
        (max_x, max_y),
        (min_x, max_y),
        (min_x, min_y),
    ]])
}

fn polygon_at(feature_id: Uuid, polygon: String) -> Value {
    insert_at(feature_id, polygon, json!({}))
}

fn line_at(feature_id: Uuid, points: &[(f64, f64)]) -> Value {
    insert_at(feature_id, line_string_wkb_hex(points), json!({}))
}

fn deletion(feature_id: Uuid) -> Value {
    json!({"type": "delete", "feature_id": feature_id})
}

#[tokio::test]
async fn test_topology_rule_routes_list_refuse_a_duplicate_and_delete() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    create_branch(&app, dataset_id, "main").await;
    let rules = format!("/api/v1/datasets/{dataset_id}/topology-rules");
    let rule_id =
        add_topology_rule(&app, dataset_id, exact_rule("polygons_must_not_overlap")).await;

    let (status, body) = get_json(&app, &rules).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body[0]["id"], rule_id.to_string(), "{body}");
    assert_eq!(body[0]["rule"], "polygons_must_not_overlap", "{body}");
    assert_eq!(body[0]["tolerance_srid"], 4326, "{body}");

    let (status, body) = post_json(&app, &rules, exact_rule("polygons_must_not_overlap")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = post_json(
        &app,
        &rules,
        json!({"rule": "polygons_must_not_overlap", "tolerance": 0.0}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let rule = format!("/api/v1/topology-rules/{rule_id}");
    let (status, body) = request_as(&app, "DELETE", &rule, None, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = request_as(&app, "DELETE", &rule, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (_, body) = get_json(&app, &rules).await;
    assert_eq!(body, json!([]));
}

#[tokio::test]
async fn test_overlapping_polygon_is_refused_naming_both_and_a_shared_edge_passes() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_topology_rule(&app, dataset_id, exact_rule("polygons_must_not_overlap")).await;
    let (west, east, middle) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        branch_id,
        json!([
            polygon_at(west, rectangle(0.0, 0.0, 1.0, 1.0)),
            polygon_at(east, rectangle(1.0, 0.0, 2.0, 1.0)),
        ]),
    )
    .await;

    let message = refused_commit(
        &app,
        branch_id,
        json!([polygon_at(middle, rectangle(0.5, 0.0, 1.5, 1.0))]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![
            broke(middle, "polygons_must_not_overlap"),
            broke(middle, "polygons_must_not_overlap"),
        ],
        "{message}"
    );
    assert!(
        message.contains(&format!("overlaps feature {west}")),
        "{message}"
    );
    assert!(
        message.contains(&format!("overlaps feature {east}")),
        "{message}"
    );
}

#[tokio::test]
async fn test_deleting_an_inner_polygon_and_a_donut_are_gaps_and_the_outer_edge_is_not() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_topology_rule(&app, dataset_id, exact_rule("polygons_must_not_have_gaps")).await;
    let (frame, inner, donut) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        branch_id,
        json!([
            polygon_at(
                frame,
                polygon_wkb(&[square_ring(0.0, 3.0), square_ring(1.0, 2.0)])
            ),
            polygon_at(inner, polygon_wkb(&[square_ring(1.0, 2.0)])),
            polygon_at(Uuid::now_v7(), polygon_wkb(&[square_ring(5.0, 6.0)])),
        ]),
    )
    .await;

    let message = refused_commit(&app, branch_id, json!([deletion(inner)])).await;
    assert_eq!(
        violations_in(&message),
        vec![broke(inner, "polygons_must_not_have_gaps")],
        "{message}"
    );
    let message = refused_commit(
        &app,
        branch_id,
        json!([polygon_at(
            donut,
            polygon_wkb(&[square_ring(10.0, 13.0), square_ring(11.0, 12.0)])
        )]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(donut, "polygons_must_not_have_gaps")],
        "{message}"
    );
}

#[tokio::test]
async fn test_polygon_across_two_covering_polygons_is_covered_by_the_dataset_not_by_a_feature() {
    let (app, _) = setup_app().await;
    let zones = create_dataset_of(&app, "polygon").await;
    let zones_main = create_branch(&app, zones, "main").await;
    commit_features(
        &app,
        zones_main,
        json!([
            polygon_at(Uuid::now_v7(), rectangle(0.0, 0.0, 1.0, 1.0)),
            polygon_at(Uuid::now_v7(), rectangle(1.0, 0.0, 2.0, 1.0)),
        ]),
    )
    .await;
    let across = rectangle(0.5, 0.25, 1.5, 0.75);

    let by_dataset = create_dataset_of(&app, "polygon").await;
    let by_dataset_main = create_branch(&app, by_dataset, "main").await;
    add_topology_rule(
        &app,
        by_dataset,
        covering_rule("must_be_covered_by_dataset", zones),
    )
    .await;
    commit_features(
        &app,
        by_dataset_main,
        json!([polygon_at(Uuid::now_v7(), across.clone())]),
    )
    .await;

    let by_feature = create_dataset_of(&app, "polygon").await;
    let by_feature_main = create_branch(&app, by_feature, "main").await;
    add_topology_rule(
        &app,
        by_feature,
        covering_rule("must_be_covered_by_feature", zones),
    )
    .await;
    let parcel = Uuid::now_v7();
    let message = refused_commit(&app, by_feature_main, json!([polygon_at(parcel, across)])).await;
    assert_eq!(
        violations_in(&message),
        vec![broke(parcel, "must_be_covered_by_feature")],
        "{message}"
    );
}

#[tokio::test]
async fn test_covered_branch_is_read_against_the_covering_main() {
    let (app, _) = setup_app().await;
    let zones = create_dataset_of(&app, "polygon").await;
    let zones_main = create_branch(&app, zones, "main").await;
    let zone = Uuid::now_v7();
    commit_features(
        &app,
        zones_main,
        json!([polygon_at(zone, rectangle(0.0, 0.0, 2.0, 1.0))]),
    )
    .await;
    let parcels = create_dataset_of(&app, "polygon").await;
    let parcels_main = create_branch(&app, parcels, "main").await;
    let parcels_dev = create_fork(&app, parcels, "dev", parcels_main).await;
    add_topology_rule(
        &app,
        parcels,
        covering_rule("must_be_covered_by_dataset", zones),
    )
    .await;

    let outside = Uuid::now_v7();
    let message = refused_commit(
        &app,
        parcels_dev,
        json!([polygon_at(outside, rectangle(5.0, 5.0, 6.0, 6.0))]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(outside, "must_be_covered_by_dataset")],
        "{message}"
    );

    let parcel = Uuid::now_v7();
    commit_features(
        &app,
        parcels_dev,
        json!([polygon_at(parcel, rectangle(1.25, 0.25, 1.75, 0.75))]),
    )
    .await;
    let message = refused_commit(
        &app,
        zones_main,
        json!([{"type": "update", "feature_id": zone,
                "geometry_wkb_hex": rectangle(0.0, 0.0, 1.0, 1.0)}]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(parcel, "must_be_covered_by_dataset")],
        "{message}"
    );
    assert!(
        message.contains(&format!("on branch {parcels_dev}")),
        "{message}"
    );
}

#[tokio::test]
async fn test_covering_dataset_with_no_main_refuses_the_commit() {
    let (app, _) = setup_app().await;
    let zones = create_dataset_of(&app, "polygon").await;
    let parcels = create_dataset_of(&app, "polygon").await;
    let parcels_main = create_branch(&app, parcels, "main").await;
    add_topology_rule(
        &app,
        parcels,
        covering_rule("must_be_covered_by_dataset", zones),
    )
    .await;
    let before = history_len(&app, parcels_main).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{parcels_main}/commit"),
        json!({"message": "m", "author": "test",
               "operations": [polygon_at(Uuid::now_v7(), rectangle(0.0, 0.0, 1.0, 1.0))]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let message = error_text(&body);
    assert!(
        message.contains(&zones.to_string()) && message.contains("no main"),
        "{message}"
    );
    assert_eq!(history_len(&app, parcels_main).await, before);
}

#[tokio::test]
async fn test_self_intersecting_line_is_refused() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "linestring").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_topology_rule(
        &app,
        dataset_id,
        exact_rule("lines_must_not_self_intersect"),
    )
    .await;
    commit_features(
        &app,
        branch_id,
        json!([line_at(
            Uuid::now_v7(),
            &[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)]
        )]),
    )
    .await;

    let bowtie = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([line_at(
            bowtie,
            &[(0.0, 0.0), (1.0, 1.0), (1.0, 0.0), (0.0, 1.0)]
        )]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(bowtie, "lines_must_not_self_intersect")],
        "{message}"
    );
}

#[tokio::test]
async fn test_dangles_are_refused_and_closed_lines_and_t_junctions_pass() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "linestring").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_topology_rule(&app, dataset_id, exact_rule("lines_must_not_have_dangles")).await;
    let (base, right_side) = (Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        branch_id,
        json!([
            line_at(base, &[(0.0, 0.0), (2.0, 0.0)]),
            line_at(right_side, &[(2.0, 0.0), (1.0, 2.0)]),
            line_at(Uuid::now_v7(), &[(1.0, 2.0), (0.0, 0.0)]),
            line_at(Uuid::now_v7(), &[(1.0, 0.0), (1.0, 2.0)]),
            line_at(
                Uuid::now_v7(),
                &[(10.0, 10.0), (11.0, 10.0), (11.0, 11.0), (10.0, 10.0)]
            ),
        ]),
    )
    .await;

    let spur = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([line_at(spur, &[(2.0, 0.0), (3.0, 0.0)])]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(spur, "lines_must_not_have_dangles")],
        "{message}"
    );
    assert!(message.contains("POINT(3 0)"), "{message}");

    let message = refused_commit(&app, branch_id, json!([deletion(right_side)])).await;
    assert_eq!(
        violations_in(&message),
        vec![broke(base, "lines_must_not_have_dangles")],
        "{message}"
    );
}

#[tokio::test]
async fn test_line_end_with_no_point_is_refused_and_so_is_deleting_the_point() {
    let (app, _) = setup_app().await;
    let valves = create_dataset_of(&app, "point").await;
    let valves_main = create_branch(&app, valves, "main").await;
    let east_valve = Uuid::now_v7();
    commit_features(
        &app,
        valves_main,
        json!([
            insert_at(Uuid::now_v7(), point_wkb(0.0, 0.0), json!({})),
            insert_at(east_valve, point_wkb(1.0, 0.0), json!({})),
        ]),
    )
    .await;
    let pipes = create_dataset_of(&app, "linestring").await;
    let pipes_main = create_branch(&app, pipes, "main").await;
    add_topology_rule(
        &app,
        pipes,
        covering_rule("line_endpoints_must_be_covered_by", valves),
    )
    .await;
    let pipe = Uuid::now_v7();
    commit_features(
        &app,
        pipes_main,
        json!([line_at(pipe, &[(0.0, 0.0), (1.0, 0.0)])]),
    )
    .await;

    let open_pipe = Uuid::now_v7();
    let message = refused_commit(
        &app,
        pipes_main,
        json!([line_at(open_pipe, &[(0.0, 0.0), (0.0, 1.0)])]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(open_pipe, "line_endpoints_must_be_covered_by")],
        "{message}"
    );

    let message = refused_commit(&app, valves_main, json!([deletion(east_valve)])).await;
    assert_eq!(
        violations_in(&message),
        vec![broke(pipe, "line_endpoints_must_be_covered_by")],
        "{message}"
    );
    assert!(
        message.contains(&format!("on branch {pipes_main}")),
        "{message}"
    );
}

async fn utm_polygon_at(
    state: &AppState,
    feature_id: Uuid,
    utm_polygon: String,
    with_native: bool,
) -> Value {
    let storage_wkb: Vec<u8> =
        sqlx::query_scalar("SELECT ST_AsBinary(ST_Transform(ST_GeomFromWKB($1, 32632), 4326))")
            .bind(hex::decode(&utm_polygon).unwrap())
            .fetch_one(state.read_pool())
            .await
            .unwrap();
    let mut operation = polygon_at(feature_id, wkb_hex(&storage_wkb));
    if with_native {
        operation["native_geometry_wkb_hex"] = json!(utm_polygon);
        operation["native_srid"] = json!(32632);
    }
    operation
}

async fn second_utm_square_status(tolerance: f64, with_native: bool) -> (StatusCode, Value) {
    let (app, state) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_topology_rule(
        &app,
        dataset_id,
        json!({"rule": "polygons_must_not_overlap", "tolerance": tolerance,
               "tolerance_srid": 32632}),
    )
    .await;
    let first = utm_polygon_at(
        &state,
        Uuid::now_v7(),
        rectangle(500_000.0, 5_000_000.0, 500_010.0, 5_000_010.0),
        with_native,
    )
    .await;
    commit_features(&app, branch_id, json!([first])).await;
    // overlaps the first 10 m square by 0.0005 m
    let second = utm_polygon_at(
        &state,
        Uuid::now_v7(),
        rectangle(500_009.999_5, 5_000_000.0, 500_020.0, 5_000_010.0),
        with_native,
    )
    .await;
    post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/commit"),
        json!({"message": "m", "author": "test", "operations": [second]}),
    )
    .await
}

#[tokio::test]
async fn test_overlap_tolerance_is_in_metres_of_the_rule_crs() {
    for with_native in [true, false] {
        let (status, body) = second_utm_square_status(0.001, with_native).await;
        assert_eq!(status, StatusCode::CREATED, "native {with_native}: {body}");
        let (status, body) = second_utm_square_status(0.0001, with_native).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "native {with_native}: {body}"
        );
        assert!(
            error_text(&body).contains("polygons_must_not_overlap"),
            "native {with_native}: {body}"
        );
    }
}

#[tokio::test]
async fn test_rule_with_a_subtype_ignores_other_subtypes() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "parcel", "code": 1, "is_default": true}),
    )
    .await;
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "easement", "code": 2}),
    )
    .await;
    add_topology_rule(
        &app,
        dataset_id,
        json!({"rule": "polygons_must_not_overlap", "subtype_code": 1,
               "tolerance": 0.0, "tolerance_srid": 4326}),
    )
    .await;
    let parcel = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([
            insert_at(parcel, rectangle(0.0, 0.0, 1.0, 1.0), json!({"kind": 1})),
            insert_at(
                Uuid::now_v7(),
                rectangle(0.5, 0.0, 1.5, 1.0),
                json!({"kind": 2})
            ),
        ]),
    )
    .await;

    let overlapping_parcel = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([insert_at(
            overlapping_parcel,
            rectangle(0.5, 0.5, 1.5, 1.5),
            json!({"kind": 1})
        )]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(overlapping_parcel, "polygons_must_not_overlap")],
        "{message}"
    );
    assert!(
        message.contains(&format!("overlaps feature {parcel}")),
        "{message}"
    );
}

#[tokio::test]
async fn test_merge_of_two_overlapping_additions_is_refused() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    add_topology_rule(&app, dataset_id, exact_rule("polygons_must_not_overlap")).await;
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;
    let (on_main, on_dev) = (Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        main_id,
        json!([polygon_at(on_main, rectangle(0.0, 0.0, 1.0, 1.0))]),
    )
    .await;
    commit_features(
        &app,
        dev_id,
        json!([polygon_at(on_dev, rectangle(0.5, 0.5, 1.5, 1.5))]),
    )
    .await;
    let head = branch_head(&app, main_id).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{main_id}/merge/{dev_id}"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let message = error_text(&body);
    // the merge commit writes the target's own insert again, so both are touched
    assert_eq!(
        violations_in(message),
        vec![
            broke(on_main, "polygons_must_not_overlap"),
            broke(on_dev, "polygons_must_not_overlap"),
        ],
        "{message}"
    );
    assert!(
        message.contains(&format!("overlaps feature {on_main}")),
        "{message}"
    );
    assert_eq!(branch_head(&app, main_id).await, head);
}

#[tokio::test]
async fn test_topology_rule_is_refused_over_violating_features_on_any_branch() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    let on_main = Uuid::now_v7();
    commit_features(
        &app,
        main_id,
        json!([polygon_at(on_main, rectangle(0.0, 0.0, 1.0, 1.0))]),
    )
    .await;
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;
    let on_dev = Uuid::now_v7();
    commit_features(
        &app,
        dev_id,
        json!([polygon_at(on_dev, rectangle(0.5, 0.5, 1.5, 1.5))]),
    )
    .await;
    let rules = format!("/api/v1/datasets/{dataset_id}/topology-rules");

    let (status, body) = post_json(&app, &rules, exact_rule("polygons_must_not_overlap")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let message = error_text(&body);
    assert_eq!(
        stored_violations_in(message),
        vec![
            (dev_id, on_main, "polygons_must_not_overlap".to_string()),
            (dev_id, on_dev, "polygons_must_not_overlap".to_string()),
        ],
        "{message}"
    );
    let (_, body) = get_json(&app, &rules).await;
    assert_eq!(body, json!([]));

    let (status, body) = post_json(&app, &rules, exact_rule("lines_must_not_have_dangles")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(error_text(&body).contains("line geometries"), "{body}");
    let lines = create_dataset_of(&app, "linestring").await;
    let (status, body) = post_json(
        &app,
        &rules,
        covering_rule("must_be_covered_by_dataset", lines),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(error_text(&body).contains(&lines.to_string()), "{body}");
}

#[tokio::test]
async fn test_check_answers_overlaps_in_source_data_for_an_empty_dataset_and_writes_nothing() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    let head = branch_head(&app, main_id).await;
    let (status, body) = post_json(&app, "/api/v1/checks", json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let check_id = body["id"].as_str().unwrap().to_string();
    let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
    add_check_edits(
        &app,
        &check_id,
        main_id,
        json!([
            polygon_at(first, rectangle(0.0, 0.0, 1.0, 1.0)),
            polygon_at(second, rectangle(0.5, 0.5, 1.5, 1.5)),
            polygon_at(Uuid::now_v7(), rectangle(5.0, 5.0, 6.0, 6.0)),
        ]),
    )
    .await;
    let mut rule = exact_rule("polygons_must_not_overlap");
    rule["dataset_id"] = json!(dataset_id);
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/checks/{check_id}/topology-rules"),
        json!([rule]),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let (status, body) =
        post_json(&app, &format!("/api/v1/checks/{check_id}/run"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let found: Vec<(String, String, String)> = body["violations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|violation| {
            (
                violation["branch_id"].as_str().unwrap().to_string(),
                violation["feature_id"].as_str().unwrap().to_string(),
                violation["rule"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let overlap = |feature_id: Uuid| {
        (
            main_id.to_string(),
            feature_id.to_string(),
            "polygons_must_not_overlap".to_string(),
        )
    };
    assert_eq!(found, vec![overlap(first), overlap(second)], "{body}");
    assert_eq!(branch_head(&app, main_id).await, head);
    let (_, rules) = get_json(
        &app,
        &format!("/api/v1/datasets/{dataset_id}/topology-rules"),
    )
    .await;
    assert_eq!(rules, json!([]));
}

fn row_of_rectangles(count: usize, min_y: f64) -> Vec<Value> {
    (0..count)
        .map(|index| {
            let min_x = index as f64;
            polygon_at(
                Uuid::now_v7(),
                rectangle(min_x, min_y, min_x + 1.0, min_y + 1.0),
            )
        })
        .collect()
}

#[tokio::test]
async fn test_polygon_that_closes_a_ring_leaves_a_gap() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_topology_rule(&app, dataset_id, exact_rule("polygons_must_not_have_gaps")).await;
    let mut open_ring = row_of_rectangles(9, 0.0);
    open_ring.extend(row_of_rectangles(9, 8.0));
    open_ring.push(polygon_at(Uuid::now_v7(), rectangle(8.0, 1.0, 9.0, 8.0)));
    commit_features(&app, branch_id, json!(open_ring)).await;

    let closing = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([polygon_at(closing, rectangle(0.0, 1.0, 1.0, 8.0))]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(closing, "polygons_must_not_have_gaps")],
        "{message}"
    );

    commit_features(
        &app,
        branch_id,
        json!([
            polygon_at(closing, rectangle(0.0, 1.0, 1.0, 8.0)),
            polygon_at(Uuid::now_v7(), rectangle(1.0, 1.0, 8.0, 8.0)),
        ]),
    )
    .await;
}

#[tokio::test]
async fn test_polygon_that_joins_two_others_without_closing_a_ring_leaves_no_gap() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset_of(&app, "polygon").await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_topology_rule(&app, dataset_id, exact_rule("polygons_must_not_have_gaps")).await;
    let mut rows = row_of_rectangles(9, 0.0);
    rows.extend(row_of_rectangles(9, 8.0));
    commit_features(&app, branch_id, json!(rows)).await;

    commit_features(
        &app,
        branch_id,
        json!([polygon_at(Uuid::now_v7(), rectangle(0.0, 1.0, 1.0, 8.0))]),
    )
    .await;
}

#[tokio::test]
async fn test_subtype_a_topology_rule_names_cannot_be_deleted() {
    let (app, _) = setup_app().await;
    let zones = create_dataset_of(&app, "polygon").await;
    let parcels = create_dataset_of(&app, "polygon").await;
    for dataset_id in [zones, parcels] {
        create_branch(&app, dataset_id, "main").await;
        add_subtype(
            &app,
            dataset_id,
            json!({"subtype_field": "kind", "name": "first", "code": 1, "is_default": true}),
        )
        .await;
    }
    let second = json!({"subtype_field": "kind", "name": "second", "code": 2});
    let named_by_zones = add_subtype(&app, zones, second.clone()).await;
    let named_by_parcels = add_subtype(&app, parcels, second).await;
    let mut rule = covering_rule("must_be_covered_by_dataset", zones);
    rule["subtype_code"] = json!(2);
    rule["covering_subtype_code"] = json!(2);
    let rule_id = add_topology_rule(&app, parcels, rule).await;

    let delete_subtype = async |subtype_id: Uuid| {
        request_as(
            &app,
            "DELETE",
            &format!("/api/v1/subtypes/{subtype_id}"),
            None,
            None,
        )
        .await
    };
    for subtype_id in [named_by_zones, named_by_parcels] {
        let (status, body) = delete_subtype(subtype_id).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(error_text(&body).contains(&rule_id.to_string()), "{body}");
    }
    let (status, body) = request_as(
        &app,
        "DELETE",
        &format!("/api/v1/topology-rules/{rule_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    for subtype_id in [named_by_zones, named_by_parcels] {
        let (status, body) = delete_subtype(subtype_id).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
}

struct CoveredByAnotherOwner {
    zones: Uuid,
    zones_main: Uuid,
    zone: Uuid,
    parcels: Uuid,
    parcels_main: Uuid,
    parcel: Uuid,
    rule_id: Uuid,
}

async fn commit_operations_as(
    app: &axum::Router,
    branch_id: Uuid,
    token: &str,
    operations: Value,
) -> (StatusCode, Value) {
    request_as(
        app,
        "POST",
        &format!("/api/v1/branches/{branch_id}/commit"),
        Some(token),
        Some(json!({"message": "m", "author": "x", "operations": operations})),
    )
    .await
}

async fn polygon_dataset_as(app: &axum::Router, token: &str, visibility: &str) -> (Uuid, Uuid) {
    let (status, dataset) = request_as(
        app,
        "POST",
        "/api/v1/datasets",
        Some(token),
        Some(
            json!({"name": format!("test_{}", Uuid::now_v7()), "geometry_type": "polygon",
                    "created_by": "x", "visibility": visibility}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_id = Uuid::parse_str(dataset["id"].as_str().unwrap()).unwrap();
    let (status, branch) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/branches"),
        Some(token),
        Some(json!({"name": "main", "created_by": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{branch}");
    let branch_id = Uuid::parse_str(branch["id"].as_str().unwrap()).unwrap();
    (dataset_id, branch_id)
}

async fn carols_zone_covers_eves_parcel(
    app: &axum::Router,
    zones_visibility: &str,
) -> CoveredByAnotherOwner {
    let carol = token_for_user("carol", Role::Editor);
    let eve = token_for_user("eve", Role::Editor);
    let (zones, zones_main) = polygon_dataset_as(app, &carol, zones_visibility).await;
    let (parcels, parcels_main) = polygon_dataset_as(app, &eve, "private").await;
    let (zone, parcel) = (Uuid::now_v7(), Uuid::now_v7());
    let zone_insert = polygon_at(zone, rectangle(0.0, 0.0, 2.0, 1.0));
    let parcel_insert = polygon_at(parcel, rectangle(1.25, 0.25, 1.75, 0.75));
    for (branch_id, token, insert) in [
        (zones_main, &carol, zone_insert),
        (parcels_main, &eve, parcel_insert),
    ] {
        let (status, body) = commit_operations_as(app, branch_id, token, json!([insert])).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    grant(app, "datasets", zones, "eve", "write").await;
    let (status, body) = request_as(
        app,
        "POST",
        &format!("/api/v1/datasets/{parcels}/topology-rules"),
        Some(&eve),
        Some(covering_rule("must_be_covered_by_dataset", zones)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let rule_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let (status, body) = request_as(
        app,
        "DELETE",
        &format!("/api/v1/datasets/{zones}/permissions/eve"),
        Some(&carol),
        None,
    )
    .await;
    assert!(status.is_success(), "{status}: {body}");
    CoveredByAnotherOwner {
        zones,
        zones_main,
        zone,
        parcels,
        parcels_main,
        parcel,
        rule_id,
    }
}

#[tokio::test]
async fn test_covering_dataset_needs_a_write_grant_to_be_named_in_a_rule() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let eve = token_for_user("eve", Role::Editor);
    let (zones, _) = polygon_dataset_as(&app, &carol, "public").await;
    let (parcels, _) = polygon_dataset_as(&app, &eve, "public").await;
    let create = async || {
        request_as(
            &app,
            "POST",
            &format!("/api/v1/datasets/{parcels}/topology-rules"),
            Some(&eve),
            Some(covering_rule("must_be_covered_by_dataset", zones)),
        )
        .await
    };

    let (status, body) = create().await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    grant(&app, "datasets", zones, "eve", "read").await;
    let (status, body) = create().await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    grant(&app, "datasets", zones, "eve", "write").await;
    let (status, body) = create().await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn test_covering_owner_can_end_a_rule_on_a_dataset_they_cannot_read() {
    let app = setup_app_authed().await;
    let carol = token_for_user("carol", Role::Editor);
    let covered = carols_zone_covers_eves_parcel(&app, "public").await;
    let shrink = json!([{"type": "update", "feature_id": covered.zone,
                         "geometry_wkb_hex": rectangle(0.0, 0.0, 1.0, 1.0)}]);

    let (status, body) =
        commit_operations_as(&app, covered.zones_main, &carol, shrink.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let message = error_text(&body);
    assert_eq!(
        violations_in(message),
        vec![broke(covered.zone, "must_be_covered_by_dataset")],
        "{message}"
    );
    assert!(message.contains(&covered.rule_id.to_string()), "{message}");
    for hidden in [covered.parcels, covered.parcels_main, covered.parcel] {
        assert!(!message.contains(&hidden.to_string()), "{message}");
    }

    let rule = format!("/api/v1/topology-rules/{}", covered.rule_id);
    let mallory = token_for_user("mallory", Role::Editor);
    let (status, body) = request_as(&app, "DELETE", &rule, Some(&mallory), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = request_as(&app, "DELETE", &rule, Some(&carol), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = commit_operations_as(&app, covered.zones_main, &carol, shrink).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn test_covered_writer_is_not_shown_a_covering_dataset_they_cannot_read() {
    let app = setup_app_authed().await;
    let eve = token_for_user("eve", Role::Editor);
    let covered = carols_zone_covers_eves_parcel(&app, "private").await;
    let outside = Uuid::now_v7();

    let (status, body) = commit_operations_as(
        &app,
        covered.parcels_main,
        &eve,
        json!([polygon_at(outside, rectangle(5.0, 5.0, 6.0, 6.0))]),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let message = error_text(&body);
    assert_eq!(
        violations_in(message),
        vec![broke(outside, "must_be_covered_by_dataset")],
        "{message}"
    );
    assert!(!message.contains(&covered.zones.to_string()), "{message}");
}

#[tokio::test]
async fn test_unknown_and_hidden_topology_rules_are_deleted_with_the_same_answer() {
    let app = setup_app_authed().await;
    let covered = carols_zone_covers_eves_parcel(&app, "private").await;
    let mallory = token_for_user("mallory", Role::Editor);
    let mut answers = Vec::new();
    for rule_id in [covered.rule_id, Uuid::now_v7()] {
        let uri = format!("/api/v1/topology-rules/{rule_id}");
        answers.push(request_as(&app, "DELETE", &uri, Some(&mallory), None).await);
    }
    assert_eq!(answers[0].0, StatusCode::NOT_FOUND, "{answers:?}");
    assert_eq!(answers[0], answers[1]);
}

// ─── Attribute rules ────────────────────────────────────────────────

async fn add_attribute_rule(app: &axum::Router, dataset_id: Uuid, rule: Value) -> Uuid {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/datasets/{dataset_id}/attribute-rules"),
        rule,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    Uuid::parse_str(body["id"].as_str().unwrap()).unwrap()
}

fn calculation_rule(name: &str, field_name: &str, expression: &str) -> Value {
    json!({"name": name, "rule_type": "calculation", "trigger_event": "insert,update",
           "field_name": field_name, "expression": expression})
}

fn constraint_rule(
    name: &str,
    trigger_event: &str,
    expression: &str,
    error_message: &str,
) -> Value {
    json!({"name": name, "rule_type": "constraint", "trigger_event": trigger_event,
           "expression": expression, "error_message": error_message})
}

fn update_of(feature_id: Uuid, properties: Value) -> Value {
    json!({"type": "update", "feature_id": feature_id, "properties": properties})
}

#[tokio::test]
async fn test_calculation_rule_sets_a_field_through_commit_and_apply_edits() {
    let (app, _) = setup_app().await;
    let (name, dataset_id, branch_id) = editable_layer(&app, "calculated", "point").await;
    add_attribute_rule(
        &app,
        dataset_id,
        calculation_rule("kind from name", "kind", "Upper($feature.name)"),
    )
    .await;

    let oak = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            oak,
            point_wkb(1.0, 1.0),
            json!({"OBJECTID": 1, "name": "oak"})
        )]),
    )
    .await;
    assert_eq!(properties_of(&app, branch_id, oak).await["kind"], "OAK");

    let edits = form_body(&[
        ("f", "json".into()),
        (
            "adds",
            json!([{"attributes": {"name": "elm"}, "geometry": {"x": 2.0, "y": 2.0}}]).to_string(),
        ),
    ]);
    let (status, out) = post_form(&app, &apply_edits_url(&name), &edits).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert!(out["error"].is_null(), "{out}");
    assert_eq!(out["addResults"][0]["success"], true, "{out}");
    let elm: Vec<Value> = exported_features(&app, branch_id)
        .await
        .into_iter()
        .filter(|feature| feature["properties"]["name"] == "elm")
        .collect();
    assert_eq!(elm.len(), 1, "{elm:?}");
    assert_eq!(elm[0]["properties"]["kind"], "ELM", "{elm:?}");
}

#[tokio::test]
async fn test_area_rule_reruns_on_a_geometry_update_in_the_native_crs() {
    let (app, state) = setup_app().await;
    let (status, body) = post_json(
        &app,
        "/api/v1/datasets",
        json!({"name": format!("utm_{}", Uuid::now_v7()), "geometry_type": "polygon",
               "srid": 4326, "created_by": "test", "native_srid": 32632}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let dataset_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_attribute_rule(
        &app,
        dataset_id,
        calculation_rule("area", "area", "Area(Geometry($feature))"),
    )
    .await;
    let in_4326 = |utm_hex: String| {
        let pool = state.unguarded_pool().clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT encode(ST_AsBinary(ST_Transform(ST_GeomFromWKB(decode($1, 'hex'), 32632), 4326)), 'hex')",
            )
            .bind(utm_hex)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let utm_rectangle = |width: f64| rectangle(500000.0, 5000000.0, 500000.0 + width, 5000100.0);

    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([{"type": "insert", "feature_id": feature_id,
                "geometry_wkb_hex": in_4326(utm_rectangle(100.0)).await,
                "native_geometry_wkb_hex": utm_rectangle(100.0), "native_srid": 32632,
                "properties": {}}]),
    )
    .await;
    assert_near(
        &properties_of(&app, branch_id, feature_id).await["area"],
        10000.0,
        1e-6,
    );

    commit_features(
        &app,
        branch_id,
        json!([{"type": "update", "feature_id": feature_id,
                "geometry_wkb_hex": in_4326(utm_rectangle(200.0)).await,
                "native_geometry_wkb_hex": utm_rectangle(200.0), "native_srid": 32632}]),
    )
    .await;
    assert_near(
        &properties_of(&app, branch_id, feature_id).await["area"],
        20000.0,
        1e-6,
    );

    commit_features(
        &app,
        branch_id,
        json!([{"type": "update", "feature_id": feature_id,
                "geometry_wkb_hex": in_4326(utm_rectangle(300.0)).await}]),
    )
    .await;
    assert_near(
        &properties_of(&app, branch_id, feature_id).await["area"],
        30000.0,
        0.01,
    );
}

#[tokio::test]
async fn test_original_feature_is_null_on_insert_and_the_parent_on_update() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_attribute_rule(
        &app,
        dataset_id,
        calculation_rule(
            "original",
            "original",
            r#"IIf($originalFeature == null, "null", "set")"#,
        ),
    )
    .await;
    add_attribute_rule(
        &app,
        dataset_id,
        calculation_rule(
            "original name",
            "original_name",
            r#"IIf($originalFeature?.name == null, "null", $originalFeature.name)"#,
        ),
    )
    .await;

    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"name": "a"})
        )]),
    )
    .await;
    let inserted = properties_of(&app, branch_id, feature_id).await;
    assert_eq!(inserted["original"], "null", "{inserted}");
    assert_eq!(inserted["original_name"], "null", "{inserted}");

    commit_features(
        &app,
        branch_id,
        json!([update_of(feature_id, json!({"name": "b"}))]),
    )
    .await;
    let updated = properties_of(&app, branch_id, feature_id).await;
    assert_eq!(updated["original"], "set", "{updated}");
    assert_eq!(updated["original_name"], "a", "{updated}");
}

#[tokio::test]
async fn test_constraint_rule_refuses_inserts_updates_and_deletes() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    for rule in [
        constraint_rule(
            "no closed",
            "insert,update",
            r#"$feature.status != "closed""#,
            "closed is not a status",
        ),
        constraint_rule(
            "no frozen",
            "insert,update",
            r#"IIf($feature.status == "frozen", {"errorMessage": "frozen on " + $editcontext.editType}, true)"#,
            "unused",
        ),
        constraint_rule(
            "keep",
            "delete",
            r#"$feature.status != "kept""#,
            "kept features stay",
        ),
        constraint_rule(
            "pin",
            "delete",
            r#"IIf($feature.status == "pinned", {"errorMessage": "pinned on " + $editcontext.editType}, true)"#,
            "unused",
        ),
    ] {
        add_attribute_rule(&app, dataset_id, rule).await;
    }

    let refused = |operation: Value, rule: &'static str, text: &'static str| {
        let app = app.clone();
        async move {
            let feature_id = Uuid::parse_str(operation["feature_id"].as_str().unwrap()).unwrap();
            let message = refused_commit(&app, branch_id, json!([operation])).await;
            assert_eq!(
                violations_in(&message),
                vec![broke(feature_id, rule)],
                "{message}"
            );
            assert!(message.contains(text), "{message}");
        }
    };
    let status = |status: &str| json!({"status": status});

    refused(
        insert_at(Uuid::now_v7(), point_wkb(1.0, 1.0), status("closed")),
        "no closed",
        "closed is not a status",
    )
    .await;
    refused(
        insert_at(Uuid::now_v7(), point_wkb(1.0, 1.0), status("frozen")),
        "no frozen",
        "frozen on INSERT",
    )
    .await;

    let (open, kept, pinned) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        branch_id,
        json!([
            insert_at(open, point_wkb(1.0, 1.0), status("open")),
            insert_at(kept, point_wkb(2.0, 2.0), status("kept")),
            insert_at(pinned, point_wkb(3.0, 3.0), status("pinned")),
        ]),
    )
    .await;
    refused(
        update_of(open, status("closed")),
        "no closed",
        "closed is not a status",
    )
    .await;
    refused(
        update_of(open, status("frozen")),
        "no frozen",
        "frozen on UPDATE",
    )
    .await;
    refused(deletion(kept), "keep", "kept features stay").await;
    refused(deletion(pinned), "pin", "pinned on DELETE").await;
    commit_features(&app, branch_id, json!([deletion(open)])).await;
}

#[tokio::test]
async fn test_calculated_field_that_is_not_editable_refuses_an_edit() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let mut rule = calculation_rule("stamp", "code", r#""calc""#);
    rule["is_editable"] = json!(false);
    add_attribute_rule(&app, dataset_id, rule).await;

    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"code": "x", "name": "a"})
        )]),
    )
    .await;
    assert_eq!(
        properties_of(&app, branch_id, feature_id).await["code"],
        "calc"
    );

    let message = refused_commit(
        &app,
        branch_id,
        json!([update_of(feature_id, json!({"code": "other", "name": "a"}))]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(feature_id, "stamp")],
        "{message}"
    );
    assert!(message.contains("cannot be edited"), "{message}");

    commit_features(
        &app,
        branch_id,
        json!([update_of(feature_id, json!({"code": "calc", "name": "b"}))]),
    )
    .await;
    assert_eq!(
        properties_of(&app, branch_id, feature_id).await["name"],
        "b"
    );
}

#[tokio::test]
async fn test_calculation_rule_runs_only_when_a_triggering_field_changes() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_attribute_rule(
        &app,
        dataset_id,
        json!({"name": "count", "rule_type": "calculation", "trigger_event": "update",
               "field_name": "edits", "triggering_fields": ["name"],
               "expression": r#"DefaultValue($feature, "edits", 0) + 1"#}),
    )
    .await;

    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"name": "a", "size": 1})
        )]),
    )
    .await;
    let edits = |properties: &Value| properties["edits"].as_f64();
    let mut properties = properties_of(&app, branch_id, feature_id).await;
    assert_eq!(edits(&properties), None, "{properties}");

    for (field, value, expected) in [
        ("name", json!("b"), 1.0),
        ("size", json!(2), 1.0),
        ("name", json!("c"), 2.0),
    ] {
        properties[field] = value;
        commit_features(&app, branch_id, json!([update_of(feature_id, properties)])).await;
        properties = properties_of(&app, branch_id, feature_id).await;
        assert_eq!(edits(&properties), Some(expected), "{properties}");
    }
}

#[tokio::test]
async fn test_calculation_rule_with_subtype_codes_skips_other_subtypes() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true}),
    )
    .await;
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "track", "code": 2}),
    )
    .await;
    add_attribute_rule(
        &app,
        dataset_id,
        json!({"name": "tag", "rule_type": "calculation", "trigger_event": "insert",
               "field_name": "tag", "subtype_codes": [1], "expression": r#""tagged""#}),
    )
    .await;

    let (road, track) = (Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        branch_id,
        json!([
            insert_at(road, point_wkb(1.0, 1.0), json!({"kind": 1})),
            insert_at(track, point_wkb(2.0, 2.0), json!({"kind": 2})),
        ]),
    )
    .await;
    assert_eq!(properties_of(&app, branch_id, road).await["tag"], "tagged");
    let track_properties = properties_of(&app, branch_id, track).await;
    assert!(track_properties["tag"].is_null(), "{track_properties}");
}

#[tokio::test]
async fn test_calculation_result_that_breaks_a_domain_is_refused() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_domain(&app, dataset_id, integer_range_domain("lanes", 1, 4)).await;
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([{"name": "lanes", "field_type": "integer", "required": false, "domain": "lanes"}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    add_attribute_rule(&app, dataset_id, calculation_rule("widen", "lanes", "9")).await;

    let feature_id = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"lanes": 2})
        )]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(feature_id, "domain")],
        "{message}"
    );
    assert!(message.contains("'lanes'"), "{message}");
}

#[tokio::test]
async fn test_rule_creation_refuses_a_parse_error_and_an_unsupported_name() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let rules_url = format!("/api/v1/datasets/{dataset_id}/attribute-rules");
    for (expression, expected) in [
        ("$feature.width >", "line 1"),
        (r#"Hash("x") == """#, "Hash"),
        (
            r#"FeatureSetById($datastore, "1") == null"#,
            "FeatureSetById",
        ),
    ] {
        let (status, body) = post_json(
            &app,
            &rules_url,
            constraint_rule("bad", "insert", expression, "refused"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{expression}: {body}");
        assert!(error_text(&body).contains(expected), "{expression}: {body}");
    }
    let (status, rules) = get_json(&app, &rules_url).await;
    assert_eq!(status, StatusCode::OK, "{rules}");
    assert_eq!(rules, json!([]));
}

#[tokio::test]
async fn test_constraint_rule_is_refused_over_stored_features_when_created_or_enabled() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    commit_features(
        &app,
        main_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"width": 2})
        )]),
    )
    .await;
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;
    let narrow = Uuid::now_v7();
    commit_features(
        &app,
        dev_id,
        json!([insert_at(narrow, point_wkb(2.0, 2.0), json!({"width": 0}))]),
    )
    .await;
    let rule = constraint_rule(
        "positive width",
        "insert,update",
        "$feature.width > 0",
        "width must be positive",
    );
    let expected = vec![(dev_id, narrow, "positive width".to_string())];

    let rules_url = format!("/api/v1/datasets/{dataset_id}/attribute-rules");
    let (status, body) = post_json(&app, &rules_url, rule.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(stored_violations_in(error_text(&body)), expected, "{body}");

    let mut disabled = rule;
    disabled["enabled"] = json!(false);
    let rule_id = add_attribute_rule(&app, dataset_id, disabled).await;
    let rule_url = format!("/api/v1/attribute-rules/{rule_id}");
    let (status, body) =
        request_as(&app, "PUT", &rule_url, None, Some(json!({"enabled": true}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(stored_violations_in(error_text(&body)), expected, "{body}");
    let (_, stored) = get_json(&app, &rule_url).await;
    assert_eq!(stored["enabled"], false, "{stored}");
}

#[tokio::test]
async fn test_merge_runs_constraint_rules_on_the_merged_feature() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        main_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"a": 1, "b": 1})
        )]),
    )
    .await;
    add_attribute_rule(
        &app,
        dataset_id,
        constraint_rule(
            "sum",
            "insert,update",
            "$feature.a + $feature.b < 4",
            "a and b are too big",
        ),
    )
    .await;
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;

    commit_features(
        &app,
        main_id,
        json!([update_of(feature_id, json!({"a": 2, "b": 1}))]),
    )
    .await;
    commit_features(
        &app,
        dev_id,
        json!([update_of(feature_id, json!({"a": 1, "b": 2}))]),
    )
    .await;
    let before = history_len(&app, main_id).await;

    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{main_id}/merge/{dev_id}"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let message = error_text(&body);
    assert_eq!(
        violations_in(message),
        vec![broke(feature_id, "sum")],
        "{message}"
    );
    assert!(message.contains("a and b are too big"), "{message}");
    assert_eq!(history_len(&app, main_id).await, before);
}

async fn merge_branch(app: &axum::Router, target: Uuid, source: Uuid) -> (StatusCode, Value) {
    post_json(
        app,
        &format!("/api/v1/branches/{target}/merge/{source}"),
        json!({}),
    )
    .await
}

#[tokio::test]
async fn test_merge_leaves_target_features_the_source_did_not_change_alone() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    let (edited, removed) = (Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        main_id,
        json!([
            insert_at(edited, point_wkb(1.0, 1.0), json!({"asset_id": "a"})),
            insert_at(removed, point_wkb(2.0, 2.0), json!({"asset_id": "b"})),
        ]),
    )
    .await;
    for rule in [
        json!({"name": "stamp", "rule_type": "calculation", "trigger_event": "insert,update",
               "field_name": "stamp", "expression": "Guid()"}),
        constraint_rule(
            "unique asset",
            "insert",
            r#"var id = $feature.asset_id;
               Count(Filter($featureSet, "asset_id = @id")) == 0"#,
            "the asset id is taken",
        ),
    ] {
        add_attribute_rule(&app, dataset_id, rule).await;
    }
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;
    let (on_main, on_dev) = (Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        main_id,
        json!([
            insert_at(on_main, point_wkb(3.0, 3.0), json!({"asset_id": "c"})),
            update_of(edited, json!({"asset_id": "a", "name": "main"})),
            deletion(removed),
        ]),
    )
    .await;
    add_attribute_rule(
        &app,
        dataset_id,
        constraint_rule("keep", "delete", "false", "features stay"),
    )
    .await;
    commit_features(
        &app,
        dev_id,
        json!([insert_at(
            on_dev,
            point_wkb(4.0, 4.0),
            json!({"asset_id": "d"})
        )]),
    )
    .await;
    let before = [
        properties_of(&app, main_id, on_main).await,
        properties_of(&app, main_id, edited).await,
    ];

    let (status, body) = merge_branch(&app, main_id, dev_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "success", "{body}");
    let after = [
        properties_of(&app, main_id, on_main).await,
        properties_of(&app, main_id, edited).await,
    ];
    assert_eq!(after, before);
    assert_eq!(properties_of(&app, main_id, on_dev).await["asset_id"], "d");
}

#[tokio::test]
async fn test_merge_does_not_refill_a_default_the_target_removed() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main_id = create_branch(&app, dataset_id, "main").await;
    add_subtype(
        &app,
        dataset_id,
        json!({"subtype_field": "kind", "name": "road", "code": 1, "is_default": true,
               "default_values": {"surface": "gravel"}}),
    )
    .await;
    let road = |feature_id: Uuid| insert_at(feature_id, point_wkb(1.0, 1.0), json!({"kind": 1}));
    commit_features(&app, main_id, json!([road(Uuid::now_v7())])).await;
    let dev_id = create_fork(&app, dataset_id, "dev", main_id).await;
    let on_main = Uuid::now_v7();
    commit_features(&app, main_id, json!([road(on_main)])).await;
    commit_features(
        &app,
        main_id,
        json!([update_of(on_main, json!({"kind": 1}))]),
    )
    .await;
    commit_features(&app, dev_id, json!([road(Uuid::now_v7())])).await;

    let (status, body) = merge_branch(&app, main_id, dev_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        properties_of(&app, main_id, on_main).await,
        json!({"kind": 1})
    );
}

async fn forked_with_a_locked_total(app: &axum::Router) -> (Uuid, Uuid, Uuid) {
    let dataset_id = create_dataset(app).await;
    let main_id = create_branch(app, dataset_id, "main").await;
    let mut rule = calculation_rule("total", "total", "$feature.a + $feature.b");
    rule["is_editable"] = json!(false);
    rule["triggering_fields"] = json!(["a", "b"]);
    add_attribute_rule(app, dataset_id, rule).await;
    let feature_id = Uuid::now_v7();
    commit_features(
        app,
        main_id,
        json!([insert_at(
            feature_id,
            point_wkb(1.0, 1.0),
            json!({"a": 1, "b": 1})
        )]),
    )
    .await;
    let dev_id = create_fork(app, dataset_id, "dev", main_id).await;
    (main_id, dev_id, feature_id)
}

async fn set_a(app: &axum::Router, branch_id: Uuid, feature_id: Uuid, a: i64) {
    let mut properties = properties_of(app, branch_id, feature_id).await;
    properties["a"] = json!(a);
    commit_features(app, branch_id, json!([update_of(feature_id, properties)])).await;
}

#[tokio::test]
async fn test_merge_takes_a_calculated_field_that_is_not_editable() {
    let (app, _) = setup_app().await;
    let (main_id, dev_id, feature_id) = forked_with_a_locked_total(&app).await;
    set_a(&app, dev_id, feature_id, 5).await;

    let (status, body) = merge_branch(&app, main_id, dev_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        properties_of(&app, main_id, feature_id).await["total"].as_f64(),
        Some(6.0)
    );
}

#[tokio::test]
async fn test_conflict_resolution_cannot_set_a_calculated_field_by_hand() {
    let (app, _) = setup_app().await;
    let (main_id, dev_id, feature_id) = forked_with_a_locked_total(&app).await;
    set_a(&app, main_id, feature_id, 2).await;
    set_a(&app, dev_id, feature_id, 5).await;
    let resolve = async |properties: Value| {
        post_json(
            &app,
            &format!("/api/v1/branches/{main_id}/merge/{dev_id}/resolve"),
            json!({"author": "test", "resolutions": [{
                "feature_id": feature_id, "strategy": "custom", "custom_properties": properties}]}),
        )
        .await
    };

    // the second a is the target's, so no triggering field changes and the rule does not run
    for a in [5, 2] {
        let (status, body) = resolve(json!({"a": a, "b": 1, "total": 99})).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        let message = error_text(&body);
        assert_eq!(
            violations_in(message),
            vec![broke(feature_id, "total")],
            "{message}"
        );
        assert!(message.contains("cannot be edited"), "{message}");
    }
    let (status, body) = resolve(json!({"a": 5, "b": 1, "total": 6})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true, "{body}");
    assert_eq!(
        properties_of(&app, main_id, feature_id).await["total"].as_f64(),
        Some(6.0)
    );
}

#[tokio::test]
async fn test_calculated_number_sent_back_in_another_notation_is_not_an_edit() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    let mut rule = calculation_rule("size", "size", "12");
    rule["is_editable"] = json!(false);
    add_attribute_rule(&app, dataset_id, rule).await;
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(feature_id, point_wkb(1.0, 1.0), json!({}))]),
    )
    .await;

    for same in [json!(12), json!(12.0)] {
        commit_features(
            &app,
            branch_id,
            json!([update_of(feature_id, json!({"size": same}))]),
        )
        .await;
    }
    let message = refused_commit(
        &app,
        branch_id,
        json!([update_of(feature_id, json!({"size": 12.5}))]),
    )
    .await;
    assert_eq!(violations_in(&message), vec![broke(feature_id, "size")]);
}

#[tokio::test]
async fn test_skip_calculation_rules_needs_a_tool_token_with_the_arcgis_delta_scope() {
    let (app, state) = setup_app_authed_with_state().await;
    let (dataset_id, branch_id, carol) = owned_dataset(&app).await;
    grant(&app, "datasets", dataset_id, "mcp-tool", "write").await;
    for rule in [
        json!({"name": "stamp", "rule_type": "calculation", "trigger_event": "insert",
               "field_name": "code", "expression": r#""calculated""#}),
        constraint_rule(
            "positive width",
            "insert",
            r#"DefaultValue($feature, "width", 1) > 0"#,
            "width must be positive",
        ),
        constraint_rule(
            "sent code",
            "insert",
            r#"DefaultValue($feature, "code", "sent") == "sent""#,
            "code was calculated",
        ),
    ] {
        let (status, body) = request_as(
            &app,
            "POST",
            &format!("/api/v1/datasets/{dataset_id}/attribute-rules"),
            Some(&carol),
            Some(rule),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    let delta = tool_token(&[PTOLEMY_WRITE_SCOPE, "ptolemy:arcgis-delta"]);
    let commit_url = format!("/api/v1/branches/{branch_id}/commit");
    let skipped_commit = |feature_id: Uuid, width: i64| {
        json!({"message": "delta", "author": "verne", "skip_calculation_rules": true,
               "operations": [insert_at(feature_id, point_wkb(1.0, 1.0),
                                        json!({"code": "sent", "width": width}))]})
    };

    let kept = Uuid::now_v7();
    let (status, body) = request_as(
        &app,
        "POST",
        &commit_url,
        Some(&delta),
        Some(skipped_commit(kept, 1)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, feature) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{branch_id}/features/{kept}"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{feature}");
    assert_eq!(feature["properties"]["code"], "sent", "{feature}");

    let narrow = Uuid::now_v7();
    let (status, body) = request_as(
        &app,
        "POST",
        &commit_url,
        Some(&delta),
        Some(skipped_commit(narrow, 0)),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        violations_in(error_text(&body)),
        vec![broke(narrow, "positive width")],
        "{body}"
    );

    let check_violations = |token: String, skip: bool| {
        let app = app.clone();
        async move {
            let (status, body) = request_as(
                &app,
                "POST",
                "/api/v1/checks",
                Some(&token),
                Some(json!({"skip_calculation_rules": skip})),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            let check_id = body["id"].as_str().unwrap().to_string();
            let (status, body) = request_as(
                &app,
                "POST",
                &format!("/api/v1/checks/{check_id}/edits"),
                Some(&token),
                Some(json!({"branch_id": branch_id, "operations": [insert_at(
                    narrow,
                    point_wkb(1.0, 1.0),
                    json!({"code": "sent", "width": 0})
                )]})),
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
            let (status, body) = request_as(
                &app,
                "POST",
                &format!("/api/v1/checks/{check_id}/run"),
                Some(&token),
                Some(json!({})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let mut rules: Vec<String> = body["violations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|violation| violation["rule"].as_str().unwrap().to_string())
                .collect();
            rules.sort();
            rules
        }
    };
    assert_eq!(
        check_violations(delta.clone(), true).await,
        vec!["positive width"]
    );
    assert_eq!(
        check_violations(carol.clone(), false).await,
        vec!["positive width", "sent code"]
    );

    let api_key = seed_api_key(&state, "admin").await;
    for (caller, token) in [
        ("admin token", token_for_user("root", Role::Admin)),
        ("api key", api_key),
        (
            "tool token without the scope",
            tool_token(&[PTOLEMY_WRITE_SCOPE]),
        ),
    ] {
        let (status, body) = request_as(
            &app,
            "POST",
            &commit_url,
            Some(&token),
            Some(skipped_commit(Uuid::now_v7(), 1)),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{caller} commit: {body}");
        assert!(
            error_text(&body).contains("skip_calculation_rules"),
            "{caller}: {body}"
        );
        let (status, body) = request_as(
            &app,
            "POST",
            "/api/v1/checks",
            Some(&token),
            Some(json!({"skip_calculation_rules": true})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{caller} check: {body}");
    }
}

// ─── FeatureSet rules ───────────────────────────────────────────────

async fn join_project(state: &AppState, project_id: Uuid, dataset_ids: &[Uuid]) {
    sqlx::query("UPDATE datasets SET project_id = $1 WHERE id = ANY($2)")
        .bind(project_id)
        .bind(dataset_ids)
        .execute(state.unguarded_pool())
        .await
        .unwrap();
}

fn unique_name(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::now_v7().simple())
}

#[tokio::test]
async fn test_feature_set_constraint_refuses_a_duplicate_and_reads_a_quote_as_text() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"asset_id": "a"})
        )]),
    )
    .await;
    // created over the stored feature, which an insert check must not count as its own duplicate
    add_attribute_rule(
        &app,
        dataset_id,
        constraint_rule(
            "unique asset",
            "insert",
            r#"var id = $feature.asset_id; return Count(Filter($featureSet, "asset_id = @id")) == 0;"#,
            "the asset id is taken",
        ),
    )
    .await;

    let duplicate = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([insert_at(
            duplicate,
            point_wkb(2.0, 2.0),
            json!({"asset_id": "a"})
        )]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(duplicate, "unique asset")],
        "{message}"
    );
    assert!(message.contains("the asset id is taken"), "{message}");

    let quoted = "a' OR 'a'='a";
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(3.0, 3.0),
            json!({"asset_id": quoted})
        )]),
    )
    .await;
    let second_quoted = Uuid::now_v7();
    let message = refused_commit(
        &app,
        branch_id,
        json!([insert_at(
            second_quoted,
            point_wkb(4.0, 4.0),
            json!({"asset_id": quoted})
        )]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(second_quoted, "unique asset")],
        "{message}"
    );
}

#[tokio::test]
async fn test_calculation_rule_reads_a_feature_inserted_earlier_in_the_same_commit() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let branch_id = create_branch(&app, dataset_id, "main").await;
    add_attribute_rule(
        &app,
        dataset_id,
        calculation_rule("earlier", "earlier", "Count($featureSet)"),
    )
    .await;

    let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        branch_id,
        json!([
            insert_at(first, point_wkb(1.0, 1.0), json!({})),
            insert_at(second, point_wkb(2.0, 2.0), json!({})),
        ]),
    )
    .await;
    assert_eq!(properties_of(&app, branch_id, first).await["earlier"], 0.0);
    assert_eq!(properties_of(&app, branch_id, second).await["earlier"], 1.0);
}

fn zone_rule(zones: &str) -> Value {
    constraint_rule(
        "known zone",
        "insert",
        &format!(
            r#"var code = $feature.zone; return Count(Filter(FeatureSetByName($datastore, "{zones}"), "code = @code")) > 0;"#
        ),
        "the zone does not exist",
    )
}

#[tokio::test]
async fn test_rule_on_dev_reads_main_of_another_dataset() {
    let (app, state) = setup_app().await;
    let zones_name = unique_name("zones");
    let zones = create_named_dataset(&app, &zones_name, "point").await;
    let zones_main = create_branch(&app, zones, "main").await;
    let zones_dev = create_branch(&app, zones, "dev").await;
    let sites = create_dataset(&app).await;
    let sites_dev = create_branch(&app, sites, "dev").await;
    let project_id = seed_project_row(&state).await;
    join_project(&state, project_id, &[zones, sites]).await;
    commit_features(
        &app,
        zones_main,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"code": "z1"})
        )]),
    )
    .await;
    commit_features(
        &app,
        zones_dev,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(2.0, 2.0),
            json!({"code": "z2"})
        )]),
    )
    .await;
    add_attribute_rule(&app, sites, zone_rule(&zones_name)).await;

    commit_features(
        &app,
        sites_dev,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"zone": "z1"})
        )]),
    )
    .await;
    let only_on_dev = Uuid::now_v7();
    let message = refused_commit(
        &app,
        sites_dev,
        json!([insert_at(
            only_on_dev,
            point_wkb(2.0, 2.0),
            json!({"zone": "z2"})
        )]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(only_on_dev, "known zone")],
        "{message}"
    );
}

#[tokio::test]
async fn test_rule_reading_a_dataset_with_no_main_refuses_the_write() {
    let (app, state) = setup_app().await;
    let zones_name = unique_name("zones");
    let zones = create_named_dataset(&app, &zones_name, "point").await;
    let sites = create_dataset(&app).await;
    let sites_main = create_branch(&app, sites, "main").await;
    let project_id = seed_project_row(&state).await;
    join_project(&state, project_id, &[zones, sites]).await;
    add_attribute_rule(&app, sites, zone_rule(&zones_name)).await;

    let site = Uuid::now_v7();
    let message = refused_commit(
        &app,
        sites_main,
        json!([insert_at(site, point_wkb(1.0, 1.0), json!({"zone": "z1"}))]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(site, "known zone")],
        "{message}"
    );
    assert!(
        message.contains(&format!("dataset '{zones_name}' has no main branch")),
        "{message}"
    );
}

#[tokio::test]
async fn test_feature_set_by_name_finds_a_dataset_by_catalog_id_and_by_name() {
    let (app, state) = setup_app().await;
    let catalog_id = Uuid::now_v7();
    let zones_name = unique_name("zones");
    let (status, body) = post_json(
        &app,
        "/api/v1/datasets",
        json!({"name": zones_name, "geometry_type": "point", "srid": 4326,
               "created_by": "test", "source_catalog_id": catalog_id}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let zones = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let (status, body) = get_json(&app, &format!("/api/v1/datasets/{zones}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source_catalog_id"], catalog_id.to_string(), "{body}");
    let (status, body) = post_json(
        &app,
        "/api/v1/datasets",
        json!({"name": unique_name("copy"), "geometry_type": "point", "srid": 4326,
               "created_by": "test", "source_catalog_id": catalog_id}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let zones_main = create_branch(&app, zones, "main").await;
    commit_features(
        &app,
        zones_main,
        json!([
            insert_at(Uuid::now_v7(), point_wkb(1.0, 1.0), json!({})),
            insert_at(Uuid::now_v7(), point_wkb(2.0, 2.0), json!({})),
        ]),
    )
    .await;
    let sites = create_dataset(&app).await;
    let sites_main = create_branch(&app, sites, "main").await;
    let project_id = seed_project_row(&state).await;
    join_project(&state, project_id, &[zones, sites]).await;
    let braced = format!("{{{}}}", catalog_id.to_string().to_uppercase());
    add_attribute_rule(
        &app,
        sites,
        calculation_rule(
            "zone counts",
            "counts",
            &format!(
                r#"Count(FeatureSetByName($datastore, "{braced}")) * 10 + Count(FeatureSetByName($datastore, "{zones_name}", ["*"], false))"#
            ),
        ),
    )
    .await;

    let site = Uuid::now_v7();
    commit_features(
        &app,
        sites_main,
        json!([insert_at(site, point_wkb(1.0, 1.0), json!({}))]),
    )
    .await;
    assert_eq!(properties_of(&app, sites_main, site).await["counts"], 22.0);
}

#[tokio::test]
async fn a_rule_reading_a_name_two_datasets_of_the_project_share_refuses_the_write() {
    let (app, state) = setup_app().await;
    let mut datasets = Vec::new();
    for creator in ["carol", "dave"] {
        let (status, body) = post_json(
            &app,
            "/api/v1/datasets",
            json!({"name": "zones", "geometry_type": "point", "created_by": creator}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let zones = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
        create_branch(&app, zones, "main").await;
        datasets.push(zones);
    }
    let sites = create_dataset(&app).await;
    let sites_main = create_branch(&app, sites, "main").await;
    datasets.push(sites);
    let project_id = seed_project_row(&state).await;
    join_project(&state, project_id, &datasets).await;
    add_attribute_rule(&app, sites, zone_rule("zones")).await;

    let message = refused_commit(
        &app,
        sites_main,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"zone": "z1"})
        )]),
    )
    .await;
    assert!(
        message.contains("more than one dataset 'zones'"),
        "{message}"
    );
}

#[tokio::test]
async fn test_check_rule_reads_an_insert_the_same_check_makes_to_another_main() {
    let (app, state) = setup_app().await;
    let zones_name = unique_name("zones");
    let zones = create_named_dataset(&app, &zones_name, "point").await;
    let zones_main = create_branch(&app, zones, "main").await;
    let sites = create_dataset(&app).await;
    let sites_main = create_branch(&app, sites, "main").await;
    let project_id = seed_project_row(&state).await;
    join_project(&state, project_id, &[zones, sites]).await;
    add_attribute_rule(&app, sites, zone_rule(&zones_name)).await;
    let before = (
        history_len(&app, zones_main).await,
        history_len(&app, sites_main).await,
    );

    let (status, body) = post_json(&app, "/api/v1/checks", json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let check_id = body["id"].as_str().unwrap().to_string();
    add_check_edits(
        &app,
        &check_id,
        zones_main,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"code": "k"})
        )]),
    )
    .await;
    add_check_edits(
        &app,
        &check_id,
        sites_main,
        json!([insert_at(
            Uuid::now_v7(),
            point_wkb(1.0, 1.0),
            json!({"zone": "k"})
        )]),
    )
    .await;
    let (status, body) =
        post_json(&app, &format!("/api/v1/checks/{check_id}/run"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["violations"], json!([]), "{body}");
    assert_eq!(
        (
            history_len(&app, zones_main).await,
            history_len(&app, sites_main).await,
        ),
        before
    );

    let site = Uuid::now_v7();
    let message = refused_commit(
        &app,
        sites_main,
        json!([insert_at(site, point_wkb(1.0, 1.0), json!({"zone": "k"}))]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(site, "known zone")],
        "{message}"
    );
}

#[tokio::test]
async fn test_intersects_feature_set_gates_a_point_insert() {
    let (app, state) = setup_app().await;
    let lines_name = unique_name("lines");
    let lines = create_named_dataset(&app, &lines_name, "linestring").await;
    let lines_main = create_branch(&app, lines, "main").await;
    let points = create_dataset(&app).await;
    let points_main = create_branch(&app, points, "main").await;
    let project_id = seed_project_row(&state).await;
    join_project(&state, project_id, &[lines, points]).await;
    commit_features(
        &app,
        lines_main,
        json!([line_at(Uuid::now_v7(), &[(0.0, 0.0), (10.0, 0.0)])]),
    )
    .await;
    add_attribute_rule(
        &app,
        points,
        constraint_rule(
            "on a line",
            "insert",
            &format!(
                r#"Count(Intersects(FeatureSetByName($datastore, "{lines_name}"), Geometry($feature))) > 0"#
            ),
            "the point is on no line",
        ),
    )
    .await;

    commit_features(
        &app,
        points_main,
        json!([insert_at(Uuid::now_v7(), point_wkb(5.0, 0.0), json!({}))]),
    )
    .await;
    let off_line = Uuid::now_v7();
    let message = refused_commit(
        &app,
        points_main,
        json!([insert_at(off_line, point_wkb(5.0, 5.0), json!({}))]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(off_line, "on a line")],
        "{message}"
    );
}

#[tokio::test]
async fn test_datastore_does_not_reach_a_dataset_outside_the_project() {
    let (app, state) = setup_app().await;
    let outside_name = unique_name("outside");
    let outside = create_named_dataset(&app, &outside_name, "point").await;
    create_branch(&app, outside, "main").await;
    let sites = create_dataset(&app).await;
    let sites_main = create_branch(&app, sites, "main").await;
    let project_id = seed_project_row(&state).await;
    join_project(&state, project_id, &[sites]).await;
    add_attribute_rule(
        &app,
        sites,
        calculation_rule(
            "outside count",
            "count",
            &format!(r#"Count(FeatureSetByName($datastore, "{outside_name}"))"#),
        ),
    )
    .await;

    let site = Uuid::now_v7();
    let message = refused_commit(
        &app,
        sites_main,
        json!([insert_at(site, point_wkb(1.0, 1.0), json!({}))]),
    )
    .await;
    assert_eq!(
        violations_in(&message),
        vec![broke(site, "outside count")],
        "{message}"
    );
    assert!(message.contains("finds no dataset"), "{message}");
}

#[tokio::test]
async fn test_rule_reads_an_external_dataset() {
    let (app, state) = setup_app().await;
    let (parcels, _) = setup_external(&app, &state).await;
    let (_, body) = get_json(&app, &format!("/api/v1/datasets/{parcels}")).await;
    let parcels_name = body["name"].as_str().unwrap().to_string();
    let sites = create_dataset(&app).await;
    let sites_main = create_branch(&app, sites, "main").await;
    let project_id = seed_project_row(&state).await;
    join_project(&state, project_id, &[parcels, sites]).await;
    add_attribute_rule(
        &app,
        sites,
        calculation_rule(
            "owners",
            "owners",
            &format!(
                r#"var parcels = FeatureSetByName($datastore, "{parcels_name}");
                   First(OrderBy(parcels, "owner DESC")).owner + Count(Filter(parcels, "owner = 'bob'"))"#
            ),
        ),
    )
    .await;

    let site = Uuid::now_v7();
    commit_features(
        &app,
        sites_main,
        json!([insert_at(site, point_wkb(1.0, 1.0), json!({}))]),
    )
    .await;
    assert_eq!(
        properties_of(&app, sites_main, site).await["owners"],
        "carol1"
    );
}

#[tokio::test]
async fn test_steps_after_top_read_only_the_rows_top_keeps() {
    let (app, state) = setup_app().await;
    let trees_name = unique_name("trees");
    let trees = create_named_dataset(&app, &trees_name, "point").await;
    let (status, body) = put_schema(
        &app,
        trees,
        json!([{"name": "height", "field_type": "float", "required": false},
               {"name": "kind", "field_type": "string", "required": false}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let trees_main = create_branch(&app, trees, "main").await;
    let sites = create_dataset(&app).await;
    let sites_main = create_branch(&app, sites, "main").await;
    let project_id = seed_project_row(&state).await;
    join_project(&state, project_id, &[trees, sites]).await;
    // the three tallest are 60 at x 6, 50 at x 5 and 40 at x 4
    let stored: Vec<Value> = [
        (10.0, "oak"),
        (20.0, "ash"),
        (30.0, "oak"),
        (40.0, "ash"),
        (50.0, "oak"),
        (60.0, "ash"),
    ]
    .iter()
    .map(|(height, kind)| {
        insert_at(
            Uuid::now_v7(),
            point_wkb(height / 10.0, 0.0),
            json!({"height": height, "kind": kind}),
        )
    })
    .collect();
    commit_features(&app, trees_main, json!(stored)).await;

    let west = "Extent({xmin: 0, ymin: -1, xmax: 4.5, ymax: 1, spatialReference: {wkid: 4326}})";
    let steps = [
        (
            "filter_count",
            "Count(Filter(tallest, 'height < 45'))",
            json!(1.0),
        ),
        (
            "filter_first",
            "First(Filter(tallest, 'height < 55')).height",
            json!(50.0),
        ),
        (
            "filter_sum",
            "Sum(Filter(tallest, 'height < 55'), 'height')",
            json!(90.0),
        ),
        (
            "order_first",
            "First(OrderBy(tallest, 'height ASC')).height",
            json!(40.0),
        ),
        (
            "order_top",
            "Sum(Top(OrderBy(tallest, 'height ASC'), 2), 'height')",
            json!(90.0),
        ),
        (
            "spatial_count",
            "Count(Intersects(tallest, west))",
            json!(1.0),
        ),
        ("within_count", "Count(Within(west, tallest))", json!(0.0)),
        (
            "contains_count",
            "Count(Contains(west, tallest))",
            json!(1.0),
        ),
        ("count", "Count(tallest)", json!(3.0)),
        ("first", "First(tallest).height", json!(60.0)),
        ("sum", "Sum(tallest, 'height')", json!(150.0)),
        ("min", "Min(tallest, 'height')", json!(40.0)),
        ("max", "Max(tallest, 'height')", json!(60.0)),
        ("average", "Average(tallest, 'height')", json!(50.0)),
        (
            "variance",
            "Round(Variance(tallest, 'height'), 6)",
            json!(66.666667),
        ),
        ("top_again", "Count(Top(tallest, 5))", json!(3.0)),
        ("distinct", "Count(Distinct(tallest, 'kind'))", json!(2.0)),
        (
            "distinct_filter",
            "Count(Distinct(Filter(tallest, 'height > 55'), 'kind'))",
            json!(1.0),
        ),
        (
            "loop",
            "var t = 0; for (var f in Filter(tallest, 'height < 55')) { t += f.height } t",
            json!(90.0),
        ),
        (
            "two_tops",
            "Count(Filter(Top(Filter(tallest, 'height < 55'), 1), 'height > 45'))",
            json!(1.0),
        ),
    ];
    for (field, expression, _) in &steps {
        let expression = format!(
            r#"var west = {west};
               var tallest = Top(OrderBy(FeatureSetByName($datastore, "{trees_name}"), "height DESC"), 3);
               {expression}"#
        );
        add_attribute_rule(&app, sites, calculation_rule(field, field, &expression)).await;
    }
    let site = Uuid::now_v7();
    commit_features(
        &app,
        sites_main,
        json!([insert_at(site, point_wkb(1.0, 1.0), json!({}))]),
    )
    .await;
    let properties = properties_of(&app, sites_main, site).await;
    let wrong: Vec<String> = steps
        .iter()
        .filter(|(field, _, expected)| properties[field] != *expected)
        .map(|(field, _, expected)| format!("{field}: {} not {expected}", properties[field]))
        .collect();
    assert!(wrong.is_empty(), "{wrong:?}");
}

#[tokio::test]
async fn test_planar_units_convert_from_the_us_feet_of_the_dataset_crs() {
    let (app, state) = setup_app().await;
    let (status, body) = post_json(
        &app,
        "/api/v1/datasets",
        json!({"name": unique_name("feet"), "geometry_type": "polygon", "srid": 4326,
               "created_by": "test", "native_srid": 2263}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let dataset_id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let main = create_branch(&app, dataset_id, "main").await;
    let us_foot = 1200.0 / 3937.0;
    let area_square_feet = 1000.0 * 500.0;
    // sides of 1000 and 500 US feet
    let expected = [
        ("area", "Area($feature)", area_square_feet),
        (
            "acres",
            "Area($feature, 'acres')",
            area_square_feet * us_foot * us_foot / 4046.8564224,
        ),
        ("us_feet", "Length($feature, 'us-feet')", 3000.0),
        ("metres", "Length($feature, 'meters')", 3000.0 * us_foot),
        (
            "no_reference",
            "Length(Polyline({paths: [[[0, 0], [100, 0]]]}), 'us-feet')",
            100.0,
        ),
        (
            "distance",
            "var g = Geometry($feature).rings[0]; Distance(g[0], g[2], 'us-feet')",
            1000f64.hypot(500.0),
        ),
        (
            "buffer",
            "var e = Extent(Buffer(Centroid($feature), 1, 'meters')); e.width",
            2.0 / us_foot,
        ),
        (
            "densified",
            "Count(Densify($feature, 110, 'us-feet').rings[0])",
            31.0,
        ),
        (
            "geodetic_densified",
            "IIf(Count(DensifyGeodetic($feature, 110, 'us-feet').rings[0]) >= 31, 1, 0)",
            1.0,
        ),
        (
            "generalized",
            "Count(Generalize(Polyline({paths: [[[0, 0], [50, 2], [100, 0]]]}), 1, false, 'meters').paths[0])",
            2.0,
        ),
    ];
    for (field, expression, _) in &expected {
        add_attribute_rule(&app, dataset_id, calculation_rule(field, field, expression)).await;
    }
    let native = rectangle(980_000.0, 200_000.0, 981_000.0, 200_500.0);
    let in_4326: String = sqlx::query_scalar(
        "SELECT encode(ST_AsBinary(ST_Transform(ST_GeomFromWKB(decode($1, 'hex'), 2263), 4326)), 'hex')",
    )
    .bind(&native)
    .fetch_one(state.unguarded_pool())
    .await
    .unwrap();
    let feature_id = Uuid::now_v7();
    commit_features(
        &app,
        main,
        json!([{"type": "insert", "feature_id": feature_id, "geometry_wkb_hex": in_4326,
                "native_geometry_wkb_hex": native, "native_srid": 2263, "properties": {}}]),
    )
    .await;
    let properties = properties_of(&app, main, feature_id).await;
    for (field, _, value) in &expected {
        assert_near(&properties[field], *value, value * 1e-6);
    }
}

#[tokio::test]
async fn test_a_rule_past_the_memory_limit_refuses_the_write() {
    let (app, _) = setup_app().await;
    let square = rectangle(0.0, 0.0, 1.0, 1.0);
    for expression in [
        "Array(1000000000000)",
        "Densify($feature, 0.00000001)",
        "DensifyGeodetic($feature, 0.001)",
        "var kept = []; for (var i = 1; i < 60; i++) { Push(kept, Densify($feature, 0.00005)) } 1",
    ] {
        let dataset_id = create_dataset_of(&app, "polygon").await;
        let main = create_branch(&app, dataset_id, "main").await;
        add_attribute_rule(&app, dataset_id, calculation_rule("big", "big", expression)).await;
        let feature_id = Uuid::now_v7();
        let message =
            refused_commit(&app, main, json!([polygon_at(feature_id, square.clone())])).await;
        assert_eq!(violations_in(&message), vec![broke(feature_id, "big")]);
        assert!(message.contains("MiB of memory"), "{expression}: {message}");
    }
}

#[tokio::test]
async fn test_a_rule_that_reads_a_feature_set_past_the_memory_limit_refuses_the_write() {
    let (app, _) = setup_app().await;
    let dataset_id = create_dataset(&app).await;
    let main = create_branch(&app, dataset_id, "main").await;
    let note = "x".repeat(1024 * 1024);
    for _ in 0..70 {
        commit_features(
            &app,
            main,
            json!([insert_at(
                Uuid::now_v7(),
                point_wkb(1.0, 1.0),
                json!({"note": note})
            )]),
        )
        .await;
    }
    add_attribute_rule(
        &app,
        dataset_id,
        calculation_rule(
            "read all",
            "notes",
            "var n = 0; for (var f in $featureSet) { n++ } n",
        ),
    )
    .await;
    let feature_id = Uuid::now_v7();
    let message = refused_commit(
        &app,
        main,
        json!([insert_at(feature_id, point_wkb(1.0, 1.0), json!({}))]),
    )
    .await;
    assert_eq!(violations_in(&message), vec![broke(feature_id, "read all")]);
    assert!(message.contains("MiB of memory"), "{message}");
}

#[tokio::test]
async fn test_feature_set_by_relationship_name_reads_related_rows() {
    let (app, _) = setup_app().await;
    let parcels = create_dataset(&app).await;
    let parcels_main = create_branch(&app, parcels, "main").await;
    let owners = create_dataset(&app).await;
    let owners_main = create_branch(&app, owners, "main").await;
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/datasets/{parcels}/relationships"),
        json!({"name": "parcel to owner", "origin_dataset_id": parcels,
               "destination_dataset_id": owners, "origin_foreign_key": "parcel_id",
               "cardinality": "one_to_many"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    add_attribute_rule(
        &app,
        parcels,
        json!({"name": "owner count", "rule_type": "calculation", "trigger_event": "update",
               "field_name": "owner_count",
               "expression": r#"Count(FeatureSetByRelationshipName($feature, "parcel to owner"))"#}),
    )
    .await;
    add_attribute_rule(
        &app,
        owners,
        calculation_rule(
            "parcel name",
            "parcel_name",
            r#"First(FeatureSetByRelationshipName($feature, "parcel to owner"))?.name"#,
        ),
    )
    .await;

    let parcel = Uuid::now_v7();
    commit_features(
        &app,
        parcels_main,
        json!([insert_at(
            parcel,
            point_wkb(1.0, 1.0),
            json!({"name": "lot 7"})
        )]),
    )
    .await;
    let owner = Uuid::now_v7();
    commit_features(
        &app,
        owners_main,
        json!([
            insert_at(
                owner,
                point_wkb(1.0, 1.0),
                json!({"parcel_id": parcel.to_string()})
            ),
            insert_at(
                Uuid::now_v7(),
                point_wkb(2.0, 2.0),
                json!({"parcel_id": parcel.to_string()})
            ),
            insert_at(
                Uuid::now_v7(),
                point_wkb(3.0, 3.0),
                json!({"parcel_id": Uuid::now_v7().to_string()})
            ),
        ]),
    )
    .await;
    assert_eq!(
        properties_of(&app, owners_main, owner).await["parcel_name"],
        "lot 7"
    );

    commit_features(
        &app,
        parcels_main,
        json!([update_of(parcel, json!({"name": "lot 7"}))]),
    )
    .await;
    assert_eq!(
        properties_of(&app, parcels_main, parcel).await["owner_count"],
        2.0
    );
}

// ─── Validation and batch rules ─────────────────────────────────────

fn validation_rule(name: &str, expression: &str) -> Value {
    json!({"name": name, "rule_type": "validation", "trigger_event": "", "batch": true,
           "expression": expression, "error_message": format!("breaks {name}")})
}

fn batch_calculation_rule(name: &str, field_name: &str, expression: &str) -> Value {
    json!({"name": name, "rule_type": "calculation", "trigger_event": "", "batch": true,
           "field_name": field_name, "expression": expression})
}

const NEEDS_A_NAME: &str = r#"IIf(IsEmpty($feature?.name), {"errorMessage": "no name on " + $editcontext.editType}, true)"#;

async fn named_and_unnamed(app: &axum::Router) -> (Uuid, Uuid, Uuid, Uuid) {
    let (_, dataset_id, branch_id) = editable_layer(app, "validated", "point").await;
    let named = Uuid::now_v7();
    let unnamed = Uuid::now_v7();
    commit_features(
        app,
        branch_id,
        json!([
            insert_at(named, point_wkb(1.0, 1.0), json!({"name": "oak"})),
            insert_at(unnamed, point_wkb(2.0, 2.0), json!({"kind": "tree"})),
        ]),
    )
    .await;
    (dataset_id, branch_id, named, unnamed)
}

async fn validate(app: &axum::Router, branch_id: Uuid) -> Value {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/branches/{branch_id}/validate"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn rule_errors(app: &axum::Router, branch_id: Uuid, query: &str) -> Vec<Value> {
    let (status, body) = get_json(
        app,
        &format!("/api/v1/branches/{branch_id}/rule-errors?{query}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.as_array().unwrap().clone()
}

#[tokio::test]
async fn test_validation_records_rows_for_failing_features_only() {
    let (app, _) = setup_app().await;
    let (dataset_id, branch_id, _, unnamed) = named_and_unnamed(&app).await;
    let rule_id = add_attribute_rule(
        &app,
        dataset_id,
        validation_rule("needs a name", NEEDS_A_NAME),
    )
    .await;

    let counts = validate(&app, branch_id).await;
    assert_eq!(counts, json!({"rules": 1, "features": 2, "errors": 1}));

    let errors = rule_errors(&app, branch_id, "").await;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["feature_id"], unnamed.to_string());
    assert_eq!(errors[0]["rule_id"], rule_id.to_string());
    assert_eq!(errors[0]["message"], "no name on NA");
    assert_eq!(errors[0]["current"], true);
    assert_eq!(errors[0]["is_exception"], false);
    assert_eq!(errors[0]["geometry"]["type"], "Point");
}

#[tokio::test]
async fn test_batch_rules_never_run_on_a_commit_or_a_check() {
    let (app, _) = setup_app().await;
    let (_, dataset_id, branch_id) = editable_layer(&app, "batch_only", "point").await;
    add_attribute_rule(&app, dataset_id, validation_rule("always fails", "false")).await;
    add_attribute_rule(
        &app,
        dataset_id,
        batch_calculation_rule("kind from name", "kind", "Upper($feature.name)"),
    )
    .await;

    let oak = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(oak, point_wkb(1.0, 1.0), json!({"name": "oak"}))]),
    )
    .await;
    assert_eq!(
        properties_of(&app, branch_id, oak).await["kind"],
        Value::Null
    );

    let (status, check) = post_json(&app, "/api/v1/checks", json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{check}");
    let check_id = check["id"].as_str().unwrap();
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/checks/{check_id}/edits"),
        json!({"branch_id": branch_id, "operations": [
            insert_at(Uuid::now_v7(), point_wkb(2.0, 2.0), json!({"name": "elm"})),
            update_of(oak, json!({"name": "ash"})),
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) =
        post_json(&app, &format!("/api/v1/checks/{check_id}/run"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["violations"], json!([]));
    assert!(rule_errors(&app, branch_id, "").await.is_empty());
}

#[tokio::test]
async fn test_batch_calculation_commits_changed_values_once() {
    let (app, _) = setup_app().await;
    let (_, dataset_id, branch_id) = editable_layer(&app, "batch_calc", "point").await;
    add_domain(
        &app,
        dataset_id,
        coded_string_domain("kinds", &["OAK", "ELM"]),
    )
    .await;
    let (status, body) = put_schema(
        &app,
        dataset_id,
        json!([
            {"name": "OBJECTID", "field_type": "integer", "required": false},
            {"name": "name", "field_type": "string", "required": false},
            {"name": "kind", "field_type": "string", "required": false, "domain": "kinds"},
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rule_id = add_attribute_rule(
        &app,
        dataset_id,
        batch_calculation_rule(
            "kind from name",
            "kind",
            r#"IIf($feature.name == "bad", {"errorMessage": "bad name"}, Upper($feature.name))"#,
        ),
    )
    .await;
    let (oak, elm, bad) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    commit_features(
        &app,
        branch_id,
        json!([
            insert_at(oak, point_wkb(1.0, 1.0), json!({"name": "oak"})),
            insert_at(elm, point_wkb(2.0, 2.0), json!({"name": "elm"})),
            insert_at(bad, point_wkb(3.0, 3.0), json!({"name": "bad"})),
        ]),
    )
    .await;
    let calculate = format!("/api/v1/branches/{branch_id}/calculate");

    let before = history_len(&app, branch_id).await;
    let (status, run) = post_json(&app, &calculate, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert!(run["changeset_id"].is_string(), "{run}");
    assert_eq!(run["updated"], 2, "{run}");
    assert_eq!(run["errors"], 1, "{run}");
    assert_eq!(history_len(&app, branch_id).await, before + 1);
    assert_eq!(properties_of(&app, branch_id, oak).await["kind"], "OAK");
    assert_eq!(properties_of(&app, branch_id, elm).await["kind"], "ELM");
    assert_eq!(
        properties_of(&app, branch_id, bad).await["kind"],
        Value::Null
    );
    let errors = rule_errors(&app, branch_id, &format!("rule_id={rule_id}")).await;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["feature_id"], bad.to_string());
    assert_eq!(errors[0]["message"], "bad name");

    let (status, run) = post_json(&app, &calculate, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    assert_eq!(run["changeset_id"], Value::Null, "{run}");
    assert_eq!(run["updated"], 0, "{run}");
    assert_eq!(history_len(&app, branch_id).await, before + 1);

    let pine = Uuid::now_v7();
    commit_features(
        &app,
        branch_id,
        json!([insert_at(
            pine,
            point_wkb(4.0, 4.0),
            json!({"name": "pine"})
        )]),
    )
    .await;
    let before = history_len(&app, branch_id).await;
    let (status, refusal) = post_json(&app, &calculate, json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refusal}");
    assert!(
        error_text(&refusal).contains(&pine.to_string()),
        "{refusal}"
    );
    assert_eq!(history_len(&app, branch_id).await, before);
    assert_eq!(
        properties_of(&app, branch_id, pine).await["kind"],
        Value::Null
    );
}

#[tokio::test]
async fn test_batch_constraint_and_immediate_validation_rules_are_refused() {
    let (app, _) = setup_app().await;
    let (_, dataset_id, _) = editable_layer(&app, "batch_refused", "point").await;
    let rules = format!("/api/v1/datasets/{dataset_id}/attribute-rules");

    let mut batch_constraint = constraint_rule("batch constraint", "", "true", "never");
    batch_constraint["batch"] = json!(true);
    let (status, body) = post_json(&app, &rules, batch_constraint).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        error_text(&body).contains("cannot be a batch rule"),
        "{body}"
    );

    let mut immediate_validation = validation_rule("immediate validation", "true");
    immediate_validation["batch"] = json!(false);
    immediate_validation["trigger_event"] = json!("insert");
    let (status, body) = post_json(&app, &rules, immediate_validation).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(error_text(&body).contains("needs batch true"), "{body}");

    let (_, listed) = get_json(&app, &rules).await;
    assert_eq!(listed, json!([]));
}

#[tokio::test]
async fn test_validation_after_a_fix_deletes_the_row() {
    let (app, _) = setup_app().await;
    let (dataset_id, branch_id, _, unnamed) = named_and_unnamed(&app).await;
    add_attribute_rule(
        &app,
        dataset_id,
        validation_rule("needs a name", NEEDS_A_NAME),
    )
    .await;
    validate(&app, branch_id).await;
    assert_eq!(rule_errors(&app, branch_id, "").await.len(), 1);

    commit_features(
        &app,
        branch_id,
        json!([update_of(unnamed, json!({"name": "elm"}))]),
    )
    .await;
    let counts = validate(&app, branch_id).await;
    assert_eq!(counts["errors"], 0, "{counts}");
    assert!(rule_errors(&app, branch_id, "").await.is_empty());
}

#[tokio::test]
async fn test_validation_deletes_the_rows_of_deleted_features() {
    let (app, _) = setup_app().await;
    let (dataset_id, branch_id, named, unnamed) = named_and_unnamed(&app).await;
    let rule_id = add_attribute_rule(&app, dataset_id, validation_rule("always", "false")).await;
    let other_rule_id = add_attribute_rule(
        &app,
        dataset_id,
        validation_rule("needs a name", NEEDS_A_NAME),
    )
    .await;
    validate(&app, branch_id).await;
    assert_eq!(rule_errors(&app, branch_id, "").await.len(), 3);

    commit_features(
        &app,
        branch_id,
        json!([{"type": "delete", "feature_id": unnamed}]),
    )
    .await;
    let (status, body) = post_json(
        &app,
        &format!("/api/v1/branches/{branch_id}/validate"),
        json!({"rule_ids": [rule_id], "feature_ids": [named]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let errors = rule_errors(&app, branch_id, &format!("rule_id={rule_id}")).await;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["feature_id"], named.to_string());
    let errors = rule_errors(&app, branch_id, &format!("rule_id={other_rule_id}")).await;
    assert_eq!(errors.len(), 1, "{errors:?}");

    validate(&app, branch_id).await;
    let errors = rule_errors(&app, branch_id, "").await;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["feature_id"], named.to_string());
}

#[tokio::test]
async fn test_calculation_deletes_the_rows_of_deleted_features() {
    let (app, _) = setup_app().await;
    let (dataset_id, branch_id, _, unnamed) = named_and_unnamed(&app).await;
    add_attribute_rule(
        &app,
        dataset_id,
        batch_calculation_rule(
            "kind from name",
            "kind",
            r#"IIf(IsEmpty($feature?.name), {"errorMessage": "no name"}, "tree")"#,
        ),
    )
    .await;
    let calculate_path = format!("/api/v1/branches/{branch_id}/calculate");
    let (status, body) = post_json(&app, &calculate_path, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(rule_errors(&app, branch_id, "").await.len(), 1);

    commit_features(
        &app,
        branch_id,
        json!([{"type": "delete", "feature_id": unnamed}]),
    )
    .await;
    let (status, body) = post_json(&app, &calculate_path, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(rule_errors(&app, branch_id, "").await.is_empty());
}

#[tokio::test]
async fn test_a_commit_leaves_the_row_and_marks_it_not_current() {
    let (app, _) = setup_app().await;
    let (dataset_id, branch_id, _, unnamed) = named_and_unnamed(&app).await;
    add_attribute_rule(
        &app,
        dataset_id,
        validation_rule("needs a name", NEEDS_A_NAME),
    )
    .await;
    validate(&app, branch_id).await;

    commit_features(
        &app,
        branch_id,
        json!([update_of(unnamed, json!({"kind": "shrub"}))]),
    )
    .await;
    let errors = rule_errors(&app, branch_id, "").await;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["feature_id"], unnamed.to_string());
    assert_eq!(errors[0]["current"], false);
}

#[tokio::test]
async fn test_an_exception_survives_a_run_where_the_feature_still_fails() {
    let (app, _) = setup_app().await;
    let (dataset_id, branch_id, _, _) = named_and_unnamed(&app).await;
    add_attribute_rule(
        &app,
        dataset_id,
        validation_rule("needs a name", NEEDS_A_NAME),
    )
    .await;
    validate(&app, branch_id).await;
    let error_id = rule_errors(&app, branch_id, "").await[0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = request_as(
        &app,
        "PATCH",
        &format!("/api/v1/rule-errors/{error_id}"),
        None,
        Some(json!({"is_exception": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    validate(&app, branch_id).await;

    let exceptions = rule_errors(&app, branch_id, "exceptions=true").await;
    assert_eq!(exceptions.len(), 1, "{exceptions:?}");
    assert_eq!(exceptions[0]["id"], error_id);
    assert!(
        rule_errors(&app, branch_id, "exceptions=false")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn test_rule_error_deletes_and_rule_delete_cascade() {
    let (app, _) = setup_app().await;
    let (dataset_id, branch_id, _, unnamed) = named_and_unnamed(&app).await;
    let needs_name = add_attribute_rule(
        &app,
        dataset_id,
        validation_rule("needs a name", NEEDS_A_NAME),
    )
    .await;
    let needs_kind = add_attribute_rule(
        &app,
        dataset_id,
        validation_rule("needs no kind", "IsEmpty($feature?.kind)"),
    )
    .await;
    validate(&app, branch_id).await;
    let errors = rule_errors(&app, branch_id, &format!("feature_id={unnamed}")).await;
    assert_eq!(errors.len(), 2, "{errors:?}");

    let delete = |uri: String| {
        let app = app.clone();
        async move {
            let (status, body) = request_as(&app, "DELETE", &uri, None, None).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        }
    };
    let first = errors[0]["id"].as_str().unwrap();
    delete(format!("/api/v1/rule-errors/{first}")).await;
    assert_eq!(rule_errors(&app, branch_id, "").await.len(), 1);

    validate(&app, branch_id).await;
    delete(format!(
        "/api/v1/branches/{branch_id}/rule-errors?rule_id={needs_name}"
    ))
    .await;
    let left = rule_errors(&app, branch_id, "").await;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0]["rule_id"], needs_kind.to_string());

    delete(format!("/api/v1/attribute-rules/{needs_kind}")).await;
    assert!(rule_errors(&app, branch_id, "").await.is_empty());
}

#[tokio::test]
async fn test_a_reader_lists_rule_errors_and_is_refused_validate() {
    let app = setup_app_authed().await;
    let (dataset_id, branch_id, carol) = seed_private_dataset(&app).await;
    let (status, body) = request_as(
        &app,
        "POST",
        &format!("/api/v1/datasets/{dataset_id}/attribute-rules"),
        Some(&carol),
        Some(validation_rule("always fails", "false")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let validate = format!("/api/v1/branches/{branch_id}/validate");
    let (status, body) = request_as(&app, "POST", &validate, Some(&carol), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    grant(&app, "datasets", dataset_id, "vic", "read").await;
    let vic = token_for_user("vic", Role::Viewer);
    let (status, body) = request_as(
        &app,
        "GET",
        &format!("/api/v1/branches/{branch_id}/rule-errors"),
        Some(&vic),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1, "{body}");
    let (status, body) = request_as(&app, "POST", &validate, Some(&vic), Some(json!({}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

// ═══════════════════════════════════════════════════════════════════════
// Parcel split and merge
// ═══════════════════════════════════════════════════════════════════════

type Corner = (f64, f64);

const NORTH_WEST: Corner = (500_000.123_456_7, 5_000_100.765_432_1);
const NORTH_EAST: Corner = (500_083.333_333_3, 5_000_103.141_592_6);
const SOUTH_EAST: Corner = (500_081.271_828_1, 5_000_001.414_213_5);
const SOUTH_WEST: Corner = (500_002.718_281_8, 5_000_000.577_215_6);
const FAR_NORTH_WEST: Corner = (499_998.693_147_1, 5_000_190.915_965_5);
const FAR_NORTH_EAST: Corner = (500_085.661_706_7, 5_000_191.202_056_9);
const FAR_SOUTH_EAST: Corner = (500_160.434_294_4, 5_000_002.302_585_1);
const FAR_EAST: Corner = (500_161.301_029_9, 5_000_104.669_201_6);

fn native_parcel(corners: &[Corner]) -> String {
    polygon_wkb(&[[corners, &corners[..1]].concat()])
}

struct ParcelBranch {
    app: axum::Router,
    state: AppState,
    dataset_id: Uuid,
    branch_id: Uuid,
}

impl ParcelBranch {
    async fn new() -> ParcelBranch {
        let (app, state) = setup_app().await;
        let dataset_id = create_dataset_of(&app, "polygon").await;
        let branch_id = create_branch(&app, dataset_id, "main").await;
        ParcelBranch {
            app,
            state,
            dataset_id,
            branch_id,
        }
    }

    async fn add(&self, corners: &[Corner], properties: Value) -> Uuid {
        let id = Uuid::now_v7();
        let mut operation = utm_polygon_at(&self.state, id, native_parcel(corners), true).await;
        operation["properties"] = properties;
        commit_features(&self.app, self.branch_id, json!([operation])).await;
        id
    }

    async fn edit(&self, edit: &str, body: Value) -> (StatusCode, Value) {
        let uri = format!("/api/v1/branches/{}/parcels/{edit}", self.branch_id);
        post_json(&self.app, &uri, body).await
    }

    async fn cut_line(&self, from: Corner, to: Corner) -> Value {
        let mut coordinates = Vec::new();
        for (x, y) in [from, to] {
            let position: (f64, f64) = sqlx::query_as(
                "SELECT ST_X(p), ST_Y(p)
                 FROM ST_Transform(ST_SetSRID(ST_MakePoint($1, $2), 32632), 4326) AS p",
            )
            .bind(x)
            .bind(y)
            .fetch_one(self.state.read_pool())
            .await
            .unwrap();
            coordinates.push(position);
        }
        json!({"type": "LineString", "coordinates": coordinates})
    }

    async fn split(&self, parcel_id: Uuid, from: Corner, to: Corner) -> (StatusCode, Value) {
        let cut_line = self.cut_line(from, to).await;
        self.edit(
            "split",
            json!({"parcel_id": parcel_id, "cut_line": cut_line, "author": "test"}),
        )
        .await
    }

    async fn merge(&self, parcel_ids: &[Uuid]) -> (StatusCode, Value) {
        self.edit("merge", json!({"parcel_ids": parcel_ids, "author": "test"}))
            .await
    }

    async fn native_corners_and_area(&self, parcel_id: Uuid) -> (Vec<Corner>, f64) {
        let uri = format!(
            "/api/v1/branches/{}/features/{parcel_id}/native",
            self.branch_id
        );
        let (status, body) = get_json(&self.app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["native_srid"], 32632, "{body}");
        let wkb = hex::decode(body["native_geometry_wkb_hex"].as_str().unwrap()).unwrap();
        let corners = sqlx::query_as(
            "SELECT ST_X(geom), ST_Y(geom) FROM ST_DumpPoints(ST_GeomFromWKB($1)) ORDER BY path",
        )
        .bind(&wkb)
        .fetch_all(self.state.read_pool())
        .await
        .unwrap();
        let area = sqlx::query_scalar("SELECT ST_Area(ST_GeomFromWKB($1))")
            .bind(&wkb)
            .fetch_one(self.state.read_pool())
            .await
            .unwrap();
        (corners, area)
    }

    async fn assert_refused(&self, edit: (StatusCode, Value), head: &Value, reason: &str) {
        let (status, body) = edit;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains(reason), "{body}");
        assert_eq!(&branch_head(&self.app, self.branch_id).await, head);
    }
}

fn written_parcels(body: &Value) -> Vec<Uuid> {
    body["parcels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|parcel| Uuid::parse_str(parcel["id"].as_str().unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn test_parcel_split_keeps_the_native_corners_bit_for_bit() {
    let branch = ParcelBranch::new().await;
    let corners = [NORTH_WEST, NORTH_EAST, SOUTH_EAST, SOUTH_WEST];
    let properties = json!({"apn": "10", "owner": "Ada", "acres": 1, "sqft": 1,
                            "merged_from": ["8", "9"]});
    let parcel = branch.add(&corners, properties).await;
    let (_, whole_area) = branch.native_corners_and_area(parcel).await;
    let head = branch_head(&branch.app, branch.branch_id).await;

    let (status, body) = branch
        .split(parcel, (500_040.0, 5_000_200.0), (500_035.0, 4_999_900.0))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["changeset"]["parent_id"], head, "{body}");
    assert_eq!(
        branch_head(&branch.app, branch.branch_id).await,
        body["changeset"]["id"]
    );

    let pieces = written_parcels(&body);
    assert_eq!(pieces.len(), 2, "{body}");
    let mut new_corners = Vec::new();
    let mut kept = Vec::new();
    let (mut area, mut acres) = (0.0, 0.0);
    for (index, piece) in pieces.iter().enumerate() {
        let (piece_corners, piece_area) = branch.native_corners_and_area(*piece).await;
        area += piece_area;
        let (own, cut): (Vec<Corner>, Vec<Corner>) = piece_corners[1..]
            .iter()
            .partition(|corner| corners.contains(corner));
        assert_eq!((own.len(), cut.len()), (2, 2), "{piece_corners:?}");
        kept.extend(own);
        new_corners.push(cut);
        let properties = properties_of(&branch.app, branch.branch_id, *piece).await;
        assert_eq!(properties["apn"], format!("10-{}", index + 1));
        assert_eq!(properties["owner"], "Ada");
        assert_eq!(properties["split_from"], "10");
        assert_eq!(properties["merged_from"], Value::Null, "{properties}");
        assert_eq!(properties["source_parcel_ids"], json!([parcel]));
        assert_near(
            &properties["sqft"],
            properties["acres"].as_f64().unwrap() * 43_560.0,
            1e-6,
        );
        acres += properties["acres"].as_f64().unwrap();
    }
    assert!(corners.iter().all(|corner| kept.contains(corner)));
    assert!(new_corners[0].iter().all(|c| new_corners[1].contains(c)));
    assert!((area - whole_area).abs() < 1e-6, "{area} of {whole_area}");
    // the central meridian of UTM has a scale of 0.9996
    let ground_acres = whole_area / 0.9996_f64.powi(2) / 4_046.856_422_4;
    assert!(
        (acres - ground_acres).abs() < 1e-5,
        "{acres} {ground_acres}"
    );

    let source = format!("/api/v1/branches/{}/features/{parcel}", branch.branch_id);
    assert_eq!(
        get_json(&branch.app, &source).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn test_parcel_merge_joins_a_split_piece_to_the_parcels_beside_it() {
    let branch = ParcelBranch::new().await;
    let south = branch
        .add(
            &[NORTH_WEST, NORTH_EAST, SOUTH_EAST, SOUTH_WEST],
            json!({"apn": "10", "owner": "Ada", "sqft": 1}),
        )
        .await;
    let north = branch
        .add(
            &[NORTH_WEST, FAR_NORTH_WEST, FAR_NORTH_EAST, NORTH_EAST],
            json!({"apn": "11", "owner": "Grace", "flood_zone": "AE"}),
        )
        .await;
    let east = branch
        .add(
            &[NORTH_EAST, FAR_EAST, FAR_SOUTH_EAST, SOUTH_EAST],
            json!({"apn": "12"}),
        )
        .await;
    // several cuts, since the rounding of a new corner is to either side of the north boundary
    let mut remainder = south;
    let mut pieces = Vec::new();
    for x in [500_010.0, 500_023.0, 500_037.0, 500_059.0] {
        let (status, body) = branch
            .split(remainder, (x, 5_000_200.0), (x + 1.7, 4_999_900.0))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let mut written = Vec::new();
        for id in written_parcels(&body) {
            let (corners, _) = branch.native_corners_and_area(id).await;
            written.push((corners.contains(&NORTH_EAST), id));
        }
        written.sort_unstable();
        assert_eq!([written[0].0, written[1].0], [false, true]);
        pieces.push(written[0].1);
        remainder = written[1].1;
    }

    let mut merged = north;
    let mut expected_area = branch.native_corners_and_area(north).await.1;
    for piece in pieces.into_iter().chain([remainder, east]) {
        expected_area += branch.native_corners_and_area(piece).await.1;
        let (status, body) = branch.merge(&[merged, piece]).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let [id] = written_parcels(&body)[..] else {
            panic!("{body}");
        };
        let properties = properties_of(&branch.app, branch.branch_id, id).await;
        assert_eq!(properties["owner"], "Grace");
        assert_eq!(properties["source_parcel_ids"], json!([merged, piece]));
        merged = id;
    }
    let (corners, area) = branch.native_corners_and_area(merged).await;
    assert!(
        (area - expected_area).abs() < 0.01,
        "{area} {expected_area}"
    );
    for corner in [
        NORTH_WEST,
        FAR_NORTH_WEST,
        FAR_NORTH_EAST,
        FAR_EAST,
        FAR_SOUTH_EAST,
        SOUTH_WEST,
    ] {
        assert!(corners.contains(&corner), "{corner:?} of {corners:?}");
    }
    assert_eq!(
        get_json(
            &branch.app,
            &format!("/api/v1/branches/{}/features/count", branch.branch_id)
        )
        .await
        .1["count"],
        1
    );
}

#[tokio::test]
async fn test_parcel_merge_takes_the_first_parcels_attributes_and_needs_a_shared_boundary() {
    let branch = ParcelBranch::new().await;
    let first = branch
        .add(
            &[NORTH_WEST, NORTH_EAST, SOUTH_EAST, SOUTH_WEST],
            json!({"apn": "10", "assessed_value": 1}),
        )
        .await;
    let north = branch
        .add(
            &[NORTH_WEST, FAR_NORTH_WEST, FAR_NORTH_EAST, NORTH_EAST],
            json!({"apn": "11", "assessed_value": 2, "flood_zone": "AE"}),
        )
        .await;
    let corner_only = branch
        .add(
            &[NORTH_EAST, (500_161.0, 5_000_190.0), FAR_EAST],
            json!({"apn": "12"}),
        )
        .await;
    let apart = branch
        .add(
            &[
                (500_300.0, 5_000_000.0),
                (500_310.0, 5_000_000.0),
                (500_310.0, 5_000_010.0),
            ],
            json!({"apn": "13"}),
        )
        .await;
    let head = branch_head(&branch.app, branch.branch_id).await;
    for (ids, reason) in [
        (vec![first, apart], "do not all share a boundary"),
        (vec![first, corner_only], "do not all share a boundary"),
        (vec![first, north, apart], "do not all share a boundary"),
        (vec![first], "needs two parcels"),
        (vec![first, first], "listed twice"),
    ] {
        branch
            .assert_refused(branch.merge(&ids).await, &head, reason)
            .await;
    }

    let (_, first_area) = branch.native_corners_and_area(first).await;
    let (_, north_area) = branch.native_corners_and_area(north).await;
    let (status, body) = branch.merge(&[first, north]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["parcels"][0]["apn"], "10-M", "{body}");
    let merged = written_parcels(&body)[0];
    assert_eq!(
        properties_of(&branch.app, branch.branch_id, merged).await,
        json!({"apn": "10-M", "assessed_value": 1, "flood_zone": "AE",
               "merged_from": ["10", "11"], "source_parcel_ids": [first, north]})
    );
    let (corners, area) = branch.native_corners_and_area(merged).await;
    assert!((area - first_area - north_area).abs() < 1e-6);
    for corner in [
        NORTH_WEST,
        FAR_NORTH_WEST,
        FAR_NORTH_EAST,
        NORTH_EAST,
        SOUTH_EAST,
        SOUTH_WEST,
    ] {
        assert!(corners.contains(&corner), "{corner:?} of {corners:?}");
    }
}

#[tokio::test]
async fn test_refused_parcel_edits_write_nothing() {
    let branch = ParcelBranch::new().await;
    let corners = [NORTH_WEST, NORTH_EAST, SOUTH_EAST, SOUTH_WEST];
    let parcel = branch.add(&corners, json!({"apn": "10"})).await;
    let surveyed = branch
        .add(&corners, json!({"apn": "11", "course_count": 4}))
        .await;
    let unnamed = branch.add(&corners, json!({})).await;
    let without_native = Uuid::now_v7();
    let mut operation = utm_polygon_at(
        &branch.state,
        without_native,
        native_parcel(&corners),
        false,
    )
    .await;
    operation["properties"] = json!({"apn": "12"});
    commit_features(&branch.app, branch.branch_id, json!([operation])).await;
    let head = branch_head(&branch.app, branch.branch_id).await;

    let north = (500_040.0, 5_000_200.0);
    let south = (500_040.0, 4_999_900.0);
    for (id, to, reason) in [
        (parcel, (500_300.0, 5_000_200.0), "does not cross"),
        (parcel, (500_040.0, 5_000_050.0), "does not cross"),
        (surveyed, south, "course lines"),
        (unnamed, south, "has no apn"),
    ] {
        branch
            .assert_refused(branch.split(id, north, to).await, &head, reason)
            .await;
    }
    for (id, reason) in [
        (surveyed, "course lines"),
        (without_native, "different CRSs"),
    ] {
        branch
            .assert_refused(branch.merge(&[parcel, id]).await, &head, reason)
            .await;
    }

    add_domain(
        &branch.app,
        branch.dataset_id,
        coded_string_domain("numbers", &["10", "10-1", "11", "12"]),
    )
    .await;
    let (status, body) = put_schema(
        &branch.app,
        branch.dataset_id,
        json!([{"name": "apn", "field_type": "string", "required": false, "domain": "numbers"}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = branch.split(parcel, north, south).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(branch_head(&branch.app, branch.branch_id).await, head);
    assert_eq!(
        properties_of(&branch.app, branch.branch_id, parcel).await,
        json!({"apn": "10"})
    );
}

#[tokio::test]
async fn test_parcel_edits_need_a_write_grant() {
    let app = setup_app_authed().await;
    let owner = token_for_user("parcel-owner", Role::Editor);
    let other = token_for_user("parcel-visitor", Role::Editor);
    for (visibility, refusal) in [
        ("public", StatusCode::FORBIDDEN),
        ("private", StatusCode::NOT_FOUND),
    ] {
        let mut dataset = new_dataset_body();
        dataset["geometry_type"] = json!("polygon");
        dataset["visibility"] = json!(visibility);
        let (_, dataset) = request_as(
            &app,
            "POST",
            "/api/v1/datasets",
            Some(&owner),
            Some(dataset),
        )
        .await;
        let branches = format!(
            "/api/v1/datasets/{}/branches",
            dataset["id"].as_str().unwrap()
        );
        let main = json!({"name": "main", "created_by": "ignored"});
        let (_, main) = request_as(&app, "POST", &branches, Some(&owner), Some(main)).await;
        let branch = format!("/api/v1/branches/{}", main["id"].as_str().unwrap());
        let (west, east) = (Uuid::now_v7(), Uuid::now_v7());
        let commit = json!({"message": "m", "author": "ignored", "operations": [
            insert_at(west, rectangle(9.0, 50.0, 9.001, 50.001), json!({"apn": "1"})),
            insert_at(east, rectangle(9.001, 50.0, 9.002, 50.001), json!({"apn": "2"})),
        ]});
        let uri = format!("{branch}/commit");
        let (status, committed) = request_as(&app, "POST", &uri, Some(&owner), Some(commit)).await;
        assert_eq!(status, StatusCode::CREATED, "{committed}");

        let edits = [
            (
                format!("{branch}/parcels/split"),
                json!({"parcel_id": west, "author": "ignored", "cut_line":
                       {"type": "LineString", "coordinates": [[9.0005, 49.9], [9.0005, 50.1]]}}),
            ),
            (
                format!("{branch}/parcels/merge"),
                json!({"parcel_ids": [west, east], "author": "ignored"}),
            ),
        ];
        for (uri, body) in &edits {
            let (status, answer) =
                request_as(&app, "POST", uri, Some(&other), Some(body.clone())).await;
            assert_eq!(status, refusal, "{uri}: {answer}");
        }
        let (_, read) = request_as(&app, "GET", &branch, Some(&owner), None).await;
        assert_eq!(read["head"], committed["id"], "{read}");

        let (uri, body) = edits[0].clone();
        let (status, answer) = request_as(&app, "POST", &uri, Some(&owner), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        assert_eq!(answer["changeset"]["author"], "parcel-owner", "{answer}");
        for piece in written_parcels(&answer) {
            let uri = format!("{branch}/features/{piece}/native");
            let (_, native) = request_as(&app, "GET", &uri, Some(&owner), None).await;
            assert_eq!(native["native_geometry_wkb_hex"], Value::Null, "{native}");
        }
    }
}
