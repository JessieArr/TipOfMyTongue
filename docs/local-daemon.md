# Local daemon and search

`tomt serve` is a foreground daemon that reconciles registered JSONL files into one bundled SQLite/FTS5 index per source. It serves a [local HTTP API and browser UI](http-api.md) over loopback. Authentication is optional; keep this service off the network.

## Quick start without a config

Run `tomt` (or `tomt serve`) in the directory where you want to keep your memory. From a source checkout, `cargo run --locked` does the same in the current directory. For a different workspace, run the built binary from that directory or use `cargo run --locked --manifest-path /path/to/TipOfMyTongue/Cargo.toml`.

On first launch Tomt creates `memory.jsonl`, or adopts a valid existing file by that name without modifying it. Open **http://127.0.0.1:8765** to start reading and editing. The browser and local API clients use the same read/write profile without a token. Keep `.tomt/` private and out of Git; it contains the installation identity, source registration, and indexes. `memory.jsonl` is the file to back up or track.

Restarts reuse the existing files. A missing or invalid registered file is reported as unavailable rather than replaced with a blank file. A `.tomt/browser-token` left by an earlier version is no longer used and may be deleted.

## Explicit configuration

For multiple sources, custom grants, or a different port, pass a config path to `tomt serve`. Create a local `config.json` outside the memory repository. Register each file explicitly with the UUID from its [source header](source-format.md); a replacement file with a different UUID is not accepted under the old grants. Relative paths resolve against the directory containing the config. Use a private state directory, separate from the source files and outside Git, and one `tomt` process per state directory and checkout.

```json
{
  "state_dir": "./state",
  "listen": "127.0.0.1:8765",
  "poll_ms": 2000,
  "sources": [
    {
      "source_id": "00000002-0000-4000-8000-000000000000",
      "path": "/path/to/TipOfMyTongue/tests/fixtures/project.jsonl"
    },
    {
      "source_id": "00000003-0000-4000-8000-000000000000",
      "path": "/path/to/TipOfMyTongue/tests/fixtures/multi-project.jsonl"
    }
  ],
  "clients": {
    "operator": {
      "read": [
        "00000002-0000-4000-8000-000000000000",
        "00000003-0000-4000-8000-000000000000"
      ],
      "write": []
    }
  }
}
```

`poll_ms` defaults to 2000 and must be at least 100. `listen` defaults to `127.0.0.1:8765` and must be a literal loopback socket address. With no client profiles, token-free HTTP clients can read and write all registered sources. A lone profile is used as-is; with multiple profiles, set `"anonymous_client"` to the name of the one that all token-free callers should use. Read and write grants in an explicit profile default to empty and are independent. The example profile is read-only; to edit in the UI, grant `write` on copies of the source files you want to edit.

Without auth, any process that can reach the listener can use those grants. Browser protections do not restrict other local programs. Enable bearer auth on a shared or untrusted machine, or when different tools need different grants. The offline CLI's client name selects a grant profile and is **not** a credential. Protect the registry, state, and source files with OS permissions. Indexes contain copies of all indexed facts, including restricted ones.

The state directory stores an installation UUID, an exclusive process lock, and one derived database per registered UUID. Keep `installation-id` when deleting indexes. Don't copy it to another installation. Duplicate registrations are rejected; if two live file paths contain the same UUID, neither is indexed until the registry or files are corrected.

## Operate and recover

```sh
cargo run --locked -- serve /path/to/config.json
```

Open the printed origin in a browser. If you opted into bearer auth, enter the client token when prompted.

The daemon rebuilds from the files at startup and polls for changes, including replacements and checkouts that remove records. It logs JSON lines to stderr reporting `ready`, `changed`, or `unavailable`. It keeps running when one source is invalid or missing, and recovers that source when a valid file reappears. It never serves a previous projection as current. Polling compares file contents, not modification timestamps. A reconciliation is not an atomic snapshot across multiple source files.

Stop `serve` before running offline commands against the same state directory. The lock prevents those commands and the daemon from replacing each other's indexes.

```sh
cargo run --locked -- reindex /path/to/config.json
cargo run --locked -- search /path/to/config.json operator 'port 8080'
cargo run --locked -- search /path/to/config.json operator 'port' '{"projects":["https://example.org/app"]}' 20
```

`reindex` forces a rebuild, reports each source, and returns a nonzero exit code if any source is unavailable. Fix missing or invalid files using the [source recovery guide](source-format.md), not by editing the index. A missing, corrupt, or out-of-date index can be recreated entirely from the source. Search reconciles before using the indexes.

