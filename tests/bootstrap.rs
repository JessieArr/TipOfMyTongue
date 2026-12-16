use std::fs;
use tempfile::tempdir;
use tomt::{
    format::{Source, SourceType},
    local::{Config, Service, SourceEvent},
};

#[test]
fn empty_directory_bootstraps_once_and_retains_local_identity() {
    let workspace = tempdir().unwrap();
    let path = workspace.path();
    let mut first = Service::open(Config::bootstrap(path).unwrap()).unwrap();
    let memory = fs::read_to_string(path.join("memory.jsonl")).unwrap();
    let source = Source::parse(&memory).unwrap();
    assert_eq!(source.header().source_type, SourceType::Generic);
    assert!(source.revisions().is_empty());
    let source_id = source.header().source_id;
    let access = first.source_access("browser").unwrap();
    assert_eq!(access.len(), 1);
    assert_eq!(access[0].source_id, source_id);
    assert!(access[0].available && access[0].readable && access[0].writable);
    assert!(!path.join(".tomt/browser-token").exists());
    assert!(!path.join(".tomt/source-id").exists());
    let installation = first.installation_id();
    drop(first);

    let mut second = Service::open(Config::bootstrap(path).unwrap()).unwrap();
    assert_eq!(second.installation_id(), installation);
    assert_eq!(
        fs::read_to_string(path.join("memory.jsonl")).unwrap(),
        memory
    );
    second.reconcile();
    fs::remove_file(path.join("memory.jsonl")).unwrap();
    assert!(
        matches!(second.reconcile().as_slice(), [SourceEvent::Unavailable { source_id: id, .. }] if *id == source_id)
    );
    drop(second);

    // A new implicit startup ignores even a leftover pin from an older binary.
    fs::write(path.join(".tomt/source-id"), format!("{source_id}\n")).unwrap();
    let mut third = Service::open(Config::for_directory(path).unwrap()).unwrap();
    let access = third.source_access("browser").unwrap();
    assert_eq!(access.len(), 1);
    assert_ne!(access[0].source_id, source_id);
    assert!(access[0].available);
    assert_eq!(third.installation_id(), installation);
}

#[test]
fn adopts_a_valid_existing_source_without_modifying_it() {
    let workspace = tempdir().unwrap();
    let path = workspace.path();
    let fixture = include_str!("fixtures/project.jsonl");
    fs::write(path.join("memory.jsonl"), fixture).unwrap();
    let mut service = Service::open(Config::bootstrap(path).unwrap()).unwrap();
    let result = service
        .search("browser", "8080", &Default::default(), 10)
        .unwrap();
    assert_eq!(result.groups.len(), 1);
    assert_eq!(
        fs::read_to_string(path.join("memory.jsonl")).unwrap(),
        fixture
    );
}

#[test]
fn directory_config_takes_precedence_and_resolves_source_paths_locally() {
    let workspace = tempdir().unwrap();
    let path = workspace.path();
    let fixture = include_str!("fixtures/project.jsonl");
    let source_id = Source::parse(fixture).unwrap().header().source_id;
    fs::write(path.join("project.jsonl"), fixture).unwrap();
    let config_path = path.join("tomt.json");
    fs::write(&config_path, "invalid config").unwrap();
    assert!(
        Config::for_directory(path)
            .unwrap_err()
            .to_string()
            .contains("parse config")
    );
    assert!(!path.join("memory.jsonl").exists());

    fs::write(
        &config_path,
        serde_json::json!({
            "state_dir": "state",
            "auto_local_embeddings": false,
            "sources": [{"source_id": source_id, "path": "project.jsonl"}],
            "clients": {"reader": {"read": [source_id]}}
        })
        .to_string(),
    )
    .unwrap();
    let mut service = Service::open(Config::for_directory(path).unwrap()).unwrap();
    let access = service.source_access("reader").unwrap();
    assert_eq!(access.len(), 1);
    assert_eq!(access[0].source_id, source_id);
    assert!(access[0].available && access[0].readable && !access[0].writable);
    assert!(!path.join("memory.jsonl").exists());
    assert!(!path.join(".tomt").exists());
}

#[test]
fn refuses_to_overwrite_existing_invalid_memory() {
    let workspace = tempdir().unwrap();
    let path = workspace.path();
    let file = path.join("memory.jsonl");
    fs::write(&file, "existing invalid file\n").unwrap();
    assert!(
        Config::bootstrap(path)
            .unwrap_err()
            .to_string()
            .contains("cannot adopt")
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "existing invalid file\n"
    );
}

#[cfg(unix)]
#[test]
fn filesystem_state_is_private_and_symlinked_state_is_rejected() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let workspace = tempdir().unwrap();
    let external = tempdir().unwrap();
    let path = workspace.path();
    symlink(external.path(), path.join(".tomt")).unwrap();
    assert!(Config::bootstrap(path).is_err());
    assert!(!external.path().join("installation-id").exists());
    fs::remove_file(path.join(".tomt")).unwrap();
    let _service = Service::open(Config::bootstrap(path).unwrap()).unwrap();
    for name in [".tomt", ".tomt/installation-id"] {
        let mode = fs::metadata(path.join(name)).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
}
