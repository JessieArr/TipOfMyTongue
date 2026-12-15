//! Loopback-only HTTP transport and embedded operator UI.
mod api;
mod history;
mod mcp;
mod models;
#[cfg(test)]
mod tests;

use crate::local::{Config, Service, SourceEvent};
use anyhow::{Context, Result, ensure};
use api::ApiError;
use axum::{
    Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::Semaphore};

const MAX_BODY_BYTES: usize = 64 * 1024;

struct App {
    service: Mutex<Service>,
    query_history: Mutex<history::QueryHistory>,
    semantic: Option<Arc<crate::local::Semantic>>,
    query_slot: Arc<Semaphore>,
    model_install_slot: Arc<Semaphore>,
    authority: String,
    origin: String,
    access: Access,
}

enum Access {
    Local(String),
    Bearer(BTreeMap<String, String>),
}

#[derive(Clone)]
struct Client(String);

pub async fn serve(mut config: Config) -> Result<()> {
    ensure!(
        config.listen.ip().is_loopback(),
        "HTTP listen address must be loopback"
    );
    let access = if let Some(client) = config.prepare_http()? {
        Access::Local(client)
    } else {
        let mut credentials = BTreeMap::new();
        for (client, environment) in config.token_environments() {
            let token = std::env::var(environment)
                .with_context(|| format!("set {environment} for HTTP client {client}"))?;
            ensure!(
                valid_token(&token),
                "{environment} must contain 64 hexadecimal characters"
            );
            ensure!(
                !credentials.values().any(|existing| existing == &token),
                "HTTP clients must use distinct tokens"
            );
            credentials.insert(client.to_owned(), token);
        }
        Access::Bearer(credentials)
    };
    let listener = TcpListener::bind(config.listen)
        .await
        .context("bind loopback HTTP listener")?;
    let addr = listener.local_addr()?;
    let mut service = Service::open(config)?;
    let interval = service.poll_interval();
    eprintln!(
        "tomt: installation {} listening on http://{addr}",
        service.installation_id()
    );
    if matches!(access, Access::Local(_)) {
        eprintln!("tomt: authentication off; local processes can use the API");
    }
    service.observe_sources(log_source_event);
    service.reconcile();
    let app = app(service, addr, access);
    let stopping = Arc::new(AtomicBool::new(false));
    let vector_worker = app
        .semantic
        .as_ref()
        .map(|_| tokio::spawn(embedding_worker(app.clone(), interval, stopping.clone())));
    let mut timer = tokio::time::interval(interval);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let scanner = tokio::spawn({
        let app = app.clone();
        async move {
            timer.tick().await;
            loop {
                timer.tick().await;
                if run(app.clone(), |service| {
                    service.reconcile();
                    Ok(())
                })
                .await
                .is_err()
                {
                    break;
                }
            }
        }
    });
    let result = axum::serve(listener, router(app))
        .with_graceful_shutdown(shutdown())
        .await;
    scanner.abort();
    stopping.store(true, Ordering::Relaxed);
    if let Some(worker) = vector_worker {
        worker.abort();
    }
    result.context("serve local HTTP")
}

async fn embedding_worker(app: Arc<App>, interval: std::time::Duration, stopping: Arc<AtomicBool>) {
    let mut timer = tokio::time::interval(interval);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut failed = false;
    loop {
        timer.tick().await;
        let Ok(errors) = refresh_embeddings(app.clone(), stopping.clone()).await else {
            break;
        };
        if errors && !failed {
            eprintln!(
                "tomt: semantic indexing failed; retrying (lexical search remains available)"
            );
        } else if failed && !errors {
            eprintln!("tomt: semantic indexing recovered");
        }
        failed = errors;
    }
}

async fn refresh_embeddings(app: Arc<App>, stopping: Arc<AtomicBool>) -> Result<bool, ApiError> {
    let Some(semantic) = app.semantic.clone() else {
        return Ok(false);
    };
    let snapshots = run(app.clone(), |service| Ok(service.semantic_snapshots())).await?;
    tokio::task::spawn_blocking(move || {
        // Keep the state directory lock until the publisher exits, even if
        // the async worker is aborted during shutdown.
        let _keep_lock = app;
        let mut errors = false;
        for snapshot in snapshots {
            if stopping.load(Ordering::Relaxed) {
                break;
            }
            errors |= semantic.update(&snapshot, &stopping).is_err();
        }
        errors
    })
    .await
    .map_err(|_| ApiError::internal())
}

