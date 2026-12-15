//! Local operator model management. Never accepts arbitrary URLs or file names.
use super::{
    App, Client,
    api::{self, ApiError},
    run,
};
use crate::local::{LocalModel, ModelStore};
use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, State, rejection::JsonRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio_util::io::ReaderStream;

#[derive(Serialize)]
pub(super) struct ModelStatus {
    provider: &'static str,
    active_model: Option<&'static str>,
    can_manage: bool,
    models: Vec<ModelInfo>,
}

#[derive(Serialize)]
struct ModelInfo {
    id: &'static str,
    label: &'static str,
    installed: bool,
    bytes: u64,
}

async fn can_manage(app: Arc<App>, client: Client) -> Result<bool, ApiError> {
    run(app, move |service| Ok(service.can_manage_models(&client.0))).await
}

async fn require_manage(app: Arc<App>, client: Client) -> Result<(), ApiError> {
    if can_manage(app, client).await? {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "model management is not permitted",
        ))
    }
}

pub(super) async fn list(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
) -> Result<Json<ModelStatus>, ApiError> {
    let store = ModelStore::shared().ok();
    let can_manage = store.is_some() && can_manage(app.clone(), client).await?;
    let (provider, active_model) = match &app.semantic {
        None => ("none", None),
        Some(semantic) => match semantic.local_model {
            Some(model) => ("local", Some(model.id())),
            None => ("ollama", None),
        },
    };
    let models = tokio::task::spawn_blocking(move || {
        LocalModel::ALL
            .into_iter()
            .map(|model| ModelInfo {
                id: model.id(),
                label: model.label(),
                bytes: model.size(),
                installed: store.as_ref().is_some_and(|store| store.installed(model)),
            })
            .collect()
    })
    .await
    .map_err(|_| ApiError::internal())?;
    Ok(Json(ModelStatus {
        provider,
        active_model,
        can_manage,
        models,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallRequest {
    model: LocalModel,
}

pub(super) async fn install(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    payload: Result<Json<InstallRequest>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    require_manage(app.clone(), client).await?;
    let model = api::body(payload)?.model;
    let permit = app
        .model_install_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            ApiError::new(
                StatusCode::CONFLICT,
                "install_in_progress",
                "another model is being installed",
            )
        })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        ModelStore::shared()?.install(model)
    })
    .await
    .map_err(|_| ApiError::internal())?
    .map_err(|error| {
        eprintln!("tomt: {} install failed: {error:#}", model.id());
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "model_install_failed",
            "could not install model; check daemon logs",
        )
    })?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn download(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require_manage(app, client).await?;
    let model = LocalModel::parse(&id).map_err(|_| ApiError::invalid("unknown embedding model"))?;
    let file = tokio::task::spawn_blocking(move || ModelStore::shared()?.open(model))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|_| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "model_not_installed",
                "model bundle not installed",
            )
        })?;
    let stream = ReaderStream::new(tokio::fs::File::from_std(file));
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, model.size().to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", model.filename()),
            ),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}
