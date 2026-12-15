# Tip Of My Tongue

`tomt` is a local Rust memory daemon. Git-friendly JSONL files are the source of truth, and bundled SQLite provides rebuildable full-text indexes. The browser UI, retrieval API, MCP server, and vector search are planned.

With Rust and Cargo installed:

```sh
cargo run --locked -- validate tests/fixtures/project.jsonl
cargo test --locked # requires Git for the two-clone tests
```

- [Local daemon setup and lexical search](docs/local-daemon.md)
- [Source file format and Git recovery](docs/source-format.md)
- [Architecture](docs/architecture.md)
- [Implementation plan](docs/implementation-plan.md)
