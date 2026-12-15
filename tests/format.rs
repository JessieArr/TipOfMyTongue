use serde_json::{Value, json};
use std::process::Command;
use tomt::format::{Change, Source, SourceType, append_revision};
use uuid::Uuid;

const PERSONAL: &str = include_str!("fixtures/personal.jsonl");
const PROJECT: &str = include_str!("fixtures/project.jsonl");
const MULTI: &str = include_str!("fixtures/multi-project.jsonl");
const GENERIC: &str = include_str!("fixtures/generic.jsonl");

fn records(input: &str) -> Vec<Value> {
    input
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn invalid(input: &str, line: usize, message: &str) {
    let error = Source::parse(input).unwrap_err();
    assert_eq!(error.line, line, "{error}");
    assert!(error.to_string().contains(message), "{error}");
}

fn invalid_records(rows: &[Value], line: usize, message: &str) {
    let input = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    invalid(&input, line, message);
}

#[test]
fn all_source_types_and_tombstone_fixture() {
    for (input, source_type, count) in [
        (PERSONAL, SourceType::Personal, 1),
        (PROJECT, SourceType::Project, 4),
        (MULTI, SourceType::MultiProject, 2),
        (GENERIC, SourceType::Generic, 2),
    ] {
        let source = Source::parse(input).unwrap();
        assert_eq!(source.header().source_type, source_type);
        assert_eq!(source.revisions().len(), count);
    }
    let source = Source::parse(GENERIC).unwrap();
    let deletion = &source.revisions()[1].revision;
    assert!(deletion.change.is_tombstone());
    assert_eq!(
        source.heads()[&deletion.resource_id],
        [deletion.revision_id]
    );
}

#[test]
fn reports_bad_lines_and_unsupported_versions() {
    invalid("", 1, "missing source header");
    invalid(
        "{\"record\":\"source\",\"version\":2,\"future_field\":true}",
        1,
        "unsupported source version 2",
    );
    invalid(&format!("{PERSONAL}\n"), 4, "blank line");
    invalid(
        &format!("{PERSONAL}<<<<<<< HEAD\n"),
        4,
        "Git conflict marker",
    );
    invalid(&format!("{PERSONAL}{{\n"), 4, "EOF");
    invalid(
        &PERSONAL.replace("\"version\":1", "\"version\":1,\"version\":1"),
        1,
        "duplicate field",
    );
    invalid(
        &PERSONAL.replace(
            "\"kind\":\"person\"",
            "\"kind\":\"person\",\"email\":\"unknown\"",
        ),
        3,
        "unknown field",
    );
}

#[test]
fn validates_headers_sections_and_snapshot_payloads() {
    let mut rows = records(MULTI);
    rows[0]["project_keys"] = json!(["app", "app"]);
    invalid_records(&rows, 1, "distinct");
    rows[0]["project_keys"] = json!(["app", "App"]);
    rows[3]["change"]["members"] = json!([]);
    invalid_records(&rows, 4, "member references");

    let mut rows = records(PERSONAL);
    rows[2]["change"]["provenance"] = json!([]);
    invalid_records(&rows, 3, "at least one provenance");
    rows.remove(1);
    invalid_records(&rows, 2, "outside an installation section");

    let mut rows = records(GENERIC);
    rows[3] = rows[1].clone();
    invalid_records(&rows, 4, "strictly increasing");
    let mut rows = records(GENERIC);
    rows[4]["change"]["assertion"] = json!("not allowed on a tombstone");
    invalid_records(&rows, 5, "unknown field");
}

#[test]
fn rejects_incomplete_or_inconsistent_history() {
    let baseline = records(GENERIC);
    let mut rows = baseline.clone();
    rows[4]["revision_id"] = rows[2]["revision_id"].clone();
    invalid_records(&rows, 5, "duplicate revision ID");
    rows = baseline.clone();
    rows[4]["parents"] = json!([rows[2]["revision_id"], rows[2]["revision_id"]]);
    invalid_records(&rows, 5, "unique");
    rows = baseline.clone();
    rows[4]["resource_id"] = json!(Uuid::from_u128(10));
    invalid_records(&rows, 5, "another resource");
    rows = baseline.clone();
    rows[4]["change"]["resource_kind"] = json!("conflict");
    invalid_records(&rows, 5, "kind changed");
    rows = baseline.clone();
    rows[4]["created_at"] = json!("2025-01-01T00:00:00Z");
    invalid_records(&rows, 5, "creation time changed");
    rows = baseline.clone();
    rows[2]["parents"] = json!([rows[4]["revision_id"]]);
    invalid_records(&rows, 3, "cyclic revision ancestry");
    rows = baseline.clone();
    rows.remove(2);
    invalid_records(&rows, 4, "missing parent");
    rows = baseline;
    rows[4]["change"] = rows[2]["change"].clone();
    rows[4]["parents"] = json!([]);
    invalid_records(&rows, 5, "multiple roots");
}

#[test]
fn appending_preserves_existing_record_bytes_and_accepts_clock_skew() {
    let source = Source::parse(PERSONAL).unwrap();
    let root = &source.revisions()[0];
    let mut edit = root.revision.clone();
    edit.parents = vec![root.revision.revision_id];
    edit.revision_id = Uuid::from_u128(700);
    edit.revised_at = "2025-12-31T23:00:00Z".parse().unwrap();
    let input = PERSONAL.trim_end_matches('\n').replace('\n', "\r\n");
    let output = append_revision(&input, root.installation_id, edit.clone()).unwrap();
    assert!(output.starts_with(&format!("{input}\n")));
    assert_eq!(
        Source::parse(&output).unwrap().heads()[&edit.resource_id],
        [edit.revision_id]
    );
    let inserted = append_revision(&input, Uuid::from_u128(1), edit).unwrap();
    assert!(inserted.ends_with(input.split_once('\n').unwrap().1));
    assert_eq!(
        Source::parse(&inserted).unwrap().revisions()[0].installation_id,
        Uuid::from_u128(1)
    );
}

#[test]
fn conflict_members_need_not_be_loadable_and_cli_reports_errors() {
    let source = Source::parse(MULTI).unwrap();
    assert!(matches!(
        source.revisions()[1].revision.change,
        Change::Conflict { .. }
    ));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("example.jsonl");
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_tomt"))
            .arg("validate")
            .arg(&path)
            .output()
            .unwrap()
    };
    std::fs::write(&path, MULTI).unwrap();
    assert!(run().status.success());
    std::fs::write(&path, format!("{MULTI}<<<<<<< HEAD\n")).unwrap();
    let result = run();
    assert_eq!(result.status.code(), Some(1));
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("example.jsonl: line 5: unresolved Git conflict marker")
    );
}