## Opt into bearer authentication

Set `"auth": "bearer"` at the top level of your config and add a `"token_env": "TOMT_OPERATOR_TOKEN"` field to the client profile above. Remove `anonymous_client` if present. For example, generate a token and start the configured daemon:

```sh
export TOMT_OPERATOR_TOKEN="$(openssl rand -hex 32)"
cargo run --locked -- serve /path/to/config.json
```

Each enabled HTTP client needs a distinct random token. Keep the token out of Git and URLs. Use a read-only profile for retrieval clients that should not edit memories. Configs that already specify any `token_env` continue to require bearer auth even without an `auth` setting; `"auth": "none"` is rejected while those settings remain. Bearer auth does not enable off-host access.

## Opt into hybrid search

The default is lexical-only and runs without a provider. To opt in, run Ollama on the same machine, install a **local** embedding model (for example, `ollama pull embeddinggemma`), and add this top-level config entry:

```json
"embeddings": {
  "address": "127.0.0.1:11434",
  "model": "embeddinggemma",
  "model_version": "embeddinggemma-v1",
  "dimensions": 768,
  "min_similarity": 0.45
}
```

Set `dimensions` to the model's output size. Set `model_version` to a stable identifier for the installed model weights, ideally the model digest, and **change it whenever the weights behind the tag change**. `min_similarity` is an optional cosine similarity threshold (0–1, default 0.45); tune it against your own queries. The daemon connects only to a literal loopback address, without redirects or a proxy. Only point it at a provider that runs the model locally; don't use an Ollama cloud model or a local forwarding proxy for private memory.

Enabling this setting sends query text and the current assertions and tags of **all registered sources**, including sources restricted by client grants, to the configured local provider for indexing. Each fact's embedding input is capped at 4096 bytes. Tomt does not send provenance, conflict records, or revision history to the provider. SQLite and sqlite-vec are bundled; no system SQLite or extension file is required.

The daemon builds vector snapshots in the background. It uses hybrid ranking only when all selected, readable, available sources have current snapshots and the query embedding succeeds. Otherwise it returns lexical results. Slow embedding requests do not hold the daemon's service lock. `ranking` in the response identifies the path used. Offline `search` can use current snapshots made by `serve`; offline `reindex` rebuilds the file projection, not the vector cache.

`index-*.vectors.sqlite3` files in the state directory are disposable. A cache never contributes hits for an invalid or changed source until it matches the current validated file and model. Old cache files can remain on disk after edits, failed builds, unregistering a source, or disabling embeddings. Stop the daemon and delete the corresponding vector file to purge cached vectors or force a full semantic rebuild; restarting `serve` with embeddings enabled rebuilds what it needs.

## Search and mutations

FTS5 searches active fact assertions and tags. Search terms are literal: whitespace-separated terms must all match, and punctuation inside a term is tokenized by SQLite, not treated as FTS syntax. Source-local hits are ranked by BM25, then results are interleaved by local rank with stable UUID tie-breaks. Hybrid search adds up to 100 vector-ranked facts from a global exact scan of the selected sources. Weighted reciprocal rank fusion gives lexical matches twice the weight of vector matches. A match returns all its live heads and any competing deletion heads; a sole tombstone is not a hit.

Use optional JSON filters `sources` (UUIDs), `types`, and `projects`. Values within a filter are alternatives; different filters narrow together. Filters select initial hits only. Directly associated readable open conflicts and their readable active member facts can appear outside the filters. The service does not expand a second conflict just because one of its members was related to a hit. Unreadable member references and conflicts are omitted. Member references in readable sources can be marked unavailable. Free text such as conflict reasons is data in the owning source; do not copy restricted details into a more broadly readable source.

The optional fact budget defaults to 20 and counts unique active facts, including related facts. A group that would exceed the budget is deferred rather than split. `groups` identifies the matches and their conflicts; `facts` and `conflicts` contain the deduplicated details.

The Rust service provides source-local serialized writes. A revision must name exactly the current heads as parents (or no parents for a new resource). Conflict writes need read permission for newly linked sources. Writes append using the local installation UUID, prepare and sync a replacement file in the same directory, compare against the original bytes again, then rename and refresh the index. An external change returns a retry condition; do not run Git or another editor against a file during a daemon write. The pre-rename check detects changes before it, but cannot provide a filesystem compare-and-swap against uncoordinated writers. If a write reports that the revision was committed but index work failed, reconcile and inspect the file rather than retrying the append blindly. Use the [browser or HTTP API](http-api.md) for mutations.