async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! { _ = term.recv() => (), _ = tokio::signal::ctrl_c() => () }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn log_source_event(event: &SourceEvent) {
    if let Ok(json) = serde_json::to_string(event) {
        eprintln!("{json}");
    }
}

fn valid_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

fn app(service: Service, addr: SocketAddr, access: Access) -> Arc<App> {
    let authority = match (addr.ip(), addr.port()) {
        (std::net::IpAddr::V4(ip), 80) => ip.to_string(),
        (std::net::IpAddr::V6(ip), 80) => format!("[{ip}]"),
        _ => addr.to_string(),
    };
    Arc::new(App {
        semantic: service.semantic(),
        query_slot: Arc::new(Semaphore::new(1)),
        model_install_slot: Arc::new(Semaphore::new(1)),
        service: Mutex::new(service),
        query_history: Mutex::default(),
        origin: format!("http://{authority}"),
        authority,
        access,
    })
}

fn router(app: Arc<App>) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../../web/index.html")) }),
        )
        .route(
            "/app.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../../web/app.js"),
                )
            }),
        )
        .route(
            "/app.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../../web/app.css"),
                )
            }),
        )
        .nest(
            "/api/v1",
            api::routes().layer(middleware::from_fn_with_state(app.clone(), authenticate)),
        )
        .merge(
            mcp::routes(app.clone())
                .layer(middleware::from_fn_with_state(app.clone(), authenticate)),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(app.clone(), request_guard))
        .with_state(app)
}

async fn run<T: Send + 'static>(
    app: Arc<App>,
    f: impl FnOnce(&mut Service) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(move || {
        f(&mut *app.service.lock().map_err(|_| ApiError::internal())?)
    })
    .await
    .map_err(|_| ApiError::internal())?
}

fn single(headers: &HeaderMap, name: HeaderName) -> Result<Option<&str>, ApiError> {
    let all = headers.get_all(name);
    let mut values = all.iter();
    let result = values
        .next()
        .map(HeaderValue::to_str)
        .transpose()
        .map_err(|_| ApiError::invalid("invalid request header"))?;
    if values.next().is_some() {
        return Err(ApiError::invalid("ambiguous request header"));
    }
    Ok(result)
}

async fn authenticate(
    State(app): State<Arc<App>>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let credentials = match &app.access {
        Access::Local(client) => {
            request.extensions_mut().insert(Client(client.clone()));
            return Ok(next.run(request).await);
        }
        Access::Bearer(credentials) => credentials,
    };
    let supplied = single(request.headers(), header::AUTHORIZATION)?
        .and_then(|authorization| authorization.split_once(' '))
        .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer") && valid_token(token))
        .map(|(_, token)| token)
        .ok_or_else(ApiError::unauthenticated)?;
    let mut client = None;
    for (name, token) in credentials {
        if bool::from(token.as_bytes().ct_eq(supplied.as_bytes())) {
            client = Some(Client(name.clone()));
        }
    }
    request
        .extensions_mut()
        .insert(client.ok_or_else(ApiError::unauthenticated)?);
    Ok(next.run(request).await)
}

fn check_request(app: &App, request: &Request) -> Result<(), ApiError> {
    if single(request.headers(), header::HOST)? != Some(app.authority.as_str())
        || request
            .uri()
            .authority()
            .is_some_and(|authority| authority.as_str() != app.authority)
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "invalid_host",
            "use the configured loopback address",
        ));
    }
    if single(request.headers(), header::ORIGIN)?.is_some_and(|origin| origin != app.origin)
        || single(request.headers(), HeaderName::from_static("sec-fetch-site"))?
            .is_some_and(|site| site != "same-origin" && site != "none")
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "cross_origin",
            "cross-origin requests are not allowed",
        ));
    }
    Ok(())
}

async fn request_guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let mut response = match check_request(&app, &request) {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"));
    response
}
