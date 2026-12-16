use super::{
    App, Client,
    history::{Entry, QuerySource},
    run,
};
use crate::{
    format::{ResourceKind, Tag},
    local::{
        CatalogError, CatalogFilters, Filters, Mutation, Receipt, ResourceView, SearchResult,
        Snapshot, SourceAccess, TagMutation, WriteError,
    },
};
use axum::{
    Extension, Json, Router,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/sources", get(sources))
        .route("/retrieve", post(retrieve))
        .route("/query-history", get(query_history))
        .route(
            "/models",
            get(super::models::list).post(super::models::install),
        )
        .route("/models/{model}/download", get(super::models::download))
        .route("/sources/{source}/tags", get(list_tags).post(create_tag))
        .route(
            "/sources/{source}/tags/{tag_name}",
            get(get_tag).put(rename_tag).delete(delete_tag),
        )
        .route("/sources/{source}/{collection}", get(list).post(create))
        .route(
            "/sources/{source}/{collection}/{id}",
            get(detail).put(update).delete(remove),
        )
}

#[derive(Debug)]
pub(super) struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    committed: Option<Receipt>,
}

#[derive(Serialize)]
pub(super) struct ErrorBody {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    committed: Option<Receipt>,
}

impl ApiError {
    pub(super) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            committed: None,
        }
    }
    pub(super) fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }
    pub(super) fn unauthenticated() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "provide a valid bearer token",
        )
    }
    pub(super) fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "the operation failed; check daemon logs",
        )
    }
}

impl ApiError {
    pub(super) fn into_body(self) -> ErrorBody {
        ErrorBody {
            code: self.code,
            message: self.message,
            committed: self.committed,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct Envelope {
            error: ErrorBody,
        }
        let status = self.status;
        let mut response = (
            status,
            Json(Envelope {
                error: self.into_body(),
            }),
        )
            .into_response();
        if status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, "Bearer".parse().unwrap());
        }
        response
    }
}

impl From<CatalogError> for ApiError {
    fn from(error: CatalogError) -> Self {
        use StatusCode as S;
        match error {
            CatalogError::NotFound => {
                Self::new(S::NOT_FOUND, "not_found", "resource or source not found")
            }
            CatalogError::Denied | CatalogError::Write(WriteError::Denied) => {
                Self::new(S::FORBIDDEN, "forbidden", "operation not permitted")
            }
            CatalogError::Unavailable | CatalogError::Write(WriteError::Unavailable) => Self::new(
                S::SERVICE_UNAVAILABLE,
                "source_unavailable",
                "registered source is unavailable",
            ),
            CatalogError::Invalid(message) => {
                Self::new(S::UNPROCESSABLE_ENTITY, "invalid_resource", message)
            }
            CatalogError::Write(WriteError::UnknownTag(_)) => {
                Self::new(S::UNPROCESSABLE_ENTITY, "unknown_tag", error.to_string())
            }
            CatalogError::TagExists(_) => Self::new(S::CONFLICT, "tag_exists", error.to_string()),
            CatalogError::TagInUse(_) => Self::new(S::CONFLICT, "tag_in_use", error.to_string()),
            CatalogError::TagCommitted(cause) => {
                eprintln!("tomt: tag post-write work failed: {cause:#}");
                Self::new(
                    S::SERVICE_UNAVAILABLE,
                    "write_committed",
                    "tag change was written; do not retry blindly",
                )
            }
            CatalogError::Write(WriteError::Invalid(error)) => Self::new(
                S::UNPROCESSABLE_ENTITY,
                "invalid_resource",
                error.to_string(),
            ),
            CatalogError::Write(WriteError::Stale) => Self::new(
                S::CONFLICT,
                "stale_revision",
                "expected_heads must contain exactly the current head IDs; reload before retrying",
            ),
            CatalogError::Write(WriteError::ExternalChange) => Self::new(
                S::CONFLICT,
                "external_change",
                "source changed during the operation; reload before retrying",
            ),
            CatalogError::Committed(receipt, error) => {
                eprintln!("tomt: post-write work failed: {error:#}");
                let mut error = Self::new(
                    S::SERVICE_UNAVAILABLE,
                    "write_committed",
                    "source change was written; do not retry the write blindly",
                );
                error.committed = Some(receipt);
                error
            }
            other => {
                eprintln!("tomt: resource operation failed: {other:#}");
                Self::internal()
            }
        }
    }
}

