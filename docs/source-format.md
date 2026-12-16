# Source file format v1

A source is a UTF-8 JSON Lines file: one JSON object per physical line, without blank lines, comments, or a byte-order mark. The writer emits compact JSON with LF endings, a final newline, and lowercase hyphenated UUIDs. The reader also accepts CRLF and a missing final newline. Object key order is not significant. Unknown fields and record variants are errors. UUIDs must be non-nil; text fields must not be blank.

```jsonl
{"record":"source","version":1,"source_id":"22222222-2222-4222-8222-222222222222","source_type":"generic","identifier":"Workspace"}
{"assertion":"Run a smoke test before tagging.","provenance":[{"kind":"person","name":"Morgan"}],"id":"11111111-1111-4111-8111-111111111111","created":"2026-01-15T10:00:00Z","updated":"2026-01-15T10:00:00Z","tags":["release"]}
{"section":"tags"}
{"tag_name":"release"}
```

## Source header

The first line requires `record: "source"`, integer `version: 1`, `source_id`, `source_type`, and `identifier`. The source UUID is independent of its path and identifier.

| `source_type` | `identifier` | `project_keys` |
| --- | --- | --- |
| `personal` | Person's name or email | Omit or leave empty |
| `project` | Exact project key, e.g. a repository URL | Omit or leave empty |
| `multi-project` | Name or slug | At least two distinct nonblank keys |
| `generic` | Name or slug | Omit or leave empty |

Project keys are compared exactly, without URL normalization. Source type does not grant or restrict access.

## Facts

Facts follow the header directly. Each is a point-in-time assertion; there is no per-fact record type. The writer emits the fields in this order:

| Field | Meaning |
| --- | --- |
| `assertion` | The recorded assertion. |
| `provenance` | Nonempty array of evidence references. |
| `id` | Stable UUID within the source. |
| `created` | When the assertion was recorded, as an RFC 3339 timestamp. |
| `updated` | When the record was last edited, in the same format. Equal to `created` on creation. |
| `tags` | Optional array of registered tag names, defaulting to empty. |

A provenance entry has `kind: "person"` with `name`, `kind: "url"` with `url`, or `kind: "code"` with `repository` and `path` and optional `commit`, `class`, and `method`. References are not fetched or verified during validation.

Edits replace a record without changing `id` or `created`; deletes remove the line. Record a later belief as a separate fact. Facts have no revisions, tombstones, or `recorded_by`; use Git for history.

## Tags

The optional `{"section":"tags"}` marker follows the facts. Each tag line is `{"tag_name":"…"}`. Names are unique within a source, nonblank, compared exactly, and cannot contain control characters. The validator checks references against the whole source. Use the [HTTP API](http-api.md#tags) or [MCP tools](mcp.md#tag-tools) to register tags before assigning them.

## Conflicts

The final optional `{"section":"conflicts"}` contains installation markers and **conflict revisions only**. A conflict and a fact cannot share an ID in a source. Installation markers are `{"record":"installation","installation_id":"…"}`, unique and sorted by full UUID. Each revision belongs to the preceding marker's installation. A clone keeps its source UUID but uses a locally stored installation UUID for writes.

A conflict revision contains `record: "revision"`, `resource_id`, `revision_id`, `parents`, `created_at`, `revised_at`, and `change`. Revision IDs are unique in the source. `parents` is an array of distinct revision UUIDs for the same conflict, empty on creation. Timestamps are RFC 3339; they are equal on creation and `created_at` never changes.

| `change.kind` | Other fields |
| --- | --- |
| `conflict` | Nonempty `members` array of distinct `{ "source_id": UUID, "fact_id": UUID }` pairs, `reason`, `status` (`open` or `resolved`), optional `resolution` (only when resolved). |
| `tombstone` | `resource_kind: "conflict"`; no snapshot fields. |

Each conflict has one live root. Parents must exist in the same file and ancestry must be acyclic. A revision can name parents later in the file. A single live head is current and a single tombstone head is deleted. To settle competing heads, append a revision that names all current heads as parents; do not choose by timestamp or line order. See the [cross-source fixture](../tests/fixtures/multi-project.jsonl) for an example. Members need not be present in the same source, and changing or removing a member does not resolve a conflict.

## Validation and Git recovery

Run `tomt validate <source.jsonl>` without starting the daemon. Invalid files report the first failing check and its line number. Only the flat v1 layout above is supported; changing a version number does not convert records.

Pause writes and back up a damaged or conflicted file before repairing it. If Git reports a conflict, review the complete base and branch versions, not just the hunk. Resolve overlapping fact edits in Git and keep tag definitions for all retained references. For conflicts, preserve the union of revision IDs, original parent arrays, and writer sections; if the same revision ID has different content, stop and investigate. Validate the resolved file before resuming writes. Do not reconstruct authoritative records from stale SQLite indexes.
