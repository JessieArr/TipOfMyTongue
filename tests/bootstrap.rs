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
    let installation = first.installation_id();
    drop(first);

    let second = Service::open(Config::bootstrap(path).unwrap()).unwrap();
    assert_eq!(second.installation_id(), installation);
    assert_eq!(
        fs::read_to_string(path.join("memory.jsonl")).unwrap(),
        memory
    );
    drop(second);

    // A previously registered file going missing is not license to invent new history.
    fs::remove_file(path.join("memory.jsonl")).unwrap();
    let mut third = Service::open(Config::bootstrap(path).unwrap()).unwrap();
    assert!(
        matches!(third.reconcile().as_slice(), [SourceEvent::Unavailable { source_id: id, .. }] if *id == source_id)
    );
    assert!(!path.join("memory.jsonl").exists());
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
    assert!(!external.path().join("source-id").exists());
    fs::remove_file(path.join(".tomt")).unwrap();
    Config::bootstrap(path).unwrap();
    for name in [".tomt", ".tomt/source-id"] {
        let mode = fs::metadata(path.join(name)).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
}
