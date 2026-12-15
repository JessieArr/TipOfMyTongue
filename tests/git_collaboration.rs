use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::TempDir;
use tomt::format::{Change, ConflictStatus, ResourceKind, Revision, Source, append_revision};
use uuid::Uuid;

const PROJECT: &str = include_str!("fixtures/project.jsonl");
const MULTI: &str = include_str!("fixtures/multi-project.jsonl");
const A: u32 = 0x10;
const B: u32 = 0x70;

fn id(n: u32) -> Uuid {
    Uuid::from_fields(n, 0, 0x4000, &[0x80, 0, 0, 0, 0, 0, 0, 0])
}

fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join(".no-global-config"))
        .env("LC_ALL", "C")
        .args([
            "-c",
            "user.name=Format Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .output()
        .expect("Git must be installed for the collaboration tests")
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let result = git(dir, args);
    assert!(
        result.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

struct Clones(TempDir);

impl Clones {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        ok(dir, &["init", "--template=", "-b", "main", "base"]);
        let base = dir.join("base");
        fs::write(base.join("project.jsonl"), PROJECT).unwrap();
        fs::write(base.join("multi.jsonl"), MULTI).unwrap();
        Self::commit(&base, "seed sources");
        ok(dir, &["clone", "--template=", "base", "left"]);
        ok(dir, &["clone", "--template=", "base", "right"]);
        Self(temp)
    }

    fn append(&self, clone: &str, file: &str, writer: u32, revision: Revision) {
        let path = self.0.path().join(clone).join(file);
        let input = fs::read_to_string(&path).unwrap();
        fs::write(path, append_revision(&input, id(writer), revision).unwrap()).unwrap();
    }

    fn commit(dir: &Path, message: &str) {
        ok(dir, &["add", "--", "project.jsonl", "multi.jsonl"]);
        ok(dir, &["commit", "-m", message]);
    }

    fn merge(&self) -> Output {
        let left = self.0.path().join("left");
        Self::commit(&left, "left changes");
        Self::commit(&self.0.path().join("right"), "right changes");
        ok(&left, &["fetch", "../right", "main"]);
        git(&left, &["merge", "--no-edit", "FETCH_HEAD"])
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.path().join("left").join(file)).unwrap()
    }

    fn clean_merge(&self) {
        let result = self.merge();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

fn fact(resource: u32, revision: u32, parents: &[u32], assertion: &str) -> Revision {
    Revision {
        resource_id: id(resource),
        revision_id: id(revision),
        parents: parents.iter().copied().map(id).collect(),
        created_at: "2026-01-01T00:00:00Z".parse().unwrap(),
        // Deliberately equal timestamps: ancestry alone chooses the heads.
        revised_at: "2026-01-01T00:00:00Z".parse().unwrap(),
        change: Change::Fact {
            assertion: assertion.into(),
            tags: vec![],
            recorded_by: None,
            provenance: vec![tomt::format::Provenance::Person {
                name: "Casey".into(),
            }],
        },
    }
}

fn check_owner(source: &Source, revision: u32, installation: u32) {
    let row = source
        .revisions()
        .iter()
        .find(|row| row.revision.revision_id == id(revision))
        .unwrap();
    assert_eq!(row.installation_id, id(installation));
}

#[test]
fn independent_additions_to_established_sections_merge_with_cross_source_conflict() {
    let clones = Clones::new();
    clones.append(
        "left",
        "project.jsonl",
        A,
        fact(0x301, 0x401, &[], "Support accepts email."),
    );
    clones.append(
        "right",
        "project.jsonl",
        B,
        fact(0x302, 0x402, &[], "Nightly builds are available."),
    );
    let initial = Source::parse(MULTI).unwrap();
    // The second installation revises the conflict without touching member facts.
    let mut resolved = initial.revisions().last().unwrap().revision.clone();
    assert_eq!(resolved.revision_id, id(0x207));
    resolved.parents = vec![resolved.revision_id];
    resolved.revision_id = id(0x403);
    if let Change::Conflict {
        status, resolution, ..
    } = &mut resolved.change
    {
        *status = ConflictStatus::Resolved;
        *resolution = Some("Integration tests override the default port.".into());
    } else {
        panic!("fixture must end with a conflict");
    }
    clones.append("right", "multi.jsonl", B, resolved);
    clones.clean_merge();

    let project = Source::parse(&clones.read("project.jsonl")).unwrap();
    assert_eq!(project.revisions().len(), 6);
    check_owner(&project, 0x401, A);
    check_owner(&project, 0x402, B);
    let conflict = Source::parse(&clones.read("multi.jsonl")).unwrap();
    check_owner(&conflict, 0x207, A);
    check_owner(&conflict, 0x403, B);
    assert_eq!(conflict.heads()[&id(0x107)], [id(0x403)]);
    let Change::Conflict {
        members, status, ..
    } = &conflict.revisions().last().unwrap().revision.change
    else {
        panic!("expected conflict");
    };
    assert_eq!(*status, ConflictStatus::Resolved);
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].source_id, project.header().source_id);
    assert_eq!(project.heads()[&members[0].fact_id], [id(0x203)]);
    assert_eq!(members[1].source_id, conflict.header().source_id);
    assert_eq!(conflict.heads()[&members[1].fact_id], [id(0x206)]);
}

#[test]
fn new_sections_in_same_gap_require_lossless_textual_repair() {
    let clones = Clones::new();
    clones.append(
        "left",
        "project.jsonl",
        0x20,
        fact(0x301, 0x401, &[], "Left fact."),
    );
    clones.append(
        "right",
        "project.jsonl",
        0x30,
        fact(0x302, 0x402, &[], "Right fact."),
    );
    assert_eq!(clones.merge().status.code(), Some(1));
    assert!(
        Source::parse(&clones.read("project.jsonl"))
            .unwrap_err()
            .to_string()
            .contains("Git conflict marker")
    );

    // Use Git's two complete staged versions rather than trusting conflict hunk boundaries.
    let left = clones.0.path().join("left");
    let ours = ok(&left, &["show", ":2:project.jsonl"]);
    let theirs = ok(&left, &["show", ":3:project.jsonl"]);
    let next = format!(
        "{{\"record\":\"installation\",\"installation_id\":\"{}\"}}",
        id(0x40)
    );
    let right_marker = format!(
        "{{\"record\":\"installation\",\"installation_id\":\"{}\"}}",
        id(0x30)
    );
    let new_section = &theirs[theirs.find(&right_marker).unwrap()..theirs.find(&next).unwrap()];
    let repaired = ours.replacen(&next, &format!("{new_section}{next}"), 1);
    let source = Source::parse(&repaired).unwrap();
    assert_eq!(source.revisions().len(), 6);
    check_owner(&source, 0x401, 0x20);
    check_owner(&source, 0x402, 0x30);
    fs::write(left.join("project.jsonl"), &repaired).unwrap();
    Clones::commit(&left, "preserve both new sections");
    assert_eq!(ok(&left, &["show", "HEAD:project.jsonl"]), repaired);
}

#[test]
fn concurrent_fact_edits_stay_competing_until_joined() {
    let clones = Clones::new();
    clones.append(
        "left",
        "project.jsonl",
        A,
        fact(0x103, 0x401, &[0x203], "Uses port 3000."),
    );
    clones.append(
        "right",
        "project.jsonl",
        B,
        fact(0x103, 0x402, &[0x203], "Uses port 3001."),
    );
    clones.clean_merge();
    let merged = clones.read("project.jsonl");
    let source = Source::parse(&merged).unwrap();
    assert_eq!(source.heads()[&id(0x103)], [id(0x401), id(0x402)]);
    let joined = append_revision(
        &merged,
        id(A),
        fact(0x103, 0x403, &[0x401, 0x402], "Port is configurable."),
    )
    .unwrap();
    assert_eq!(
        Source::parse(&joined).unwrap().heads()[&id(0x103)],
        [id(0x403)]
    );
}

#[test]
fn deletion_racing_edit_is_preserved_and_can_be_chosen_in_review() {
    let clones = Clones::new();
    clones.append(
        "left",
        "project.jsonl",
        A,
        fact(0x103, 0x401, &[0x203], "Uses port 3000."),
    );
    let mut deletion = fact(0x103, 0x402, &[0x203], "unused");
    deletion.change = Change::Tombstone {
        resource_kind: ResourceKind::Fact,
    };
    clones.append("right", "project.jsonl", B, deletion);
    clones.clean_merge();
    let merged = clones.read("project.jsonl");
    let source = Source::parse(&merged).unwrap();
    assert_eq!(source.heads()[&id(0x103)], [id(0x401), id(0x402)]);
    let is_deleted = |source: &Source, revision| {
        source
            .revisions()
            .iter()
            .find(|row| row.revision.revision_id == id(revision))
            .unwrap()
            .revision
            .change
            .is_tombstone()
    };
    assert!(!is_deleted(&source, 0x401));
    assert!(is_deleted(&source, 0x402));
    assert_eq!(clones.read("multi.jsonl"), MULTI);
    let mut resolution = fact(0x103, 0x403, &[0x401, 0x402], "unused");
    resolution.change = Change::Tombstone {
        resource_kind: ResourceKind::Fact,
    };
    let joined = append_revision(&merged, id(B), resolution).unwrap();
    let source = Source::parse(&joined).unwrap();
    assert_eq!(source.heads()[&id(0x103)], [id(0x403)]);
    assert!(is_deleted(&source, 0x403));
}
