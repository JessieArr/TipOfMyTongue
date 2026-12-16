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
fn reads_all_source_types_as_v1() {
    for (input, source_type, count) in [
        (PERSONAL, SourceType::Personal, 1),
        (PROJECT, SourceType::Project, 4),
        (MULTI, SourceType::MultiProject, 2),
        (GENERIC, SourceType::Generic, 0),
    ] {
        let source = Source::parse(input).unwrap();
        assert_eq!(source.header().version, 1);
        assert_eq!(source.header().source_type, source_type);
        assert_eq!(source.revisions().len(), count);
    }
}

#[test]
fn flat_facts_require_registered_tag_records_and_strict_fields() {
    let mut rows = records(PERSONAL);
    assert_eq!(rows[2], json!({"section":"tags"}));
    assert_eq!(rows[3], json!({"tag_name":"writing"}));
    invalid_records(&rows[..2], 2, "create the tag before using it");
    rows.push(rows[3].clone());
    invalid_records(&rows, 5, "duplicate tag_name");
    rows.pop();
    rows[3] = json!({"name":"writing"});
    invalid_records(&rows, 4, "unknown field `name`");
    rows[3] = json!({"tag_name":"writing"});
    for key in ["revision_id", "recorded_by", "record", "parents"] {
        let mut invalid = rows.clone();
        invalid[1][key] = json!("no longer supported");
        invalid_records(&invalid, 2, &format!("unknown field `{key}`"));
    }
}

#[test]
fn rejects_old_layout_and_other_versions() {
    invalid("", 1, "missing source header");
    invalid(
        "{\"record\":\"source\",\"version\":2,\"future_field\":true}",
        1,
        "unsupported source version 2",
    );
    let mut old = records(GENERIC);
    old.push(json!({"record":"installation", "installation_id":Uuid::from_u128(1)}));
    invalid_records(&old, 2, "unknown field `installation_id`");
    let mut misplaced = records(MULTI);
    let mut revision = misplaced[4].clone();
    revision["change"] = json!({"kind":"fact", "assertion":"old shape", "provenance":[{"kind":"person", "name":"Casey"}]});
    misplaced[4] = revision;
    invalid_records(&misplaced, 5, "only conflict revisions");
    invalid(&format!("{PERSONAL}\n"), 5, "blank line");
    invalid(&format!("{PERSONAL}{{\n"), 5, "EOF");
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
        2,
        "unknown field",
    );
}

#[test]
fn validates_headers_and_payloads() {
    let mut rows = records(MULTI);
    rows[0]["project_keys"] = json!(["app", "app"]);
    invalid_records(&rows, 1, "distinct");
    rows[0]["project_keys"] = json!(["app", "App"]);
    rows[4]["change"]["members"] = json!([]);
    invalid_records(&rows, 5, "member references");
    rows = records(MULTI);
    rows.remove(3);
    invalid_records(&rows, 4, "outside an installation section");
    rows = records(MULTI);
    rows.insert(4, rows[3].clone());
    invalid_records(&rows, 5, "strictly increasing");
    rows = records(PERSONAL);
    rows[1]["provenance"] = json!([]);
    invalid_records(&rows, 2, "at least one provenance");
}

#[test]
fn rejects_incomplete_or_inconsistent_conflict_history() {
    let mut baseline = records(MULTI);
    let mut deletion = baseline[4].clone();
    deletion["parents"] = json!([deletion["revision_id"]]);
    deletion["revision_id"] = json!(Uuid::from_u128(700));
    deletion["change"] = json!({"kind":"tombstone", "resource_kind":"conflict"});
    baseline.push(deletion);
    let mut rows = baseline.clone();
    rows[5]["revision_id"] = rows[4]["revision_id"].clone();
    invalid_records(&rows, 6, "duplicate revision ID");
    rows = baseline.clone();
    rows[5]["parents"] = json!([rows[4]["revision_id"], rows[4]["revision_id"]]);
    invalid_records(&rows, 6, "unique");
    rows = baseline.clone();
    rows[5]["resource_id"] = json!(Uuid::from_u128(10));
    invalid_records(&rows, 6, "another resource");
    rows = baseline.clone();
    rows[5]["change"]["assertion"] = json!("invalid on a tombstone");
    invalid_records(&rows, 6, "unknown field");
    rows = baseline.clone();
    rows[5]["created_at"] = json!("2025-01-01T00:00:00Z");
    invalid_records(&rows, 6, "creation time changed");
    rows = baseline.clone();
    rows[4]["parents"] = json!([rows[5]["revision_id"]]);
    invalid_records(&rows, 5, "cyclic revision ancestry");
    rows = baseline.clone();
    rows.remove(4);
    invalid_records(&rows, 5, "missing parent");
    rows = baseline;
    rows[5]["change"] = rows[4]["change"].clone();
    rows[5]["parents"] = json!([]);
    invalid_records(&rows, 6, "multiple roots");
}

#[test]
fn appending_conflicts_preserves_existing_bytes_and_accepts_clock_skew() {
    let source = Source::parse(MULTI).unwrap();
    let root = source.revisions().last().unwrap();
    let mut edit = root.revision.clone();
    edit.parents = vec![root.revision.revision_id];
    edit.revision_id = Uuid::from_u128(700);
    edit.revised_at = "2025-12-31T23:00:00Z".parse().unwrap();
    let input = MULTI.trim_end_matches('\n').replace('\n', "\r\n");
    let output = append_revision(&input, root.installation_id, edit.clone()).unwrap();
    assert!(output.starts_with(&format!("{input}\n")));
    assert_eq!(
        Source::parse(&output).unwrap().heads()[&edit.resource_id],
        [edit.revision_id]
    );
    let inserted = append_revision(&input, Uuid::from_u128(1), edit).unwrap();
    let (_, first_section) = input.split_once("{\"section\":\"conflicts\"}\r\n").unwrap();
    assert!(inserted.ends_with(first_section));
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
            .contains("example.jsonl: line 6: unresolved Git conflict marker")
    );
}
