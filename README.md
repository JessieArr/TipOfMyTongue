# Tip Of My Tongue

`tomt` is a local Rust memory daemon with an embedded browser UI and a versioned HTTP API and MCP over Streamable HTTP. Git-friendly JSONL files are the source of truth, and bundled SQLite provides rebuildable full-text indexes. Optional hybrid search uses bundled sqlite-vec and an in-process [embedding model](docs/local-daemon.md#opt-into-hybrid-search). Ollama is also supported, but not required.

Run `cargo run --locked` (or `tomt` if installed) with no arguments to start in the current directory. If `tomt.json` is present, TOMT uses it. Otherwise it opens or creates `memory.jsonl` in the current directory and keeps local state in `.tomt/`. Open [http://127.0.0.1:8765](http://127.0.0.1:8765) to read and edit without signing in. Bearer authentication is an [optional setting](docs/local-daemon.md#opt-into-bearer-authentication).

```sh
cargo run --locked -- validate tests/fixtures/project.jsonl
cargo test --locked # requires Git for the two-clone tests
```

- [Release installation, backup, and verification](docs/release.md)
- [MCP setup and tools](docs/mcp.md)
- [Local daemon setup and search](docs/local-daemon.md)
- [HTTP API, browser, and Pi retrieval](docs/http-api.md)
- [Source file format and Git recovery](docs/source-format.md)
- [Architecture](docs/architecture.md)
- [Implementation plan](docs/implementation-plan.md)
