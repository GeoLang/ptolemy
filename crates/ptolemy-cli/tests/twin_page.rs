use ptolemy_storage::PgStore;
use serde_json::json;
use std::process::{Command, Output};
use uuid::Uuid;

fn remove(database_url: &str, address: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ptolemy"))
        .args(["--database-url", database_url])
        .args(["twin-page", "remove", address])
        .output()
        .unwrap()
}

#[tokio::test]
async fn a_server_admin_takes_a_page_down() {
    let database_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@localhost/ptolemy_test".to_string());
    let store = PgStore::new(sqlx::PgPool::connect(&database_url).await.unwrap());
    store.migrate().await.unwrap();
    let workspace = store.create_workspace("ws", None, "ada").await.unwrap();
    let project = store
        .create_project(workspace.workspace.id, "ada", "pr", None)
        .await
        .unwrap();
    let address = format!("harbour-{}", &Uuid::now_v7().simple().to_string()[..30]);
    store
        .publish_twin_page(project.project.id, &address, &json!({}), "ada")
        .await
        .unwrap();

    assert!(remove(&database_url, &address).status.success());
    assert!(store.published_twin_page(&address).await.is_err());
    let status = store.twin_page_status(project.project.id).await.unwrap();
    assert_eq!(status.address, address);
    assert!(status.published_at.is_none());

    assert!(!remove(&database_url, "no-such-page").status.success());
}
