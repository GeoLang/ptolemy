// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

mod content;
mod file_format;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use ptolemy_storage::{Attachment, CollaborationRole, StoreError, TwinPageStatus};
use serde::Deserialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{AppState, auth::Actor, workspace::require_project_role};
use content::{FileSource, TwinPageContent, checked_content};
use file_format::{FORMAT_BYTES, FileFormat};

const DRAFT_STATE_KEY: &str = "twin";
const MOST_LOGO_BYTES: usize = 1024 * 1024;
const CACHE_CONTROL: &str = "public, max-age=60";

pub fn twin_page_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/projects/{project_id}/twin-page",
            get(get_status).put(publish).delete(take_down),
        )
        .route("/twin-pages/{address}", get(get_published))
        .route("/twin-pages/{address}/files/{file_id}", get(get_file))
}

async fn get_status(
    State(store): State<AppState>,
    Path(project_id): Path<Uuid>,
    actor: Actor,
) -> Result<Json<TwinPageStatus>, TwinPageError> {
    require_project_role(
        &store,
        project_id,
        signed_in(&actor)?,
        CollaborationRole::Editor,
    )
    .await?;
    Ok(Json(store.twin_page_status(project_id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishRequest {
    address: String,
    #[serde(with = "time::serde::rfc3339")]
    draft_updated_at: OffsetDateTime,
}

// ViewTopia uploads a file before it saves the draft that names it
const TIME_TO_SAVE_AN_UPLOAD: time::Duration = time::Duration::minutes(10);

async fn publish(
    State(store): State<AppState>,
    Path(project_id): Path<Uuid>,
    actor: Actor,
    headers: HeaderMap,
    Json(request): Json<PublishRequest>,
) -> Result<Json<TwinPageStatus>, TwinPageError> {
    let user_id = signed_in(&actor)?;
    require_project_role(&store, project_id, user_id, CollaborationRole::Owner).await?;
    check_address(&request.address)?;
    let draft = store.project_state(project_id, DRAFT_STATE_KEY).await?;
    if draft.updated_at != request.draft_updated_at {
        return Err(StoreError::Conflict(
            "The page was changed after it was checked. Check it again.".into(),
        )
        .into());
    }

    let own_host = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .ok_or_else(|| StoreError::Invalid("the request has no Host header".into()))?;
    let content = checked_content(draft.value, own_host).map_err(StoreError::Invalid)?;
    let public = store.public_datasets(&content.dataset_ids()).await?;
    let closed = content.names_of_closed_datasets(&public);
    if !closed.is_empty() {
        return Err(StoreError::Invalid(format!(
            "The datasets of these entries are private or deleted: {}",
            closed.join(", ")
        ))
        .into());
    }
    if let Some(logo) = content.logo {
        check_logo(&store, project_id, logo).await?;
    }
    check_files(&store, project_id, &content).await?;
    let used_files: Vec<Uuid> = content
        .files()
        .iter()
        .map(|(_, file)| file.file_id)
        .chain(content.logo)
        .collect();

    let content = serde_json::to_value(content)
        .map_err(|error| StoreError::Invalid(format!("the page is not JSON: {error}")))?;
    let status = store
        .publish_twin_page(project_id, &request.address, &content, user_id)
        .await?;
    store
        .delete_unused_page_files(
            project_id,
            &used_files,
            request.draft_updated_at - TIME_TO_SAVE_AN_UPLOAD,
        )
        .await?;
    Ok(Json(status))
}

fn check_address(address: &str) -> Result<(), StoreError> {
    let has_only_allowed_characters = address
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if (3..=40).contains(&address.len()) && has_only_allowed_characters {
        return Ok(());
    }
    Err(StoreError::Invalid(
        "The address must have 3 to 40 lowercase letters, digits or hyphens.".into(),
    ))
}

async fn check_logo(store: &AppState, project_id: Uuid, logo: Uuid) -> Result<(), StoreError> {
    let file = match store.get_project_attachment(project_id, logo).await {
        Err(StoreError::NotFound(_)) => {
            return Err(StoreError::Invalid(
                "The logo is not a file of this project.".into(),
            ));
        }
        other => other?,
    };
    match logo_type(&file) {
        Some(_) => Ok(()),
        None => Err(StoreError::Invalid(
            "The logo must be a PNG, JPEG or WebP image of up to 1 MB.".into(),
        )),
    }
}

fn logo_type(file: &Attachment) -> Option<&'static str> {
    if file.data.len() > MOST_LOGO_BYTES {
        return None;
    }
    match file.data.as_slice() {
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("image/webp"),
        _ => None,
    }
}

async fn check_files(
    store: &AppState,
    project_id: Uuid,
    content: &TwinPageContent,
) -> Result<(), StoreError> {
    let files = content.files();
    let ids: Vec<Uuid> = files.iter().map(|(_, file)| file.file_id).collect();
    let starts = store
        .project_attachment_starts(project_id, &ids, FORMAT_BYTES)
        .await?;
    for (name, FileSource { file_id, format }) in files {
        let start = starts.get(&file_id).ok_or_else(|| {
            StoreError::Invalid(format!("{name}: The file is not a file of this project."))
        })?;
        if FileFormat::of(start) != Some(format) {
            return Err(StoreError::Invalid(format!(
                "{name}: The file is not a {} file.",
                format.label()
            )));
        }
    }
    Ok(())
}

async fn take_down(
    State(store): State<AppState>,
    Path(project_id): Path<Uuid>,
    actor: Actor,
) -> Result<StatusCode, TwinPageError> {
    require_project_role(
        &store,
        project_id,
        signed_in(&actor)?,
        CollaborationRole::Owner,
    )
    .await?;
    store.take_down_twin_page(project_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn stored_content(content: serde_json::Value) -> Result<TwinPageContent, TwinPageError> {
    serde_json::from_value(content).map_err(TwinPageError::Stored)
}

async fn get_published(
    State(store): State<AppState>,
    Path(address): Path<String>,
) -> Result<Response, TwinPageError> {
    let content = stored_content(store.published_twin_page(&address).await?.content)?;
    let public = store.public_datasets(&content.dataset_ids()).await?;
    Ok((
        [(header::CACHE_CONTROL, CACHE_CONTROL)],
        Json(content.without_closed_datasets(&public)),
    )
        .into_response())
}

async fn get_file(
    State(store): State<AppState>,
    Path((address, file_id)): Path<(String, Uuid)>,
) -> Result<Response, TwinPageError> {
    let page = store.published_twin_page(&address).await?;
    let content = stored_content(page.content)?;
    let is_logo = content.logo == Some(file_id);
    let is_entry = content
        .files()
        .iter()
        .any(|(_, file)| file.file_id == file_id);
    let no_such_file = || StoreError::NotFound("file not found".into());
    if !is_logo && !is_entry {
        return Err(no_such_file().into());
    }
    let file = store
        .get_project_attachment(page.project_id, file_id)
        .await?;
    let (content_type, disposition) = if is_logo {
        let content_type = logo_type(&file).ok_or_else(no_such_file)?;
        (content_type, "inline".into())
    } else {
        let format = FileFormat::of(&file.data).ok_or_else(no_such_file)?;
        (format.content_type(), format.download_as(&file.name))
    };
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, disposition.as_str()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, CACHE_CONTROL),
        ],
        Bytes::from(file.data),
    )
        .into_response())
}

fn signed_in(actor: &Actor) -> Result<&str, TwinPageError> {
    actor.id().ok_or(TwinPageError::NotSignedIn)
}

#[derive(Debug)]
enum TwinPageError {
    Store(StoreError),
    Stored(serde_json::Error),
    NotSignedIn,
}

impl From<StoreError> for TwinPageError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl IntoResponse for TwinPageError {
    fn into_response(self) -> Response {
        match self {
            Self::Store(error) => crate::errors::store_error_status(&error).into_response(),
            Self::Stored(error) => {
                tracing::error!("a published page could not be read: {error}");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
            }
            Self::NotSignedIn => (
                StatusCode::UNAUTHORIZED,
                "public pages of a project require authentication",
            )
                .into_response(),
        }
    }
}
