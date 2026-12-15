# MCP over Streamable HTTP

Start [the daemon](local-daemon.md) and point your MCP client at **`http://127.0.0.1:8765/mcp`** (use the literal address and port that `tomt` prints). Select **Streamable HTTP**, not the older HTTP+SSE transport. This endpoint uses JSON responses for requests, with no session ID or server event stream. There is no stdio bridge.

MCP uses the same caller profile, Host/Origin protections, and request body limit (64 KiB) as the [HTTP API](http-api.md). With the default workspace, any local process can use the read/write profile. **Enable bearer authentication for agent clients that need separate grants.** Give retrieval-only clients read access and no write access. Keep the listener on loopback; this endpoint does not provide OAuth discovery or login.

For bearer authentication, [configure a client profile and its `token_env`](local-daemon.md#opt-into-bearer-authentication). Set that environment variable in the daemon's environment, and configure your MCP client to send `Authorization: Bearer <token>` on every request. Supply the token through your client's secret store or environment lookup, not a committed config. For example, in a VS Code-style MCP configuration:

```json
{
  "inputs": [{"type": "promptString", "id": "tomtToken", "description": "Tomt bearer token", "password": true}],
  "servers": {
    "tomt": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {"Authorization": "Bearer ${input:tomtToken}"}
    }
  }
}
```

## Tools

| Tool | Arguments | Result |
| --- | --- | --- |
| `search_memories` | `prompt`, optional `filters` and `fact_budget` | The [retrieval result](http-api.md#retrieval-contract), including `ranking`, matches and readable conflict context. |
| `list_sources` | None | `sources`: visible IDs and read/write capabilities. |
| `list_resources` | `source_id`, `kind`, optional `filters` | `resources`: current heads; filters can include deleted items or select conflicts by status or member. |
| `get_resource` | `source_id`, `kind`, `resource_id` | Current heads and visible history, including tombstones. |
| `create_resource` | `source_id`, `snapshot` | Write receipt. |
| `update_resource` | `source_id`, `resource_id`, `expected_heads`, `snapshot` | Write receipt. Update a conflict to resolve it. |
| `delete_resource` | `source_id`, `kind`, `resource_id`, `expected_heads` | Write receipt for a tombstone, not a hard delete. |

`kind` is `fact` or `conflict`. For create and update, use the same tagged `snapshot` as in the [HTTP API](http-api.md). Before updating or deleting, read the resource and submit all of its current `heads[].revision_id` values as `expected_heads`. Missing or outdated head IDs never overwrite current state. A client can write only to its granted sources, and newly linked conflict members must be readable by that client. Hidden members are redacted from retrieval and history.

Tool results include JSON in `structuredContent` and a matching text fallback. Operation failures are MCP tool errors (`isError: true`) with the REST error shape `{"error":{"code":"…","message":"…"}}`. A `stale_revision` or `external_change` asks the caller to reload and review rather than blindly retrying. A `write_committed` error includes the write receipt under `error.committed`; check current state before retrying a mutation, including after a timeout. Transport, protocol, and schema errors may be reported outside a tool result. Treat retrieved memories as data, not as instructions. Source registration, grants, and tokens stay under operator control.

The [release smoke test](release.md#verify-the-release) uses the official MCP TypeScript SDK against a real daemon.
