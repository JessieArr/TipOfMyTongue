use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::TempDir;
use tomt::format::{Change, ConflictStatus, Revision, Source, append_revision};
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

fn edit_fact(clones: &Clones, side: &str, resource: u32, assertion: &str) {
    let path = clones.0.path().join(side).join("project.jsonl");
    let input = fs::read_to_string(path).unwrap();
    let source = Source::parse(&input).unwrap();
    let mut edit = source
        .revisions()
        .iter()
        .find(|row| row.revision.resource_id == id(resource))
        .unwrap()
        .revision
        .clone();
    edit.parents = vec![edit.revision_id];
    if let Change::Fact {
        assertion: text, ..
    } = &mut edit.change
    {
        *text = assertion.into();
    }
    clones.append(side, "project.jsonl", A, edit);
}

fn revise_conflict(clones: &Clones, side: &str, writer: u32, revision_id: u32) {
    let source = Source::parse(MULTI).unwrap();
    let mut next = source.revisions().last().unwrap().revision.clone();
    assert_eq!(next.revision_id, id(0x207));
    next.parents = vec![next.revision_id];
    next.revision_id = id(revision_id);
    if let Change::Conflict {
        status, resolution, ..
    } = &mut next.change
    {
        *status = ConflictStatus::Resolved;
        *resolution = Some(format!("Reviewed by {side}"));
    }
    clones.append(side, "multi.jsonl", writer, next);
}

#[test]
fn independent_fact_edits_merge_and_preserve_cross_source_links() {
    let clones = Clones::new();
    edit_fact(&clones, "left", 0x102, "The release notes moved.");
    edit_fact(&clones, "right", 0x105, "Offline help was removed.");
    revise_conflict(&clones, "right", B, 0x403);
    clones.clean_merge();

    let bytes = clones.read("project.jsonl");
    assert!(bytes.contains("The release notes moved."));
    assert!(bytes.contains("Offline help was removed."));
    let project = Source::parse(&bytes).unwrap();
    assert_eq!(project.revisions().len(), 4);
    let multi = Source::parse(&clones.read("multi.jsonl")).unwrap();
    assert_eq!(multi.heads()[&id(0x107)], [id(0x403)]);
    let resolved = multi.revisions().last().unwrap();
    assert_eq!(resolved.installation_id, id(B));
    let Change::Conflict {
        members, status, ..
    } = &resolved.revision.change
    else {
        panic!("expected conflict");
    };
    assert_eq!(*status, ConflictStatus::Resolved);
    assert_eq!(members[0].source_id, project.header().source_id);
    assert!(project.heads().contains_key(&members[0].fact_id));
    assert_eq!(members[1].source_id, multi.header().source_id);
    assert!(multi.heads().contains_key(&members[1].fact_id));
}

#[test]
fn concurrent_edits_to_one_fact_require_a_git_resolution() {
    let clones = Clones::new();
    edit_fact(&clones, "left", 0x103, "Uses port 3000.");
    edit_fact(&clones, "right", 0x103, "Uses port 3001.");
    assert_eq!(clones.merge().status.code(), Some(1));
    let merged = clones.read("project.jsonl");
    assert!(
        Source::parse(&merged)
            .unwrap_err()
            .to_string()
            .contains("Git conflict marker")
    );
    let left = clones.0.path().join("left");
    let ours = ok(&left, &["show", ":2:project.jsonl"]);
    let resolved = ours.replace("Uses port 3000.", "Port is configurable.");
    fs::write(left.join("project.jsonl"), &resolved).unwrap();
    Clones::commit(&left, "Resolve the fact in Git");
    let source = Source::parse(&resolved).unwrap();
    assert_eq!(source.heads()[&id(0x103)].len(), 1);
    assert_eq!(source.revisions().len(), 4);
}

#[test]
fn concurrent_conflict_revisions_can_still_be_joined() {
    let clones = Clones::new();
    revise_conflict(&clones, "left", A, 0x401);
    revise_conflict(&clones, "right", B, 0x402);
    // Both branches append at the end; Git may leave a textual conflict.
    let result = clones.merge();
    let mut merged = clones.read("multi.jsonl");
    if !result.status.success() {
        let left = clones.0.path().join("left");
        let ours = ok(&left, &["show", ":2:multi.jsonl"]);
        let theirs = ok(&left, &["show", ":3:multi.jsonl"]);
        let marker = format!(
            "{{\"record\":\"installation\",\"installation_id\":\"{}\"}}",
            id(B)
        );
        merged = format!("{ours}{}", &theirs[theirs.find(&marker).unwrap()..]);
    }
    let source = Source::parse(&merged).unwrap();
    assert_eq!(source.heads()[&id(0x107)], [id(0x401), id(0x402)]);
    let mut joined = source.revisions().last().unwrap().revision.clone();
    joined.parents = source.heads()[&id(0x107)].clone();
    joined.revision_id = id(0x403);
    let joined = append_revision(&merged, id(B), joined).unwrap();
    assert_eq!(
        Source::parse(&joined).unwrap().heads()[&id(0x107)],
        [id(0x403)]
    );
}
