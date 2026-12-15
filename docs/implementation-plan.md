# Tip Of My Tongue: implementation plan

This plan implements the [architecture](architecture.md) in reviewable milestones. The first milestone tests the single-file collaboration model before the daemon depends on it.

## 1. Specify and test the file format

See the [v1 specification and Git recovery procedure](source-format.md). Run `cargo test --locked` to exercise file validation and the two-clone collaboration cases.

- Define a versioned JSONL schema and fixtures for the four source types, installation sections, fact and conflict snapshots, revision ancestry, and tombstones. Document schema compatibility, validation failures, and how to recover an invalid file.
- Bootstrap the Rust application and commit `Cargo.lock`. Keep source parsing, validation, and revision semantics independent of HTTP and SQLite.
- Test two Git clones adding to established sections, inserting two new sections into the same gap, editing the same fact, and racing an edit against a deletion. Include a cross-source conflict record and a conflict revision written by another installation.
- **Exit check:** Established sections preserve independent additions in representative tests; overlapping edits have a documented, lossless resolution procedure. A textual merge that preserves two heads is not mistaken for agreement. If routine writes still produce unacceptable merge friction, evaluate a record-aware merge tool before continuing.

## 2. Build the local daemon and lexical index

See the [local daemon setup and recovery guide](local-daemon.md). Step 2 introduced the indexing worker; step 3 adds the loopback HTTP listener.

- Add source registration, installation identity, source-local serialized writes, and a local-only daemon configuration. Test atomic file replacement and reporting of external changes.
- Bundle SQLite, enable FTS5, and index current resource heads and conflict membership. Reconcile filesystem changes and add an explicit full reindex command.
- Implement global lexical retrieval, source and project filters, permission checks, and conflict expansion across sources.
- **Exit check:** A fresh index built solely from files returns equivalent results after a daemon restart, an interrupted write-to-index handoff, and a Git checkout that removes revisions. Tests cover unavailable sources, branching revisions, and restricted conflict members.

## 3. Deliver the HTTP API and embedded browser UI

See the [HTTP and retrieval contract](http-api.md), including the minimal Pi extension and its live-daemon smoke test.

- Add fact and conflict CRUD with revision preconditions. Implement retrieval with structured match and conflict context. Define responses for stale revisions, unavailable sources, and deferred conflict groups.
- Build search filters, fact editing, provenance and history views, and a conflict review queue that supports resolution and deletion. Test browser mutation protections.
- Document the retrieval contract and validate it with a minimal Pi integration. Reserve source configuration and permission decisions for the operator, not the model.
- **Exit check:** A user can create facts in two sources, file and resolve a cross-source conflict, and see the same state through the browser and API. Narrow filters do not suppress readable conflict counterparts, and no response discloses restricted records.

## 4. Add semantic and hybrid search

See the [hybrid search setup and recovery guide](local-daemon.md#opt-into-hybrid-search). The deterministic ranking fixture tests an exact identifier whose best vector hit is a distractor, plus a paraphrase with relevant facts in two sources. The HTTP test uses a loopback Ollama-compatible stub to exercise fallback during indexing and provider failure. To check a real model, compare `8080` and `Which socket should the service bind to?` with and without embeddings using the two sources in the daemon guide. Inspect `ranking` and the ordered `groups` (not the deduplicated `facts` array, which also contains conflict counterparts). Tune the similarity threshold on representative memories.

- Verify static vector-extension packaging, implement an embedding provider interface, and track model versions and content revisions. Keep remote providers opt-in.
- Evaluate hybrid ranking on queries that include exact identifiers, natural-language paraphrases, and relevant facts distributed across multiple sources.
- **Exit check:** The standalone daemon runs without a system SQLite or external extension. Lexical search still works without an embedding provider and during provider failures or reindexing.

## 5. Deliver MCP and package the release

See the [MCP tool contract](mcp.md) and [release packaging and verification guide](release.md). The official MCP TypeScript client smoke test exercises the release binary against two scratch sources, compares the stale-revision response with REST, and verifies recovery after deleting the indexes.

- Expose Streamable HTTP with search, fact CRUD, and conflict CRUD. Validate against a real MCP client and confirm scope and revision checks match HTTP behavior. Add a stdio bridge only if client compatibility requires it.
- Document daemon operation, source registration and grants, Git collaboration, deletion and backup semantics, and index recovery.
- **Exit check:** A clean installation can run the packaged `tomt` binary, configure multiple sources, search globally, write through a scoped client, and recover its indexes using only the memory files and local configuration.
