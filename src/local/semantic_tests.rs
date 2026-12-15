use super::{Config, Filters, Ranking, Service, semantic::*};
use anyhow::{Result, ensure};
use serde_json::json;
use std::{
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

const PROJECT: &str = "00000002-0000-4000-8000-000000000000";
const MULTI: &str = "00000003-0000-4000-8000-000000000000";
const PARAPHRASE: &str = "Which socket should the service bind to?";

// Deliberately make the embedding for the exact identifier misleading. The
// fixture evaluates retrieval/ranking, not a particular model's language quality.
#[derive(Default)]
struct FixtureModel {
    seen: Mutex<Vec<String>>,
    down: AtomicBool,
}

impl EmbeddingProvider for Arc<FixtureModel> {
    fn embed(&self, inputs: &[&str], _: Duration) -> Result<Vec<Vec<f32>>> {
        ensure!(!self.down.load(Ordering::Relaxed), "provider unavailable");
        self.seen
            .lock()
            .unwrap()
            .extend(inputs.iter().map(|s| s.to_string()));
        Ok(inputs
            .iter()
            .map(|s| {
                if s.contains("8080.") || *s == PARAPHRASE {
                    vec![1.0, 0.0, 0.0]
                } else if s.contains("9090") || *s == "8080" {
                    vec![0.8, 0.6, 0.0]
                } else {
                    vec![0.0, 0.0, 1.0]
                }
            })
            .collect())
    }
}

#[test]
fn hybrid_rankings_and_cache_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project.jsonl");
    let original = include_str!("../../tests/fixtures/project.jsonl");
    fs::write(&project, original).unwrap();
    fs::write(
        dir.path().join("multi.jsonl"),
        include_str!("../../tests/fixtures/multi-project.jsonl"),
    )
    .unwrap();
    let path = dir.path().join("config.json");
    let mut config = json!({
        "state_dir": "state",
        "sources": [{"source_id": PROJECT, "path": "project.jsonl"}, {"source_id": MULTI, "path": "multi.jsonl"}],
        "clients": {"all": {"read": [PROJECT, MULTI]}, "limited": {"read": [MULTI]}},
        "embeddings": {"address": "127.0.0.1:11434", "model": "fixture", "model_version": "v1", "dimensions": 3}
    });
    let save_config = |config: &serde_json::Value| fs::write(&path, config.to_string()).unwrap();
    let model = Arc::new(FixtureModel::default());
    let open = || {
        let config = Config::load(&path).unwrap();
        let semantic =
            Semantic::with_provider(config.embeddings.as_ref().unwrap(), Box::new(model.clone()));
        let mut service = Service::open(config).unwrap();
        service.semantic = Some(Arc::new(semantic));
        assert_eq!(service.reconcile().len(), 2);
        service
    };
    let update = |service: &mut Service| {
        let semantic = service.semantic().unwrap();
        for snapshot in service.semantic_snapshots() {
            semantic.update(&snapshot, &AtomicBool::new(false)).unwrap();
        }
    };
    let search = |service: &mut Service, input| {
        service
            .search("all", input, &Filters::default(), 20)
            .unwrap()
    };
    save_config(&config);
    let mut service = open();
    assert_eq!(search(&mut service, "8080").ranking, Ranking::Lexical);
    assert!(search(&mut service, PARAPHRASE).groups.is_empty());
    let semantic = service.semantic().unwrap();
    semantic
        .update(&service.semantic_snapshots()[0], &AtomicBool::new(false))
        .unwrap();
    assert_eq!(
        search(&mut service, "8080").ranking,
        Ranking::Lexical,
        "partially indexed sources do not skew results"
    );
    update(&mut service);
    assert!(
        dir.path()
            .join("project.jsonl.tomt-vectors.sqlite3")
            .is_file()
    );
    assert!(
        dir.path()
            .join("multi.jsonl.tomt-vectors.sqlite3")
            .is_file()
    );
    let exact = search(&mut service, "8080");
    assert_eq!(exact.ranking, Ranking::Hybrid);
    assert_eq!(
        exact.groups[0].matched.source_id.to_string(),
        PROJECT,
        "lexical preserves exact identifiers despite a better semantic neighbor"
    );
    let paraphrase = search(&mut service, PARAPHRASE);
    assert_eq!(paraphrase.ranking, Ranking::Hybrid);
    assert_eq!(
        paraphrase
            .groups
            .iter()
            .map(|g| g.matched.source_id.to_string())
            .collect::<Vec<_>>(),
        [PROJECT, MULTI]
    );
    assert_eq!(
        paraphrase.groups[0].matching_heads,
        [Uuid::parse_str("00000203-0000-4000-8000-000000000000").unwrap()].into()
    );
    let filters = Filters {
        sources: vec![MULTI.parse().unwrap()],
        ..Default::default()
    };
    let filtered = service.search("all", PARAPHRASE, &filters, 20).unwrap();
    assert_eq!(filtered.groups.len(), 1);
    assert_eq!(
        filtered.facts.len(),
        2,
        "still expands readable conflict members outside filters"
    );
    let limited = service
        .search("limited", PARAPHRASE, &Filters::default(), 20)
        .unwrap();
    assert_eq!(limited.groups.len(), 1);
    assert_eq!(limited.facts.len(), 1);
    assert_eq!(limited.conflicts[0].open_versions[0].members.len(), 1);

    model.down.store(true, Ordering::Relaxed);
    let fallback = search(&mut service, "8080");
    assert_eq!(fallback.ranking, Ranking::Lexical);
    assert_eq!(fallback.groups.len(), 1);
    model.down.store(false, Ordering::Relaxed);

    // Manual corrections to source text with the same revision ID must not
    // reuse its old vector. Unchanged heads should not need to be embedded again.
    fs::write(&project, original.replace("port 8080.", "port 7070.")).unwrap();
    assert_eq!(search(&mut service, "7070").ranking, Ranking::Lexical);
    model.seen.lock().unwrap().clear();
    update(&mut service);
    assert_eq!(
        model.seen.lock().unwrap().as_slice(),
        ["The application uses port 7070."]
    );
    assert_eq!(search(&mut service, PARAPHRASE).groups.len(), 1);

    // Simulate a checkout that drops a revision. No stale hit is served before
    // or after semantic reindexing. Restart reuses the published snapshots.
    let removed = original
        .lines()
        .filter(|line| !line.contains("port 8080."))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&project, removed).unwrap();
    assert!(search(&mut service, PARAPHRASE).groups.is_empty());
    update(&mut service);
    assert_eq!(search(&mut service, PARAPHRASE).groups.len(), 1);
    drop(service);
    let mut service = open();
    model.seen.lock().unwrap().clear();
    update(&mut service);
    assert!(model.seen.lock().unwrap().is_empty());
    assert_eq!(search(&mut service, PARAPHRASE).ranking, Ranking::Hybrid);
    drop(service);

    config["embeddings"]["model_version"] = json!("v2");
    config["embedding_cache_dir"] = json!("private-cache");
    save_config(&config);
    let mut service = open();
    assert_eq!(search(&mut service, "9090").ranking, Ranking::Lexical);
    let cache_dir = dir.path().join("private-cache");
    fs::create_dir(&cache_dir).unwrap();
    let cache = cache_dir.join(format!("index-{PROJECT}.tomt-vectors.sqlite3"));
    fs::write(&cache, "unrelated file").unwrap();
    let semantic = service.semantic().unwrap();
    assert!(
        semantic
            .update(&service.semantic_snapshots()[0], &AtomicBool::new(false))
            .is_err()
    );
    assert_eq!(fs::read_to_string(&cache).unwrap(), "unrelated file");
    fs::remove_file(&cache).unwrap();
    model.seen.lock().unwrap().clear();
    update(&mut service);
    assert!(cache.is_file());
    assert_eq!(
        model.seen.lock().unwrap().len(),
        4,
        "model change re-embeds all live heads"
    );
    assert_eq!(search(&mut service, "9090").ranking, Ranking::Hybrid);

    config["embeddings"]["address"] = json!("192.0.2.1:11434");
    save_config(&config);
    assert!(Config::load(&path).is_err());
}
