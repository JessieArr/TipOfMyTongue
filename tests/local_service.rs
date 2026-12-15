use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;
use tomt::{
    format::{
        Change, ConflictStatus, FactRef, Provenance, ResourceKind, Revision, Source,
        append_revision,
    },
    local::{Config, Filters, SearchResult, Service, SourceEvent, WriteError},
};
use uuid::Uuid;

const PROJECT: &str = include_str!("fixtures/project.jsonl");
const MULTI: &str = include_str!("fixtures/multi-project.jsonl");
const GENERIC: &str = include_str!("fixtures/generic.jsonl");
const PROJECT_SOURCE: u32 = 2;
const MULTI_SOURCE: u32 = 3;
const PRIVATE_SOURCE: u32 = 4;
const PORT: u32 = 0x103;
const RELATED: u32 = 0x106;
const PRIVATE_FACT: u32 = 0x110;

fn id(n: u32) -> Uuid {
    Uuid::from_fields(n, 0, 0x4000, &[0x80, 0, 0, 0, 0, 0, 0, 0])
}
fn fact(source: u32, fact: u32) -> FactRef {
    FactRef {
        source_id: id(source),
        fact_id: id(fact),
    }
}

fn rev(resource: u32, revision: u32, parents: &[u32], change: Change) -> Revision {
    Revision {
        resource_id: id(resource),
        revision_id: id(revision),
        parents: parents.iter().copied().map(id).collect(),
        created_at: "2026-01-01T00:00:00Z".parse().unwrap(),
        revised_at: "2026-01-01T00:00:00Z".parse().unwrap(),
        change,
    }
}

fn assertion(resource: u32, revision: u32, parents: &[u32], text: &str) -> Revision {
    rev(
        resource,
        revision,
        parents,
        Change::Fact {
            assertion: text.into(),
            tags: vec![],
            recorded_by: None,
            provenance: vec![Provenance::Person {
                name: "Author".into(),
            }],
        },
    )
}

fn conflict(resource: u32, revision: u32, members: Vec<FactRef>, reason: &str) -> Revision {
    rev(
        resource,
        revision,
        &[],
        Change::Conflict {
            members,
            reason: reason.into(),
            status: ConflictStatus::Open,
            resolution: None,
        },
    )
}

struct Workspace(TempDir);

