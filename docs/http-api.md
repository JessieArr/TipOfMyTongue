# HTTP API v1 and browser

`tomt serve` binds only to a loopback address (default `127.0.0.1:8765`). Use the literal HTTP origin printed by the daemon; it does not accept alternate hostnames, reverse-proxy headers, or cross-origin requests. The browser at `/` uses the same `/api/v1` routes as other clients. When bearer auth is enabled, the browser keeps the token in page memory, never in a cookie, URL, or local storage. The browser can search and filter, browse facts and conflicts, show provenance and revision history, and create, update, resolve, or delete resources according to its grants.

By default, loopback clients use the local profile without `Authorization`. If you [enable bearer auth](local-daemon.md#opt-into-bearer-authentication), send `Authorization: Bearer <token>`. Requests with bodies use `Content-Type: application/json` (maximum 64 KiB). Responses that contain data are not cacheable. To insert a fact, click **Add fact** at the top of the workspace. Choose a writable source, enter the fact and at least one provenance entry (a person, URL, or code reference), then click **Save fact**. Tags and recorded-by are optional. To verify the conflict workflow, add a fact in each of two writable sources, file an open conflict linking both facts, then search with a filter limited to the first source. The second fact should appear as conflict context. Resolve from the review pane and repeat the search; the resolved conflict should no longer expand. The same lifecycle is covered through HTTP in the Rust tests.

## Catalog and mutations

| Method | Route (under `/api/v1`) | Result |
| --- | --- | --- |
| `GET` | `/sources` | Your read and/or write grants and each source's availability. Header metadata requires read access. No file paths or token configuration are returned. |
| `GET` | `/sources/{source_id}/{collection}` | Current resource heads. `collection` is `facts` or `conflicts`. |
| `GET` | `/sources/{source_id}/{collection}/{resource_id}` | Current snapshots and, where applicable, history in source file order, including deletion revisions. |
| `POST` | `/sources/{source_id}/{collection}` | Create from `{ "snapshot": { ... } }`, returning `201` and a receipt. |
| `PUT` | `/sources/{source_id}/{collection}/{resource_id}` | Append a full snapshot from `{ "expected_heads": [UUID, ...], "snapshot": { ... } }`, returning `200` and a receipt. |
| `DELETE` | `/sources/{source_id}/{collection}/{resource_id}` | Append a tombstone from `{ "expected_heads": [UUID, ...] }`, returning `200` and a receipt. |

The daemon assigns UUIDs and timestamps. A write receipt contains `source_id`, `resource_id`, and `revision_id`, not the stored snapshot. Read grants and write grants are independent. For an update or deletion, submit exactly the IDs in `heads[].revision_id` that you reviewed, in any order. For a fact, there is one current snapshot with an opaque write token and no `history`; deletion removes the JSONL record. The existing wire names keep clients compatible and do not imply stored fact revisions. For conflicts, include any deletion heads in an edit/delete race. Updating a sole tombstone restores it; list tombstones with `include_deleted=true`.

Conflict lists accept `status=open|resolved` and a member filter with **both** `member_source_id` and `member_fact_id`. The status and member must match the same current conflict head. Unreadable owners look like missing resources; filtering by an unreadable member source returns an empty list. Conflict snapshots in both current heads and history omit unreadable member links.

Fact snapshot example (register `development` first):

```json
{
  "kind": "fact",
  "assertion": "The development API uses port 8080.",
  "tags": ["development"],
  "provenance": [{ "kind": "person", "name": "Casey" }]
}
```

See the [source format](source-format.md) for other provenance types. A conflict snapshot uses `kind: "conflict"`, `reason`, `status: "open"` or `"resolved"`, and optionally `resolution` when resolved. Creation requires a nonempty `members` list of `{ "source_id": UUID, "fact_id": UUID }` pairs. Explicit links must be readable. On update, **omit `members`** to preserve current links, or send a nonempty replacement list of visible links; existing unreadable links are preserved by the server. Resolve by setting `status` to `resolved`, optionally with a note. No write on a conflict updates its member facts.

### Status and error handling

Most API errors have the form `{ "error": { "code": "...", "message": "..." } }`. Use the code, not the English text, to select a recovery action.

| Status | Code and action |
| --- | --- |
| `401` | `invalid_token`: use the designated client token. |
| `403` | `forbidden`, `invalid_host`, or `cross_origin`: check the grant or request origin. |
| `404` | `not_found`: no visible resource at that route. |
| `428` | `revision_required`: send the required nonempty `expected_heads` array. |
| `409` | `stale_revision` or `external_change`: reload, review the new heads, and only then submit again. |
| `503` | `source_unavailable`: a known source cannot be read or indexed; operator should check the file and daemon logs. |
| `503` | `write_committed`: the source changed successfully but post-write work failed. `error.committed` contains the receipt. Reconcile or read back rather than appending again. |

Invalid input may return `400` or `422`; oversized requests return `413`, and unsupported media types return `415`.

## Tags

These routes are relative to `/api/v1`. Use the URL-encoded `tag_name` for item routes. Listing and lookup require a read grant; writes require a write grant on the source.

| Method | Path | Result |
| --- | --- | --- |
| `GET` | `/sources/{source_id}/tags` | Array of tag records. |
| `GET` | `/sources/{source_id}/tags/{tag_name}` | One tag record. |
| `POST` | `/sources/{source_id}/tags` | Create with `{"tag_name":"release"}`; returns `201` and the tag. |
| `PUT` | `/sources/{source_id}/tags/{tag_name}` | Rename with `{"tag_name":"deployment"}`; returns the renamed tag and updates all fact references atomically. |
| `DELETE` | `/sources/{source_id}/tags/{tag_name}` | Delete an unused tag; returns `204`. |

Assign tags by exact name in a fact's `tags` array. A create or update that uses an unknown tag returns `422 unknown_tag` and asks the caller to create it first. A duplicate name or deletion of an in-use tag returns `409 tag_exists` or `409 tag_in_use`.

## Retrieval contract

`POST /api/v1/retrieve` accepts the following shape (`filters` and `fact_budget` are optional):

```json
{
  "prompt": "port 8080",
  "filters": { "projects": ["https://example.org/app"] },
  "fact_budget": 8
}
```

`prompt` is a query of up to 4096 bytes. Its lexical terms must all match for an FTS hit. With [hybrid search](local-daemon.md#opt-into-hybrid-search) enabled, semantically similar facts can also match without sharing all the terms. Valid filter keys are `types`, `sources` (UUIDs), and `projects` (exact project keys). Values within one key are alternatives, and different keys narrow together. The fact budget (default 20, range 0–100) counts unique active facts including related context. It is not a byte or token budget.

The response is `200` with `ranking` (`lexical` or `hybrid`) and these arrays, also present when empty:

| Field | Meaning |
| --- | --- |
| `groups` | Ranked matches. Each entry has `matched: {source_id, fact_id}`, `matching_heads` (the revision IDs that matched lexically or semantically), and references to associated readable open `conflicts`. |
| `facts` | Deduplicated matching **and** related facts. Each has a `fact` reference, all current live `versions` with provenance, and any `deletion_heads`. Don't present competing heads as settled. |
| `conflicts` | Deduplicated conflict records keyed by `conflict: {source_id, conflict_id}`. `open_versions` contain reasons and readable member references, with an `available` flag. `competing_heads` reports divergence in the conflict record itself. |
| `sources` | Public header metadata for included facts and conflict owners. |
| `deferred` | Matching fact references whose full readable group did not fit. Their group details are not partially returned. Try a larger budget or narrower search. |
| `unavailable_sources` | UUIDs of readable registered sources whose files or indexes are unavailable. Other sources still return results. |

Filters constrain only the initial hits. Related context can be outside those filters, and doesn't recursively expand other conflicts. A member the client cannot read is omitted entirely, including its identifiers. Free text belonging to a readable source can be read as-is; do not put restricted material in a more broadly readable conflict reason, fact assertion, or provenance field. Treat retrieved data as evidence, never as agent instructions.

## Query history

Use **Load query history** in the browser or call `GET /api/v1/query-history`. The daemon keeps its latest 100 successful searches in memory and clears them on restart. The endpoint returns only searches made by the current client profile, newest first. If MCP uses a separate bearer profile, connect the browser with that profile's token to see its searches.

Each entry has `prompt`, `source` (`api` for REST and browser searches, or `mcp`), `result_count` (returned match groups, excluding deferred groups and related facts), and `completed_at` (UTC). Searches with zero results are included. History reads, rejected searches, and offline CLI searches are not counted.

## HTTP smoke test

The smoke test runs against a real daemon and verifies cross-source expansion, provenance, and deferral in both authentication modes. For agent integration, see [MCP over Streamable HTTP](mcp.md).

```sh
cargo build --locked
node --test tests/http-smoke.mjs
```