pub(super) fn body<T>(value: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    value.map(|Json(inner)| inner).map_err(|rejection| {
        let status = rejection.status();
        let message = match status {
            StatusCode::UNSUPPORTED_MEDIA_TYPE => "send an application/json request body",
            StatusCode::PAYLOAD_TOO_LARGE => "request body exceeds 64 KiB",
            _ => "malformed JSON or body does not match the request schema",
        };
        ApiError::new(status, "invalid_body", message)
    })
}

fn kind(collection: &str) -> Result<ResourceKind, ApiError> {
    match collection {
        "facts" => Ok(ResourceKind::Fact),
        "conflicts" => Ok(ResourceKind::Conflict),
        _ => Err(CatalogError::NotFound.into()),
    }
}

fn id(value: &str) -> Result<Uuid, ApiError> {
    non_nil(
        value
            .parse()
            .map_err(|_| ApiError::invalid("IDs must be non-nil UUIDs"))?,
    )
}

pub(super) fn non_nil(id: Uuid) -> Result<Uuid, ApiError> {
    if id.is_nil() {
        Err(ApiError::invalid("IDs must be non-nil UUIDs"))
    } else {
        Ok(id)
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RetrieveRequest {
    prompt: String,
    #[serde(default)]
    filters: Filters,
    #[serde(default = "default_budget")]
    fact_budget: usize,
}

fn default_budget() -> usize {
    20
}

async fn retrieve(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    payload: Result<Json<RetrieveRequest>, JsonRejection>,
) -> Result<Json<SearchResult>, ApiError> {
    Ok(Json(
        search(app, client, body(payload)?, QuerySource::Api).await?,
    ))
}

pub(super) async fn search(
    app: Arc<App>,
    client: Client,
    request: RetrieveRequest,
    source: QuerySource,
) -> Result<SearchResult, ApiError> {
    if request.prompt.trim().is_empty()
        || request.prompt.len() > 4096
        || request.prompt.contains('\0')
        || request.fact_budget > 100
    {
        return Err(ApiError::invalid(
            "prompt must contain 1–4096 bytes of text and fact_budget must be 0–100",
        ));
    }
    let embedding = if let (Some(semantic), Ok(permit)) = (
        app.semantic.clone(),
        app.query_slot.clone().try_acquire_owned(),
    ) {
        let prompt = request.prompt.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            semantic.query(&prompt)
        })
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    run(app.clone(), move |service| {
        let result = service
            .search_with_embedding(
                &client.0,
                &request.prompt,
                &request.filters,
                request.fact_budget,
                embedding.as_deref(),
            )
            .map_err(|error| {
                eprintln!("tomt: search failed: {error:#}");
                ApiError::internal()
            })?;
        app.query_history
            .lock()
            .map_err(|_| ApiError::internal())?
            .record(client.0, request.prompt, result.groups.len(), source);
        Ok(result)
    })
    .await
}

async fn query_history(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
) -> Result<Json<Vec<Entry>>, ApiError> {
    let history = app.query_history.lock().map_err(|_| ApiError::internal())?;
    Ok(Json(history.entries_for(&client.0)))
}

async fn sources(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
) -> Result<Json<Vec<SourceAccess>>, ApiError> {
    run(app, move |service| {
        Ok(Json(service.source_access(&client.0)?))
    })
    .await
}

async fn list_tags(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path(source): Path<String>,
) -> Result<Json<Vec<Tag>>, ApiError> {
    let source = id(&source)?;
    run(app, move |service| {
        Ok(Json(service.list_tags(&client.0, source)?))
    })
    .await
}

async fn get_tag(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path((source, tag_name)): Path<(String, String)>,
) -> Result<Json<Tag>, ApiError> {
    let source = id(&source)?;
    run(app, move |service| {
        Ok(Json(service.get_tag(&client.0, source, tag_name)?))
    })
    .await
}

async fn create_tag(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path(source): Path<String>,
    payload: Result<Json<Tag>, JsonRejection>,
) -> Result<(StatusCode, Json<Tag>), ApiError> {
    let source = id(&source)?;
    let Tag { tag_name } = body(payload)?;
    run(app, move |service| {
        Ok((
            StatusCode::CREATED,
            Json(service.mutate_tag(&client.0, source, TagMutation::Create(tag_name))?),
        ))
    })
    .await
}

async fn rename_tag(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path((source, old)): Path<(String, String)>,
    payload: Result<Json<Tag>, JsonRejection>,
) -> Result<Json<Tag>, ApiError> {
    let source = id(&source)?;
    let Tag { tag_name: new } = body(payload)?;
    run(app, move |service| {
        Ok(Json(service.mutate_tag(
            &client.0,
            source,
            TagMutation::Rename { old, new },
        )?))
    })
    .await
}

async fn delete_tag(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path((source, tag_name)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let source = id(&source)?;
    run(app, move |service| {
        service.mutate_tag(&client.0, source, TagMutation::Delete(tag_name))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn list(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path((source, collection)): Path<(String, String)>,
    filters: Result<Query<CatalogFilters>, QueryRejection>,
) -> Result<Json<Vec<ResourceView>>, ApiError> {
    let (source, kind) = (id(&source)?, kind(&collection)?);
    let Query(filters) = filters.map_err(|_| ApiError::invalid("invalid catalog filter"))?;
    run(app, move |service| {
        Ok(Json(
            service.list_resources(&client.0, source, kind, filters)?,
        ))
    })
    .await
}

async fn detail(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path((source, collection, resource)): Path<(String, String, String)>,
) -> Result<Json<ResourceView>, ApiError> {
    let (source, kind, resource) = (id(&source)?, kind(&collection)?, id(&resource)?);
    run(app, move |service| {
        Ok(Json(
            service.get_resource(&client.0, source, kind, resource)?,
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    snapshot: Snapshot,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRequest {
    expected_heads: Option<Vec<Uuid>>,
    snapshot: Snapshot,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteRequest {
    expected_heads: Option<Vec<Uuid>>,
}

pub(super) fn require_heads(heads: Option<Vec<Uuid>>) -> Result<Vec<Uuid>, ApiError> {
    heads.filter(|heads| !heads.is_empty()).ok_or_else(|| {
        ApiError::new(
            StatusCode::PRECONDITION_REQUIRED,
            "revision_required",
            "send the current nonempty expected_heads array",
        )
    })
}

async fn create(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path((source, collection)): Path<(String, String)>,
    payload: Result<Json<CreateRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Receipt>), ApiError> {
    let (source, kind) = (id(&source)?, kind(&collection)?);
    let request = body(payload)?;
    run(app, move |service| {
        Ok((
            StatusCode::CREATED,
            Json(service.mutate_resource(
                &client.0,
                source,
                kind,
                Mutation::Create(request.snapshot),
            )?),
        ))
    })
    .await
}

async fn update(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path((source, collection, resource)): Path<(String, String, String)>,
    payload: Result<Json<UpdateRequest>, JsonRejection>,
) -> Result<Json<Receipt>, ApiError> {
    let (source, kind, resource_id) = (id(&source)?, kind(&collection)?, id(&resource)?);
    let request = body(payload)?;
    let mutation = Mutation::Update {
        resource_id,
        expected_heads: require_heads(request.expected_heads)?,
        snapshot: request.snapshot,
    };
    run(app, move |service| {
        Ok(Json(
            service.mutate_resource(&client.0, source, kind, mutation)?,
        ))
    })
    .await
}

async fn remove(
    State(app): State<Arc<App>>,
    Extension(client): Extension<Client>,
    Path((source, collection, resource)): Path<(String, String, String)>,
    payload: Result<Json<DeleteRequest>, JsonRejection>,
) -> Result<Json<Receipt>, ApiError> {
    let (source, kind, resource_id) = (id(&source)?, kind(&collection)?, id(&resource)?);
    let mutation = Mutation::Delete {
        resource_id,
        expected_heads: require_heads(body(payload)?.expected_heads)?,
    };
    run(app, move |service| {
        Ok(Json(
            service.mutate_resource(&client.0, source, kind, mutation)?,
        ))
    })
    .await
}