impl Workspace {
    fn new() -> Self {
        let workspace = Self(tempfile::tempdir().unwrap());
        let private = append_revision(
            GENERIC,
            id(0x70),
            assertion(PRIVATE_FACT, 0x210, &[], "Private diagnostic: port 10010."),
        )
        .unwrap();
        let private = append_revision(
            &private,
            id(0x70),
            conflict(
                0x111,
                0x211,
                vec![
                    fact(PROJECT_SOURCE, PORT),
                    fact(PRIVATE_SOURCE, PRIVATE_FACT),
                ],
                "hidden-conflict",
            ),
        )
        .unwrap();
        let (prefix, root) = MULTI.trim_end().rsplit_once('\n').unwrap();
        let mut root: Value = serde_json::from_str(root).unwrap();
        root["change"]["members"]
            .as_array_mut()
            .unwrap()
            .push(json!(fact(PRIVATE_SOURCE, PRIVATE_FACT)));
        let multi = format!("{prefix}\n{root}\n");
        fs::write(workspace.path("project.jsonl"), PROJECT).unwrap();
        fs::write(workspace.path("multi.jsonl"), multi).unwrap();
        fs::write(workspace.path("private.jsonl"), private).unwrap();
        let config = json!({
            "state_dir": "state",
            "auto_local_embeddings": false,
            "sources": [
                {"source_id": id(PROJECT_SOURCE), "path": "project.jsonl"},
                {"source_id": id(MULTI_SOURCE), "path": "multi.jsonl"},
                {"source_id": id(PRIVATE_SOURCE), "path": "private.jsonl"}
            ],
            "clients": {
                "all": {"read": [id(PROJECT_SOURCE), id(MULTI_SOURCE), id(PRIVATE_SOURCE)], "write": [id(PROJECT_SOURCE), id(MULTI_SOURCE)]},
                "limited": {"read": [id(PROJECT_SOURCE), id(MULTI_SOURCE)], "write": [id(MULTI_SOURCE)]},
                "write-only": {"write": [id(PROJECT_SOURCE)]}
            }
        });
        fs::write(workspace.path("config.json"), config.to_string()).unwrap();
        workspace
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn db(&self, source: u32) -> PathBuf {
        self.path(&format!("state/index-{}.sqlite3", id(source)))
    }
    fn open(&self) -> Service {
        Service::open(Config::load(&self.path("config.json")).unwrap()).unwrap()
    }
}

fn search(service: &mut Service, client: &str, query: &str) -> SearchResult {
    service
        .search(client, query, &Filters::default(), 20)
        .unwrap()
}

#[test]
fn filters_only_initial_hits_and_authorization_precedes_conflict_expansion() {
    let workspace = Workspace::new();
    let mut service = workspace.open();
    let filters = Filters {
        sources: vec![id(PROJECT_SOURCE)],
        types: vec![tomt::format::SourceType::Project],
        projects: vec!["https://example.org/app".into()],
    };
    let result = service.search("limited", "port 8080", &filters, 2).unwrap();
    assert_eq!(result.groups.len(), 1);
    assert_eq!(result.groups[0].matched, fact(PROJECT_SOURCE, PORT));
    assert_eq!(result.facts.len(), 2);
    assert!(
        result
            .facts
            .iter()
            .any(|r| r.fact == fact(MULTI_SOURCE, RELATED))
    );
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].open_versions[0].members.len(), 2);
    let serialized = serde_json::to_string(&result).unwrap();
    assert!(!serialized.contains(&id(PRIVATE_SOURCE).to_string()));
    assert!(!serialized.contains(&id(PRIVATE_FACT).to_string()));
    assert!(!serialized.contains("hidden-conflict"));

    let all = service.search("all", "port 8080", &filters, 3).unwrap();
    assert_eq!(all.facts.len(), 3); // One fact is shared by both directly associated conflicts.
    assert_eq!(all.conflicts.len(), 2);
    let too_small = service.search("limited", "port 8080", &filters, 1).unwrap();
    assert!(
        too_small.groups.is_empty() && too_small.facts.is_empty() && too_small.conflicts.is_empty()
    );
    assert_eq!(too_small.deferred, [fact(PROJECT_SOURCE, PORT)]);

    let cross_project = Filters {
        projects: vec!["https://example.org/client".into()],
        ..Filters::default()
    };
    let result = service.search("all", "port", &cross_project, 20).unwrap();
    assert_eq!(result.groups.len(), 1);
    assert_eq!(result.groups[0].matched, fact(MULTI_SOURCE, RELATED));
    assert_eq!(
        result.conflicts.len(),
        1,
        "must not expand the related project's other conflict"
    );
    let wrong_case = Filters {
        projects: vec!["https://example.org/CLIENT".into()],
        ..Filters::default()
    };
    assert!(
        service
            .search("all", "port", &wrong_case, 20)
            .unwrap()
            .groups
            .is_empty()
    );
    assert!(search(&mut service, "write-only", "port").groups.is_empty());
    assert!(search(&mut service, "limited", "10010").groups.is_empty());
    assert!(
        search(&mut service, "all", "8080 OR 9090")
            .groups
            .is_empty(),
        "input is not raw FTS syntax"
    );
}

#[test]
fn malformed_missing_and_duplicate_sources_do_not_serve_stale_data() {
    let workspace = Workspace::new();
    let mut service = workspace.open();
    assert_eq!(search(&mut service, "limited", "8080").groups.len(), 1);
    let path = workspace.path("project.jsonl");
    fs::write(&path, "<<<<<<< HEAD\n").unwrap();
    assert!(
        matches!(service.reconcile().as_slice(), [SourceEvent::Unavailable { source_id, error }] if *source_id == id(PROJECT_SOURCE) && error.contains("Git conflict"))
    );
    let results = search(&mut service, "limited", "9090");
    assert_eq!(results.unavailable_sources, [id(PROJECT_SOURCE)]);
    assert!(!results.conflicts[0].open_versions[0].members[0].available);
    assert!(search(&mut service, "limited", "8080").groups.is_empty());
    fs::write(&path, PROJECT).unwrap();
    assert_eq!(search(&mut service, "limited", "8080").groups.len(), 1);
    let private = workspace.path("private.jsonl");
    fs::write(&private, PROJECT).unwrap();
    let events = service.reconcile();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| matches!(event, SourceEvent::Unavailable { error, .. } if error.contains("duplicate source UUID"))));
    assert!(search(&mut service, "limited", "8080").groups.is_empty());
    fs::remove_file(private).unwrap();
    let results = search(&mut service, "limited", "8080");
    assert_eq!(results.groups.len(), 1);
    assert!(
        results.unavailable_sources.is_empty(),
        "restricted missing sources must not be reported"
    );
}

