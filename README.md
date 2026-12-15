# Tip Of My Tongue

`tomt` is a planned Rust memory daemon with a browser UI, a retrieval API, and an MCP server. Git-friendly JSONL files are the source of truth; local SQLite indexes provide full-text and vector search.

The current milestone provides a v1 file validator. With Rust and Cargo installed:

```sh
cargo run --locked -- validate tests/fixtures/project.jsonl
cargo test --locked # requires Git for the two-clone tests
```

- [Source file format and Git recovery](docs/source-format.md)
- [Architecture](docs/architecture.md)
- [Implementation plan](docs/implementation-plan.md)
