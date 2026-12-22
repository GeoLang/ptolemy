use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use ptolemy_api::{AuthConfig, Role, app_with_auth, generate_token};
use ptolemy_storage::PgStore;
use serde_json::{Value, json};
use std::process::Command;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const TEST_SECRET: &str = "integration-test-secret-0123456789abcdef";

fn ptolemy(database_url: &str, arguments: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_ptolemy"))
        .args(["--database-url", database_url])
        .args(arguments)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{error}");
    String::from_utf8(output.stdout).unwrap()
}

fn printed<'a>(output: &'a str, label: &str) -> &'a str {
    output
        .lines()
        .find_map(|line| line.trim().strip_prefix(label))
        .unwrap_or_else(|| panic!("no {label} in the output"))
        .trim()
}

async fn send(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: &str,
    body: Value,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn the_printed_user_id_grants_the_key_a_private_dataset() {
    let database_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@localhost/ptolemy_test".to_string());
    let store = PgStore::new(sqlx::PgPool::connect(&database_url).await.unwrap());
    store.migrate().await.unwrap();
    let app = app_with_auth(Arc::new(store), AuthConfig::enabled(TEST_SECRET));

    let name = format!("grantee-{}", Uuid::now_v7());
    let created = ptolemy(&database_url, &["api-key", "create", &name]);
    let key = printed(&created, "Key:");
    let user_id = printed(&created, "User ID:");

    let listed = ptolemy(&database_url, &["api-key", "list"]);
    let row = listed.lines().find(|line| line.contains(&name)).unwrap();
    assert_eq!(row.split_whitespace().nth(1), Some(user_id));
    assert!(!listed.contains(key));

    let admin = generate_token(TEST_SECRET, "owner", Role::Admin, 3600);
    let (status, dataset) = send(
        &app,
        Method::POST,
        "/api/v1/datasets",
        &admin,
        json!({
            "name": format!("private_{}", Uuid::now_v7()),
            "geometry_type": "point",
            "srid": 4326,
            "created_by": "owner",
            "visibility": "private",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{dataset}");
    let dataset_uri = format!("/api/v1/datasets/{}", dataset["id"].as_str().unwrap());

    let (status, _) = send(&app, Method::GET, &dataset_uri, key, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, grant) = send(
        &app,
        Method::POST,
        &format!("{dataset_uri}/permissions"),
        &admin,
        json!({"user_id": user_id, "permission": "read", "granted_by": "owner"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{grant}");

    let (status, body) = send(&app, Method::GET, &dataset_uri, key, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