#[test]
fn branches_keep_all_live_and_deletion_heads_without_indexing_ancestors() {
    let workspace = Workspace::new();
    let changed = append_revision(
        PROJECT,
        id(0x10),
        assertion(PORT, 0x601, &[0x203], "Experimental port 3000."),
    )
    .unwrap();
    let changed = append_revision(
        &changed,
        id(0x40),
        assertion(PORT, 0x602, &[0x203], "Experimental port 3001."),
    )
    .unwrap();
    let changed = append_revision(
        &changed,
        id(0x70),
        rev(
            PORT,
            0x603,
            &[0x203],
            Change::Tombstone {
                resource_kind: ResourceKind::Fact,
            },
        ),
    )
    .unwrap();
    fs::write(workspace.path("project.jsonl"), changed).unwrap();
    let mut service = workspace.open();
    assert!(search(&mut service, "all", "8080").groups.is_empty());
    let result = search(&mut service, "all", "3000");
    let matched = result
        .facts
        .iter()
        .find(|row| row.fact.fact_id == id(PORT))
        .unwrap();
    assert_eq!(
        matched
            .versions
            .iter()
            .map(|version| version.revision_id)
            .collect::<Vec<_>>(),
        [id(0x601), id(0x602)]
    );
    assert_eq!(matched.deletion_heads, [id(0x603)]);
    assert_eq!(
        result.groups[0].matching_heads,
        [id(0x601)].into_iter().collect()
    );
    service
        .write_revision(
            "all",
            id(PROJECT_SOURCE),
            rev(
                PORT,
                0x604,
                &[0x601, 0x603, 0x602],
                Change::Tombstone {
                    resource_kind: ResourceKind::Fact,
                },
            ),
        )
        .unwrap();
    assert!(search(&mut service, "all", "3000").groups.is_empty());
}

