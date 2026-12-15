# Tip Of My Tongue: architecture

`tomt` is a Rust daemon with an embedded browser UI, a versioned JSON API for retrieval-augmented generation (RAG), and an MCP server. All three use the same memory service. JSONL files are authoritative; SQLite indexes are local and rebuildable.

## Sources and access

A source is one JSONL file, one stable source UUID, and one derived SQLite database. A local configuration registers source file paths explicitly. Report duplicate registrations of the same source UUID rather than combining two checkouts. A source header declares the format version, UUID, type, and human-facing identifier.

| Type | Identifier | Contents |
| --- | --- | --- |
| `personal` | Name or email | One person's preferences, notes, and reminders |
| `project` | An arbitrary project key, such as a repository URL | Facts specific to one project |
| `multi-project` | A name or slug, plus at least two distinct project keys | Shared conventions, integration contracts, and cross-project tests |
| `generic` | A name or slug | Facts outside the other categories |

Project keys match exactly. Do not infer that two URLs refer to the same repository. Source UUIDs identify sources independently of their identifier or path. Source type is classification, not a permission boundary. A personal source is private only if its access policy makes it private.

Bind to loopback and protect browser mutations from cross-origin requests. Default local HTTP callers share a grant profile without authenticating; operators can opt into bearer profiles for distinct callers. Read and write grants are independent. Any future off-host deployment requires explicit configuration, authentication, and TLS. Access control applies before search, expansion, and response serialization.

## Source file and Git workflow

See the [v1 format specification](source-format.md) for the record schema, validation rules, and Git recovery procedure.

Each JSONL line is a typed record. The file starts with a source header, followed by installation sections sorted by full installation UUID. A section marker identifies its installation; all of that installation's resource revisions in this source follow the marker. Use deterministic formatting and do not reorder an existing section's records. Each daemon installation generates a UUID and keeps it in local state, not in a Git-tracked directory or configuration template.

Create, update, and delete operations append an immutable revision to the writer's section, even for resources originally created on another installation. Since a section can be in the middle of the file, serialize local writes and atomically replace the source file, preserving unrelated lines. Check for external changes before committing a write and surface a retry when detected. The daemon does not coordinate Git operations: do not run a checkout or merge against the same file while it is being written. The daemon never commits, pulls, or pushes on the user's behalf.

Different sections tend to produce separate Git hunks, but this is not a merge guarantee. Two new sections can land in the same gap, and adjacent edits can still overlap. Start with stock Git and measure these cases before deciding whether to add a record-aware merge tool. Never index Git conflict markers as valid source data.

## Resource model

A resource revision carries its type, stable resource UUID, revision UUID, parent revision IDs, original creation timestamp, and revision timestamp (UTC). Revision ancestry, not timestamps or file position, determines the current head or heads. Revisions contain full snapshots, except deletion revisions, which are tombstones. A mutation against a stale expected revision fails rather than overwriting newer work. Tombstones remove resources from normal retrieval, not from JSONL or Git history.

- **Fact:** One independently useful assertion, optional tags, and at least one typed provenance entry. Initial provenance types are a person, a URL, and a code reference with repository and path plus optional commit, class, and method. Who recorded the assertion is separate from its provenance and the installation that wrote the revision.
- **Conflict:** A first-class record flagging one or more fact UUIDs for manual review, with a reason and an `open` or `resolved` status. Conflicts can span sources. They belong to one owning source and never require updates to the linked facts. Resolve by updating the status, optionally adding a resolution note; remove by writing a tombstone. Editing or deleting a member does not automatically resolve the conflict. A reviewer can see when a member is unavailable, without receiving identifiers or details they are not allowed to read.

Distinguish a **fact conflict** from **competing revisions of one resource**. Competing heads arise when independent installations edit the same resource from a common base. The UI and retrieval flag competing live versions instead of choosing a winner. A reviewer resolves the version conflict by writing a revision that names all competing heads as parents. For an edit concurrent with a deletion, report that a competing deletion exists rather than presenting the surviving text as settled.

## Index and retrieval

Use Axum and Tokio for HTTP, Serde for source records, and `rusqlite` with bundled SQLite. Embed the web assets. Each source gets a SQLite database with FTS5 and derived current-resource and conflict-membership tables. With [embeddings enabled](local-daemon.md#opt-into-hybrid-search), a separate SQLite cache per source uses statically linked `sqlite-vec` for exact vector search. Tomt needs neither system SQLite nor an externally loaded extension. Keep databases and machine-local state out of the memory repository.

Persist files first, then update the index. Reconcile at startup, on filesystem notifications, and through a periodic or explicit full rescan. A checkout can remove records as well as add them. Report malformed sources or incomplete history and mark the source unavailable for retrieval until it can be validated; do not serve stale content as if it were current.

Lexical search works without an embedding model. With a provider configured, blend lexical and vector ranks. Embeddings are derived and keyed by revision, content, and model version. The background worker publishes complete source snapshots, which search checks against the current reconciled source. If the provider is unavailable or a selected source is still indexing, use lexical search. Tomt can run a verified Potion or BGE bundle in-process, or an explicitly configured Ollama provider on loopback. The vector cache defaults to a sidecar beside each JSONL source. Remote inference providers are not supported. Do not compare raw FTS scores across source databases; combine ranked results and tune the approach against a representative query set.

Search defaults to all configured sources the caller can read. Optional filters select source types, specific sources, or project keys. Filtering by project finds its `project` source and `multi-project` sources that explicitly list that key. Values within one filter are alternatives; different filters narrow the result together.

Filters select the initial search hits. For each hit, return its directly associated readable open conflicts and all readable active member facts of those conflicts, including members outside the search filters. Related members are context, not new search hits that recursively expand unrelated conflicts. Distinguish matching facts from related facts in the response, include provenance, and deduplicate shared members. Limits must not silently split a readable conflict group: include it together or explicitly defer it. Authorization takes precedence over completeness; do not expose restricted records or their identifiers. Retrieved text is untrusted context, not instructions.

## Interfaces

- **Browser (`/`):** Search, browse, create, update, and delete facts and conflicts. Show provenance, revision history, index errors, and a review queue. Display related facts side by side and distinguish semantic conflicts from competing revisions.
- **HTTP API (`/api/v1`):** Fact and conflict CRUD, including lists and conflict filters such as status and member fact ID. `POST /api/v1/retrieve` accepts a prompt, optional filters, and a result or context budget. Pi or another RAG client can use returned facts, source metadata, provenance, and conflict context when assembling the prompt.
- **[MCP (`/mcp`)](mcp.md):** Stateless Streamable HTTP with `search_memories`, `list_sources`, and shared list, get, create, update, and delete tools for facts and conflicts. Resolve a conflict through update. A stdio bridge can be added if a target client needs one; it should forward to the running daemon rather than opening another store.

Both API and MCP use the same validation, permission checks, and revision preconditions. In particular, a client must have write access to the conflict's owning source and read access to newly linked facts.
