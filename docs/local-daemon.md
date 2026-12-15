# Local daemon and lexical index

`tomt serve` is a foreground daemon that reconciles registered JSONL files into one bundled SQLite/FTS5 index per source. This milestone opens **no network listener**. Retrieval is available through the Rust service and an offline operator command; HTTP, client authentication, and the browser UI come in step 3.

## Configuration

Create a local `config.json` outside the memory repository. Register each file explicitly with the UUID from its [source header](source-format.md); a replacement file with a different UUID is not accepted under the old grants. Relative paths resolve against the directory containing the config. Use a private state directory, separate from the source files and outside Git, and one `tomt` process per state directory and checkout.

```json
{
  "state_dir": "./state",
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

`poll_ms` defaults to 2000 and must be at least 100. Read and write grants default to empty and are independent. The local CLI's client name selects a grant profile; it is **not** a credential. Only the trusted OS account should have access to the registry, state, or source files. Indexes contain copies of readable and restricted facts alike, so protect the state directory as you would the source files.

The state directory stores an installation UUID, an exclusive process lock, and one derived database per registered UUID. Keep `installation-id` when deleting indexes. Don't copy it to another installation. Duplicate registrations are rejected; if two live file paths contain the same UUID, neither is indexed until the registry or files are corrected.

## Operate and recover

```sh
cargo run --locked -- serve /path/to/config.json
```

The daemon rebuilds from the files at startup and polls for changes, including replacements and checkouts that remove records. It emits JSON lines reporting `ready`, `changed`, or `unavailable`. It keeps running when one source is invalid or missing, and recovers that source when a valid file reappears. It never serves a previous projection as current. Polling compares file contents, not modification timestamps. A reconciliation is not an atomic snapshot across multiple source files.

Stop `serve` before running offline commands against the same state directory. The lock prevents those commands and the daemon from replacing each other's indexes.

```sh
cargo run --locked -- reindex /path/to/config.json
cargo run --locked -- search /path/to/config.json operator 'port 8080'
cargo run --locked -- search /path/to/config.json operator 'port' '{"projects":["https://example.org/app"]}' 20
```

`reindex` forces a rebuild, reports each source, and returns a nonzero exit code if any source is unavailable. Fix missing or invalid files using the [source recovery guide](source-format.md), not by editing the index. A missing, corrupt, or out-of-date index can be recreated entirely from the source. Search reconciles before using the indexes.

## Search and mutations

FTS5 searches active fact assertions and tags. Search terms are literal: whitespace-separated terms must all match, and punctuation inside a term is tokenized by SQLite, not treated as FTS syntax. Source-local hits are ranked by BM25, then results are interleaved by local rank with stable UUID tie-breaks. A match returns all its live heads and any competing deletion heads; a sole tombstone is not a hit.

Use optional JSON filters `sources` (UUIDs), `types`, and `projects`. Values within a filter are alternatives; different filters narrow together. Filters select initial hits only. Directly associated readable open conflicts and their readable active member facts can appear outside the filters. The service does not expand a second conflict just because one of its members was related to a hit. Unreadable member references and conflicts are omitted. Member references in readable sources can be marked unavailable. Free text such as conflict reasons is data in the owning source; do not copy restricted details into a more broadly readable source.

The optional fact budget defaults to 20 and counts unique active facts, including related facts. A group that would exceed the budget is deferred rather than split. `groups` identifies the matches and their conflicts; `facts` and `conflicts` contain the deduplicated details.

The Rust service provides source-local serialized writes. A revision must name exactly the current heads as parents (or no parents for a new resource). Conflict writes need read permission for newly linked sources. Writes append using the local installation UUID, prepare and sync a replacement file in the same directory, compare against the original bytes again, then rename and refresh the index. An external change returns a retry condition; do not run Git or another editor against a file during a daemon write. The pre-rename check detects changes before it, but cannot provide a filesystem compare-and-swap against uncoordinated writers. If a write reports that the revision was committed but index work failed, reconcile and inspect the file rather than retrying the append blindly. This milestone does not expose mutation commands or an HTTP write API.