#[test]
fn writes_report_external_changes_check_grants_and_serialize_same_source() {
    let workspace = Workspace::new();
    let mut service = workspace.open();
    service.reconcile();
    let path = workspace.path("project.jsonl");
    let external = append_revision(
        PROJECT,
        id(0x70),
        assertion(PORT, 0x601, &[0x203], "External switch to port 7123."),
    )
    .unwrap();
    fs::write(&path, &external).unwrap();
    let edit = assertion(PORT, 0x602, &[0x203], "Local edit.");
    assert!(matches!(
        service.write_revision("limited", id(PROJECT_SOURCE), edit.clone()),
        Err(WriteError::Denied)
    ));
    assert!(matches!(
        service.write_revision("all", id(PROJECT_SOURCE), edit.clone()),
        Err(WriteError::ExternalChange)
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), external);
    assert!(
        matches!(service.reconcile().as_slice(), [SourceEvent::Changed { source_id }] if *source_id == id(PROJECT_SOURCE))
    );
    assert!(matches!(
        service.write_revision("all", id(PROJECT_SOURCE), edit),
        Err(WriteError::Stale)
    ));
    let link = conflict(
        0x500,
        0x501,
        vec![fact(PRIVATE_SOURCE, PRIVATE_FACT)],
        "not allowed",
    );
    assert!(matches!(
        service.write_revision("limited", id(MULTI_SOURCE), link),
        Err(WriteError::Denied)
    ));
    std::thread::scope(|scope| {
        let one = scope.spawn(|| {
            service.write_revision(
                "all",
                id(PROJECT_SOURCE),
                assertion(PORT, 0x603, &[0x601], "First local candidate."),
            )
        });
        let two = scope.spawn(|| {
            service.write_revision(
                "all",
                id(PROJECT_SOURCE),
                assertion(PORT, 0x604, &[0x601], "Second local candidate."),
            )
        });
        let (one, two) = (one.join().unwrap(), two.join().unwrap());
        assert!(matches!(
            (one, two),
            (Ok(()), Err(WriteError::Stale)) | (Err(WriteError::Stale), Ok(()))
        ));
    });
    let source = Source::parse(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(source.revisions().len(), 6);
    assert!(
        source
            .revisions()
            .iter()
            .any(|row| row.installation_id == service.installation_id())
    );
}

#[test]
fn resolving_a_conflict_removes_its_expansion_without_rewriting_members() {
    let workspace = Workspace::new();
    let mut service = workspace.open();
    let result = search(&mut service, "limited", "8080");
    assert_eq!(result.conflicts.len(), 1);
    let initial = fs::read_to_string(workspace.path("multi.jsonl")).unwrap();
    let source = Source::parse(&initial).unwrap();
    let mut resolution = source.revisions().last().unwrap().revision.clone();
    resolution.parents = vec![resolution.revision_id];
    resolution.revision_id = id(0x777);
    let Change::Conflict { status, .. } = &mut resolution.change else {
        panic!("expected conflict")
    };
    *status = ConflictStatus::Resolved;
    // A writer need not read existing links, but cannot add new restricted ones.
    service
        .write_revision("limited", id(MULTI_SOURCE), resolution)
        .unwrap();
    let result = search(&mut service, "limited", "8080");
    assert!(result.conflicts.is_empty());
    assert_eq!(result.facts.len(), 1);
    assert_eq!(
        fs::read_to_string(workspace.path("project.jsonl")).unwrap(),
        PROJECT
    );
}

#[test]
fn offline_commands_surface_search_results_and_reindex_failures() {
    let workspace = Workspace::new();
    let command = |subcommand: &str, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tomt"))
            .arg(subcommand)
            .arg(workspace.path("config.json"))
            .args(args)
            .output()
            .unwrap()
    };
    assert!(command("reindex", &[]).status.success());
    let result = command(
        "search",
        &["limited", "8080", "{\"types\":[\"project\"]}", "2"],
    );
    assert!(result.status.success());
    let json: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["groups"].as_array().unwrap().len(), 1);
    fs::remove_file(workspace.path("project.jsonl")).unwrap();
    let result = command("reindex", &[]);
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stdout).contains("\"status\":\"unavailable\""));
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join(".no-global-config"))
        .args([
            "-c",
            "user.name=Index Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn result_value(result: &SearchResult) -> Value {
    serde_json::to_value(result).unwrap()
}

#[test]
fn restart_interrupted_handoff_and_git_checkout_rebuild_from_jsonl() {
    let workspace = Workspace::new();
    let dir = workspace.0.path();
    git(dir, &["init", "--template=", "-b", "main"]);
    git(dir, &["add", "project.jsonl"]);
    git(dir, &["commit", "-m", "baseline"]);
    git(dir, &["branch", "baseline"]);
    let mut service = workspace.open();
    let baseline = result_value(&search(&mut service, "limited", "port"));
    let installation_id = service.installation_id();
    assert!(Service::open(Config::load(&workspace.path("config.json")).unwrap()).is_err());

    // Fail the index replacement after JSONL was atomically committed.
    let db = workspace.db(PROJECT_SOURCE);
    #[cfg(unix)]
    {
        fs::rename(&db, workspace.path("old.sqlite3")).unwrap();
        fs::create_dir(&db).unwrap();
        assert!(matches!(
            service.write_revision(
                "all",
                id(PROJECT_SOURCE),
                assertion(PORT, 0x601, &[0x203], "Only on port 7123.")
            ),
            Err(WriteError::Committed(_))
        ));
        assert!(search(&mut service, "limited", "8080").groups.is_empty());
        fs::remove_dir(&db).unwrap();
        // Put the pre-write projection back to simulate a restart with just an old index.
        fs::rename(workspace.path("old.sqlite3"), &db).unwrap();
    }
    #[cfg(not(unix))]
    fs::write(
        workspace.path("project.jsonl"),
        append_revision(
            PROJECT,
            installation_id,
            assertion(PORT, 0x601, &[0x203], "Only on port 7123."),
        )
        .unwrap(),
    )
    .unwrap();
    drop(service);
    git(dir, &["commit", "-am", "new revision"]);
    let mut service = workspace.open();
    assert_eq!(installation_id, service.installation_id());
    let recovered = search(&mut service, "limited", "7123");
    assert_eq!(recovered.groups.len(), 1);
    assert!(search(&mut service, "limited", "8080").groups.is_empty());
    assert_eq!(service.reindex().len(), 3);
    assert_eq!(
        result_value(&search(&mut service, "limited", "7123")),
        result_value(&recovered)
    );

    git(dir, &["checkout", "baseline"]);
    assert_eq!(
        result_value(&search(&mut service, "limited", "port")),
        baseline
    );
    assert!(search(&mut service, "limited", "7123").groups.is_empty());
    drop(service);
    fs::remove_file(db).unwrap();
    assert_eq!(
        result_value(&search(&mut workspace.open(), "limited", "port")),
        baseline
    );
}
