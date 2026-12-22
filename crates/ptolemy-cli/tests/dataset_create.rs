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

struct Server {
    app: axum::Router,
    database_url: String,
}

impl Server {
    async fn start() -> Server {
        let database_url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres:postgres@localhost/ptolemy_test".to_string());
        let store = PgStore::new(sqlx::PgPool::connect(&database_url).await.unwrap());
        store.migrate().await.unwrap();
        let app = app_with_auth(Arc::new(store), AuthConfig::enabled(TEST_SECRET));
        Server { app, database_url }
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        user: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(user) = user {
            let token = generate_token(TEST_SECRET, user, Role::Editor, 3600);
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn dataset_named(&self, name: &str, user: Option<&str>) -> Option<Value> {
        let (status, datasets) = self
            .send(Method::GET, "/api/v1/datasets", user, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{datasets}");
        let datasets = datasets.as_array().unwrap();
        datasets
            .iter()
            .find(|dataset| dataset["name"] == name)
            .cloned()
    }

    fn create_dataset(&self, name: &str, extra_arguments: &[&str]) {
        let output = Command::new(env!("CARGO_BIN_EXE_ptolemy"))
            .args(["--database-url", &self.database_url])
            .args(["dataset", "create", name])
            .args(["--geometry-type", "point", "--created-by", "carol"])
            .args(extra_arguments)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{error}");
    }
}

#[tokio::test]
async fn a_dataset_from_the_cli_is_private_to_the_user_it_names() {
    let server = Server::start().await;
    let name = format!("cli_{}", Uuid::now_v7());
    server.create_dataset(&name, &[]);

    let dataset = server.dataset_named(&name, Some("carol")).await.unwrap();
    assert_eq!(dataset["visibility"], "private", "{dataset}");
    let uri = format!("/api/v1/datasets/{}", dataset["id"].as_str().unwrap());

    for outsider in [None, Some("eve")] {
        assert_eq!(server.dataset_named(&name, outsider).await, None);
        let (status, body) = server.send(Method::GET, &uri, outsider, Value::Null).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }

    let (status, body) = server
        .send(
            Method::POST,
            &format!("{uri}/branches"),
            Some("carol"),
            json!({"name": "main", "created_by": "carol"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = server
        .send(
            Method::POST,
            &format!("{uri}/permissions"),
            Some("carol"),
            json!({"user_id": "eve", "permission": "read", "granted_by": "carol"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = server
        .send(Method::GET, &uri, Some("eve"), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn the_cli_makes_a_public_dataset_when_asked() {
    let server = Server::start().await;
    let name = format!("cli_{}", Uuid::now_v7());
    server.create_dataset(&name, &["--public"]);

    let dataset = server.dataset_named(&name, None).await.unwrap();
    assert_eq!(dataset["visibility"], "public", "{dataset}");
}
