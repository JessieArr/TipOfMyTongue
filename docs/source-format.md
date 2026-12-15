# Source file format v1

A source is a UTF-8 JSON Lines file: one JSON object per physical line, with no blank lines, comments, or byte-order mark. The v1 writer emits compact JSON with LF endings, a final newline, and lowercase hyphenated UUIDs. The reader also accepts CRLF and a missing final newline. JSON string escapes can represent line breaks inside a value. Object key order is not significant. Writers preserve existing record bytes and section-local record order; they do not reformat the file on append.

Validate a source without starting a daemon or opening a database:

```sh
cargo run --locked -- validate tests/fixtures/multi-project.jsonl
```

A valid file exits 0 and reports the number of resources with competing heads. Invalid or unreadable files exit 1. A format error identifies the first failing check and its 1-based line number. The validator does not write to the source.

## Records

Fields below are required unless marked optional. IDs are non-nil UUIDs. Text fields must not be blank; spaces and case in identifiers and keys are not normalized. Optional lists default to empty when omitted; optional text can also be `null`. Unknown fields and record or payload variants are errors.

### `source`

Exactly one header, on line 1: `record: "source"`, integer `version: 1`, `source_id`, `source_type`, `identifier`, and optional `project_keys`. `source_id` is independent of path and identifier and should not change when either changes.

| `source_type` | `identifier` | `project_keys` |
| --- | --- | --- |
| `personal` | Person's name or email | Omit or leave empty |
| `project` | Exact project key, e.g. a repository URL | Omit or leave empty |
| `multi-project` | Name or slug | At least two distinct nonblank keys |
| `generic` | Name or slug | Omit or leave empty |

Projects are matched by exact string equality, without URL normalization. The type does not grant or restrict access.

### `installation`

A section marker has `record: "installation"` and `installation_id`. Markers must be unique and in strictly increasing order by full UUID. Sections can be empty, and a new source can contain only a header. Each revision belongs to the preceding marker's installation. Append to the end of the writer's section or insert a new section in UUID order. A clone keeps the source UUID but uses its own locally stored installation UUID to write revisions.

### `revision`

A revision has `record: "revision"`, `resource_id`, `revision_id`, `parents` (an array of distinct revision IDs, empty at creation), `created_at`, `revised_at`, and `change`. Revision IDs are unique within the source. A resource ID identifies one resource within the source and cannot switch kinds. Timestamps are RFC 3339 with a timezone; the reader normalizes them to UTC, and the writer emits UTC. At creation the two timestamps must identify the same instant, and subsequent revisions keep the original `created_at`. Clock skew does not invalidate parentage or determine which revision wins.

`change` is a complete snapshot, never a diff:

| `kind` | Other fields |
| --- | --- |
| `fact` | `assertion`, optional string array `tags`, nonempty `provenance`, optional `recorded_by` (not the installation or the provenance) |
| `conflict` | Nonempty `members` array of distinct `{ "source_id": UUID, "fact_id": UUID }` pairs, `reason`, `status` (`open` or `resolved`), optional `resolution` (only when `resolved`) |
| `tombstone` | `resource_kind` (`fact` or `conflict`); no snapshot fields |

Each provenance entry is an object with a `kind`: `person` requires `name`; `url` requires `url`; `code` requires `repository` and `path` and accepts optional `commit`, `class`, and `method`. These fields are evidence to present to a reviewer; validation does not fetch URLs or check repository contents.

Conflict member pairs identify facts, not particular revisions. Members can reside in other sources, and validation does not require the members to be present or readable. A conflict belongs exclusively to the source containing its revisions. A member edit or deletion neither revises nor resolves the conflict. See the [cross-source fixture](../tests/fixtures/multi-project.jsonl), which refers to a fact in the [project fixture](../tests/fixtures/project.jsonl).

## Revision ancestry and compatibility

Each resource has exactly one root, which must be a live snapshot. Every parent must exist in the same file, belong to the same resource, and preserve its original creation time and kind. Ancestry must be acyclic. A parent may be in a later section or line. A head is a revision without a child. A tombstone can be a head and can have descendants; a later full snapshot can explicitly restore a resource.

A valid source can contain multiple heads. Do not select a winner based on timestamps, line order, or which clone merged first. A lone live head is current; a lone tombstone is deleted. Multiple heads are competing revisions, including when one is a tombstone. To settle the competition, append a new revision with **all current heads** as parents and the reviewed snapshot or tombstone as its change. Keep every ancestor. The validator checks history, not whether a proposed operation was based on the current heads at write time; future mutation handlers must check that separately.

The v1 reader rejects unsupported source versions before interpreting header fields. Because fields and variants are strict, introducing new wire fields or changing their meaning requires a new version; older readers must not ignore, write, or index an unsupported file. Do not make a file pass by changing its version number. Use a compatible reader or an explicit, tested migration of a backed-up source. Manual reformatting is not a migration.

## Recovering an invalid file or Git merge

Pause writes to the source. Back up the working file as-is before attempting a repair. The file should remain unavailable for retrieval until validated; never ignore invalid lines, serve an old index as current, or rebuild an authoritative source from SQLite. For non-merge damage, use the reported line and compare against a trusted copy (Git history, another clone, or a backup). Restore malformed records or missing ancestors from their original copies, keeping any recoverable newer revisions. If you cannot recover the history, keep the damaged file and backups intact and leave the source unavailable rather than inventing parentage or discarding revisions.

For a Git conflict, use the complete base and branch versions; resolving only the displayed hunk can miss a section boundary or other changes in the file. Before staging the resolution, save the available Git stages outside the working tree (stage 1 may be absent in an add/add conflict). For example, for `memory.jsonl` at the repository root, copy these outputs to separate files in a backup directory:

```sh
git show :1:memory.jsonl  # base, if available
git show :2:memory.jsonl  # ours
git show :3:memory.jsonl  # theirs
```

1. Verify that both sides are valid versions of the same source. Compare both against the base to identify independent appends and any unexpected rewrites. Stop for manual investigation if headers disagree or the same revision ID has different content. Choosing a side would lose information.
2. Start from one complete version. Bring over each missing section and each missing revision from the other side, preserving the writing installation, revision IDs, parent arrays, and original record bytes. Include shared unchanged revisions only once. Keep existing order within a section, and put new sections in full UUID order. In particular, if two new sections landed in the same gap, keep both complete sections, not just one marker followed by both sets of revisions.
3. Remove Git conflict markers, validate the candidate, and check that the union of revision IDs, authors, and record contents from both sides survived. Only then stage and complete the Git merge. If validation still fails, keep the stage backups and repair the missing or damaged history before accepting the candidate.
4. Review remaining competing resource heads separately. A clean textual merge can still leave two fact edits or a live edit alongside a deletion. Resolve by appending a join revision, not by dropping a competing record. A fact conflict record is separate from the competition and remains in whatever state its own history specifies.

The [two-clone tests](../tests/git_collaboration.rs) use stock Git: the tested established sections retain both append operations, but two new sections in the same gap produce a textual conflict. The tests also show clean textual merges with competing heads. This is evidence for the tested layouts, not a merge guarantee; if routine collaboration shows unacceptable friction, evaluate a record-aware merge tool before expanding the daemon workflow.
