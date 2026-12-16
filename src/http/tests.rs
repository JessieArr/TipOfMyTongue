use super::*;
use crate::format::Source;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request},
};
use serde_json::{Value, json};
use std::fs;
use tempfile::TempDir;
use tower::ServiceExt;
use uuid::Uuid;

const AUTHORITY: &str = "127.0.0.1:8765";
const ALL: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LIMITED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const WRITER: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

struct World {
    dir: TempDir,
    router: Router,
}
fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}
fn path(source: u128, collection: &str) -> String {
    format!("/api/v1/sources/{}/{collection}", id(source))
}
fn item(source: u128, collection: &str, receipt: &Value) -> String {
    format!(
        "{}/{}",
        path(source, collection),
        receipt["resource_id"].as_str().unwrap()
    )
}
fn fact(assertion: &str) -> Value {
    json!({"kind":"fact","assertion":assertion,"provenance":[{"kind":"person","name":"Example Author"}]})
}
fn member(receipt: &Value) -> Value {
    json!({"source_id": receipt["source_id"], "fact_id": receipt["resource_id"]})
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (n, source_type, identifier) in [
            (1, "project", "app"),
            (2, "project", "worker"),
            (3, "personal", "private-source"),
        ] {
            let header = json!({"record":"source", "version":1, "source_id":id(n), "source_type":source_type, "identifier":identifier});
            fs::write(dir.path().join(format!("{n}.jsonl")), format!("{header}\n")).unwrap();
        }
        let config = json!({"state_dir":"state", "sources":(1..=3).map(|n| json!({"source_id": id(n), "path": format!("{n}.jsonl")})).collect::<Vec<_>>(),
            "clients": {"all":{"read":[id(1),id(2),id(3)],"write":[id(1),id(2),id(3)]}, "limited":{"read":[id(1),id(2)],"write":[id(1),id(2)]}, "writer":{"write":[id(2)]}}});
        let config_path = dir.path().join("config.json");
        fs::write(&config_path, config.to_string()).unwrap();
        let service = Service::open(Config::load(&config_path).unwrap()).unwrap();
        let credentials = [("all", ALL), ("limited", LIMITED), ("writer", WRITER)]
            .into_iter()
            .map(|(name, token)| (name.to_owned(), token.to_owned()))
            .collect();
        Self {
            dir,
            router: router(app(
                service,
                AUTHORITY.parse().unwrap(),
                Access::Bearer(credentials),
            )),
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, AUTHORITY)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let body = if body.is_null() {
            Body::empty()
        } else {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        };
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            panic!(
                "expected JSON, got {status}: {}",
                String::from_utf8_lossy(&bytes)
            )
        });
        (status, value)
    }

    async fn create(&self, source: u128, collection: &str, token: &str, snapshot: Value) -> Value {
        let (status, body) = self
            .send(
                Method::POST,
                &path(source, collection),
                token,
                json!({"snapshot":snapshot}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body
    }
}

#[tokio::test]
async fn embedding_model_management_is_separate_from_memory_grants() {
    let world = World::new();
    let (status, body) = world
        .send(Method::GET, "/api/v1/models", ALL, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["can_manage"], false);
    assert_eq!(body["models"][0]["id"], "bge-small-en-v1.5");
    assert_eq!(body["models"][1]["id"], "potion-base-8m");
    let (status, _) = world
        .send(
            Method::POST,
            "/api/v1/models",
            ALL,
            json!({"model":"potion-base-8m"}),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = world
        .send(
            Method::GET,
            "/api/v1/models/potion-base-8m/download",
            ALL,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn retrieval_falls_back_while_ollama_indexes_and_when_it_fails() {
    let indexing = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let down = Arc::new(AtomicBool::new(false));
    let upstream = Router::new().route(
        "/api/embed",
        axum::routing::post({
            let (indexing, release, down) = (indexing.clone(), release.clone(), down.clone());
            move |axum::Json(request): axum::Json<Value>| {
                let (indexing, release, down) = (indexing.clone(), release.clone(), down.clone());
                async move {
                    assert_eq!(request["model"], "fixture");
                    if down.load(Ordering::Relaxed) {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    let inputs = request["input"].as_array().unwrap();
                    if inputs.len() > 1 {
                        indexing.notify_one();
                        release.notified().await;
                    }
                    let vectors: Vec<_> = inputs
                        .iter()
                        .map(|input| {
                            let text = input.as_str().unwrap();
                            if text.contains("8080") || text == "Which socket should I bind?" {
                                [1.0, 0.0]
                            } else {
                                [0.0, 1.0]
                            }
                        })
                        .collect();
                    axum::Json(json!({"embeddings": vectors})).into_response()
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let upstream = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let bytes = include_str!("../../tests/fixtures/project.jsonl");
    let source_id = Source::parse(bytes).unwrap().header().source_id;
    fs::write(dir.path().join("source.jsonl"), bytes).unwrap();
    let config = dir.path().join("config.json");
    fs::write(&config, json!({
        "state_dir": "state",
        "sources": [{"source_id": source_id, "path": "source.jsonl"}],
        "clients": {"all": {"read": [source_id]}},
        "embeddings": {"address": address, "model": "fixture", "model_version": "v1", "dimensions": 2}
    }).to_string()).unwrap();
    let mut service = Service::open(Config::load(&config).unwrap()).unwrap();
    service.reconcile();
    let app = app(
        service,
        AUTHORITY.parse().unwrap(),
        Access::Local("all".into()),
    );
    let world = World {
        dir,
        router: router(app.clone()),
    };
    let worker = tokio::spawn(refresh_embeddings(app, Arc::new(AtomicBool::new(false))));
    let find = |prompt| {
        world.send(
            Method::POST,
            "/api/v1/retrieve",
            ALL,
            json!({"prompt":prompt}),
        )
    };
    let deadline = std::time::Duration::from_secs(5);
    tokio::time::timeout(deadline, indexing.notified())
        .await
        .unwrap();
    let (status, fallback) = tokio::time::timeout(deadline, find("8080")).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fallback["ranking"], "lexical");
    assert_eq!(fallback["groups"].as_array().unwrap().len(), 1);
    release.notify_one();
    assert!(matches!(worker.await.unwrap(), Ok(false)));
    let (_, hybrid) = find("Which socket should I bind?").await;
    assert_eq!(hybrid["ranking"], "hybrid");
    assert_eq!(hybrid["groups"], fallback["groups"]);
    down.store(true, Ordering::Relaxed);
    assert_eq!(find("8080").await.1, fallback);
    upstream.abort();
}

#[tokio::test]
async fn cross_source_crud_retrieval_review_and_redacted_history() {
    let world = World::new();
    let first = world
        .create(1, "facts", LIMITED, fact("API uses port 8080"))
        .await;
    let second = world
        .create(2, "facts", LIMITED, fact("Worker uses port 9090"))
        .await;
    let secret = world
        .create(3, "facts", ALL, fact("Private uses port 5432"))
        .await;
    let snapshot = json!({"kind":"conflict","members":[member(&first),member(&second),member(&secret)],"status":"open","reason":"Documented ports disagree"});
    let (status, denied) = world
        .send(
            Method::POST,
            &path(1, "conflicts"),
            LIMITED,
            json!({"snapshot":snapshot}),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        !denied
            .to_string()
            .contains(secret["resource_id"].as_str().unwrap())
    );
    let conflict = world.create(1, "conflicts", ALL, snapshot).await;
    let conflict_url = item(1, "conflicts", &conflict);
    let prompt = json!({"prompt":"port 8080", "filters":{"projects":["app"], "sources":[id(1)]},"fact_budget":2});
    let (status, result) = world
        .send(Method::POST, "/api/v1/retrieve", LIMITED, prompt.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["groups"][0]["matched"], member(&first));
    assert_eq!(result["facts"][1]["fact"], member(&second));
    assert_eq!(result["sources"][1]["identifier"], "worker");
    assert_eq!(
        result["facts"][0]["versions"][0]["provenance"][0]["name"],
        "Example Author"
    );
    let mut deferred_prompt = prompt.clone();
    deferred_prompt["fact_budget"] = json!(1);
    let (_, deferred) = world
        .send(Method::POST, "/api/v1/retrieve", LIMITED, deferred_prompt)
        .await;
    assert_eq!(deferred["deferred"], json!([member(&first)]));
    assert_eq!(deferred["facts"], json!([]));
    assert_eq!(deferred["conflicts"], json!([]));
    let (_, detail) = world
        .send(Method::GET, &conflict_url, LIMITED, Value::Null)
        .await;
    assert_eq!(
        detail["heads"][0]["change"]["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let filtered = format!(
        "{}?status=open&member_source_id={}&member_fact_id={}",
        path(1, "conflicts"),
        id(2),
        second["resource_id"].as_str().unwrap()
    );
    let (_, visible) = world
        .send(Method::GET, &filtered, LIMITED, Value::Null)
        .await;
    assert_eq!(visible.as_array().unwrap().len(), 1);
    let hidden = format!(
        "{}?member_source_id={}&member_fact_id={}",
        path(1, "conflicts"),
        id(3),
        secret["resource_id"].as_str().unwrap()
    );
    let (status, filtered) = world.send(Method::GET, &hidden, LIMITED, Value::Null).await;
    assert_eq!((status, filtered), (StatusCode::OK, json!([])));
    for payload in [&detail, &result, &visible] {
        let text = payload.to_string();
        assert!(
            !text.contains(secret["resource_id"].as_str().unwrap())
                && !text.contains(&id(3).to_string())
                && !text.contains("5432")
        );
    }
    let (status, resolved) = world.send(Method::PUT, &conflict_url, LIMITED, json!({"expected_heads":[conflict["revision_id"]],"snapshot":{
        "kind":"conflict", "members":[member(&first), member(&second)], "reason":"Documented ports disagree", "status":"resolved", "resolution":"Different environments"
    }})).await;
    assert_eq!(status, StatusCode::OK);
    let (_, history) = world
        .send(Method::GET, &conflict_url, ALL, Value::Null)
        .await;
    assert_eq!(
        history["heads"][0]["change"]["members"]
            .as_array()
            .unwrap()
            .len(),
        3,
        "hidden link must survive a restricted editor"
    );
    let (_, history) = world
        .send(Method::GET, &conflict_url, LIMITED, Value::Null)
        .await;
    assert_eq!(history["history"].as_array().unwrap().len(), 2);
    assert!(
        !history
            .to_string()
            .contains(secret["resource_id"].as_str().unwrap())
    );
    let (_, no_conflict) = world
        .send(Method::POST, "/api/v1/retrieve", LIMITED, prompt)
        .await;
    assert_eq!(no_conflict["conflicts"], json!([]));
    assert_eq!(no_conflict["facts"].as_array().unwrap().len(), 1);
    let (status, deletion) = world
        .send(
            Method::DELETE,
            &conflict_url,
            LIMITED,
            json!({"expected_heads":[resolved["revision_id"]]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, detail) = world
        .send(Method::GET, &conflict_url, LIMITED, Value::Null)
        .await;
    assert_eq!(detail["heads"][0]["revision_id"], deletion["revision_id"]);
    assert_eq!(detail["heads"][0]["change"]["kind"], "tombstone");
    let (_, conflicts) = world
        .send(Method::GET, &path(1, "conflicts"), LIMITED, Value::Null)
        .await;
    assert_eq!(conflicts, json!([]));
}

#[tokio::test]
async fn fact_preconditions_deletion_and_unavailable_sources() {
    let world = World::new();
    let created = world
        .create(1, "facts", LIMITED, fact("Initial data"))
        .await;
    let url = item(1, "facts", &created);
    let (status, _) = world
        .send(
            Method::PUT,
            &url,
            LIMITED,
            json!({"snapshot":fact("Missing precondition")}),
        )
        .await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
    let source_path = world.dir.path().join("1.jsonl");
    let (status, updated) = world
        .send(
            Method::PUT,
            &url,
            LIMITED,
            json!({"expected_heads":[created["revision_id"]],"snapshot":fact("Reviewed")}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, stale) = world
        .send(
            Method::PUT,
            &url,
            LIMITED,
            json!({"expected_heads":[created["revision_id"]],"snapshot":fact("Stale write")}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(stale["error"]["code"], "stale_revision");
    let (_, detail) = world.send(Method::GET, &url, LIMITED, Value::Null).await;
    assert!(detail.get("history").is_none());
    assert_eq!(detail["heads"][0]["change"]["assertion"], "Reviewed");
    let (status, _) = world
        .send(
            Method::DELETE,
            &url,
            LIMITED,
            json!({"expected_heads":[updated["revision_id"]]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, result) = world
        .send(
            Method::POST,
            "/api/v1/retrieve",
            LIMITED,
            json!({"prompt":"Reviewed"}),
        )
        .await;
    assert_eq!(result["groups"], json!([]));
    fs::write(&source_path, "<<<<<<< HEAD\n").unwrap();
    let (status, unavailable) = world.send(Method::GET, &url, LIMITED, Value::Null).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(unavailable["error"]["code"], "source_unavailable");
    let (_, result) = world
        .send(
            Method::POST,
            "/api/v1/retrieve",
            LIMITED,
            json!({"prompt":"Reviewed"}),
        )
        .await;
    assert_eq!(result["unavailable_sources"], json!([id(1)]));
}

#[tokio::test]
async fn separate_read_and_write_grants_and_loopback_only_config() {
    let world = World::new();
    let receipt = world
        .create(2, "facts", WRITER, fact("Written, not readable"))
        .await;
    assert!(receipt.get("snapshot").is_none());
    let (status, _) = world
        .send(
            Method::GET,
            &item(2, "facts", &receipt),
            WRITER,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, sources) = world
        .send(Method::GET, "/api/v1/sources", WRITER, Value::Null)
        .await;
    assert_eq!(
        sources,
        json!([{"source_id":id(2),"readable":false,"writable":true,"available":true,"metadata":null}])
    );
    let (_, result) = world
        .send(
            Method::POST,
            "/api/v1/retrieve",
            WRITER,
            json!({"prompt":"Written"}),
        )
        .await;
    assert_eq!(result["facts"], json!([]));
    let config_path = world.dir.path().join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    config["listen"] = json!("0.0.0.0:8765");
    fs::write(&config_path, config.to_string()).unwrap();
    assert!(
        Config::load(&config_path)
            .unwrap_err()
            .to_string()
            .contains("loopback")
    );
}

#[tokio::test]
async fn browser_requests_require_host_origin_bearer_and_json() {
    let world = World::new();
    let target = path(1, "facts");
    let payload = json!({"snapshot":fact("Not from a hostile site")}).to_string();
    async fn send(world: &World, request: Request<Body>) -> Response {
        world.router.clone().oneshot(request).await.unwrap()
    }
    let bearer = format!("Bearer {LIMITED}");
    for (host, origin, fetch_site) in [
        ("evil.test:8765", None, None),
        (AUTHORITY, Some("http://evil.test"), None),
        (AUTHORITY, Some("null"), None),
        (AUTHORITY, None, Some("cross-site")),
        (AUTHORITY, None, Some("same-site")),
    ] {
        let mut request = Request::post(&target)
            .header(header::HOST, host)
            .header(header::AUTHORIZATION, &bearer)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        if let Some(site) = fetch_site {
            request = request.header("sec-fetch-site", site);
        }
        let response = send(&world, request.body(Body::from(payload.clone())).unwrap()).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(
            !response
                .headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        );
    }
    let no_auth = Request::post(format!("{target}?token={LIMITED}"))
        .header(header::HOST, AUTHORITY)
        .header(header::COOKIE, format!("token={LIMITED}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.clone()))
        .unwrap();
    assert_eq!(
        send(&world, no_auth).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let form = Request::post(&target)
        .header(header::HOST, AUTHORITY)
        .header(header::AUTHORIZATION, &bearer)
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from(payload.clone()))
        .unwrap();
    assert_eq!(
        send(&world, form).await.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let preflight = Request::builder()
        .method(Method::OPTIONS)
        .uri(&target)
        .header(header::HOST, AUTHORITY)
        .header(header::ORIGIN, "http://evil.test")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&world, preflight).await.status(),
        StatusCode::FORBIDDEN
    );
    let (_, before) = world.send(Method::GET, &target, LIMITED, Value::Null).await;
    assert_eq!(before, json!([]));
    let same_origin = Request::post(&target)
        .header(header::HOST, AUTHORITY)
        .header(header::ORIGIN, format!("http://{AUTHORITY}"))
        .header("sec-fetch-site", "same-origin")
        .header(header::AUTHORIZATION, &bearer)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload))
        .unwrap();
    assert_eq!(
        send(&world, same_origin).await.status(),
        StatusCode::CREATED
    );
    let home = send(
        &world,
        Request::get("/")
            .header(header::HOST, AUTHORITY)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(home.status(), StatusCode::OK);
    assert_eq!(home.headers()[header::CACHE_CONTROL], "no-store");
    assert!(
        home.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    let html = to_bytes(home.into_body(), 65_536).await.unwrap();
    assert!(String::from_utf8_lossy(&html).contains("/app.js"));
}

#[tokio::test]
async fn default_workspace_reads_and_writes_without_auth_but_blocks_cross_origin() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::bootstrap(dir.path()).unwrap();
    let caller = config.prepare_http().unwrap().unwrap();
    let mut service = Service::open(config).unwrap();
    let sources = service.source_access(&caller).unwrap();
    let path = format!("/api/v1/sources/{}/facts", sources[0].source_id);
    let router = router(app(
        service,
        AUTHORITY.parse().unwrap(),
        Access::Local(caller),
    ));
    let send = |method: Method, path: &str, origin: Option<&str>, body: Value| {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, AUTHORITY);
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        let body = if body.is_null() {
            Body::empty()
        } else {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        };
        router.clone().oneshot(request.body(body).unwrap())
    };
    let home = send(Method::GET, "/", None, Value::Null).await.unwrap();
    assert_eq!(home.status(), StatusCode::OK);
    let html = to_bytes(home.into_body(), 16384).await.unwrap();
    let html = std::str::from_utf8(&html).unwrap();
    assert!(html.contains("aria-controls=\"fact-composer\""));
    assert!(html.find("id=\"add-fact\"").unwrap() < html.find("id=\"search-title\"").unwrap());
    let new_fact = json!({"snapshot": fact("Local fact")});
    let blocked = send(
        Method::POST,
        &path,
        Some("https://unrelated.example"),
        new_fact.clone(),
    )
    .await
    .unwrap();
    assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
    assert!(
        !blocked
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
    );
    let form = Request::post(&path)
        .header(header::HOST, AUTHORITY)
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from(new_fact.to_string()))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(form).await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let create = send(
        Method::POST,
        &path,
        Some(&format!("http://{AUTHORITY}")),
        new_fact,
    )
    .await
    .unwrap();
    assert_eq!(create.status(), StatusCode::CREATED);
    let receipt: Value =
        serde_json::from_slice(&to_bytes(create.into_body(), 16384).await.unwrap()).unwrap();
    let catalog = send(
        Method::GET,
        &format!("{path}?include_deleted=false"),
        None,
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(catalog.status(), StatusCode::OK);
    let facts: Value =
        serde_json::from_slice(&to_bytes(catalog.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(facts[0]["resource_id"], receipt["resource_id"]);
    assert_eq!(facts[0]["heads"][0]["change"]["assertion"], "Local fact");
    let item = format!("{path}/{}", receipt["resource_id"].as_str().unwrap());
    let update = send(
        Method::PUT,
        &item,
        None,
        json!({"expected_heads":[receipt["revision_id"]], "snapshot":fact("Edited locally")}),
    )
    .await
    .unwrap();
    assert_eq!(update.status(), StatusCode::OK);
    let detail = send(Method::GET, &item, None, Value::Null).await.unwrap();
    assert_eq!(detail.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(detail.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(body["heads"][0]["change"]["assertion"], "Edited locally");
    assert!(body.get("history").is_none());

    let tags = format!("/api/v1/sources/{}/tags", sources[0].source_id);
    let release = format!("{tags}/release");
    let deployment = format!("{tags}/deployment");
    let mut snapshot = fact("Tagged locally");
    snapshot["tags"] = json!(["release"]);
    let update = json!({"expected_heads":[body["heads"][0]["revision_id"]], "snapshot":snapshot});
    let unknown = send(Method::PUT, &item, None, update.clone())
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let error: Value =
        serde_json::from_slice(&to_bytes(unknown.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(error["error"]["code"], "unknown_tag");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Create it before")
    );
    assert_eq!(
        send(Method::POST, &tags, None, json!({"tag_name":"release"}))
            .await
            .unwrap()
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(
        send(Method::GET, &release, None, Value::Null)
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        send(Method::PUT, &item, None, update)
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        send(Method::DELETE, &release, None, Value::Null)
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        send(
            Method::PUT,
            &release,
            None,
            json!({"tag_name":"deployment"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    let response = send(Method::GET, &tags, None, Value::Null).await.unwrap();
    let listed: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(listed, json!([{"tag_name":"deployment"}]));
    let memory_file = dir.path().join("memory.jsonl");
    let memory = fs::read_to_string(&memory_file).unwrap();
    let lines: Vec<_> = memory.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[1].starts_with("{\"assertion\":\"Tagged locally\",\"provenance\":"));
    assert!(lines[1].ends_with("\"tags\":[\"deployment\"]}"));
    assert_eq!(lines[2], "{\"section\":\"tags\"}");
    assert_eq!(lines[3], "{\"tag_name\":\"deployment\"}");
    let detail = send(Method::GET, &item, None, Value::Null).await.unwrap();
    let body: Value =
        serde_json::from_slice(&to_bytes(detail.into_body(), 16384).await.unwrap()).unwrap();
    let delete = json!({"expected_heads":[body["heads"][0]["revision_id"]]});
    assert_eq!(
        send(Method::DELETE, &item, None, delete)
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        send(Method::DELETE, &deployment, None, Value::Null)
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(fs::read_to_string(memory_file).unwrap().lines().count(), 1);
}

#[test]
fn http_config_preserves_token_mode_and_requires_an_unambiguous_local_profile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut input = json!({ "state_dir": "state", "sources": [], "clients": { "reader": {"token_env": "TOMT_READER"} } });
    let prepare = |body: &Value| {
        fs::write(&path, body.to_string()).unwrap();
        Config::load(&path).unwrap().prepare_http()
    };
    assert_eq!(
        prepare(&input).unwrap(),
        None,
        "existing token configs must stay protected"
    );
    input["auth"] = json!("none");
    assert!(prepare(&input).is_err());
    input["clients"] = json!({"reader": {}, "editor": {}});
    assert!(prepare(&input).is_err());
    input["anonymous_client"] = json!("reader");
    assert_eq!(prepare(&input).unwrap().as_deref(), Some("reader"));
    input.as_object_mut().unwrap().remove("anonymous_client");
    input["auth"] = json!("bearer");
    assert!(prepare(&input).is_err());
}
