# Install and verify a release

## Installation

On Linux or macOS, unpack the archive for your platform and install `tomt` somewhere on your `PATH` (for example, `~/.local/bin`). The archive is built for a specific OS, architecture, and system runtime. The daemon does not need Rust, Node, system SQLite, or an external SQLite extension at runtime. Optional hybrid search can run [in-process](local-daemon.md#opt-into-hybrid-search); Ollama is not required.

From a source checkout, install with a current Rust toolchain and a C compiler for bundled SQLite:

```sh
cargo install --path . --locked
```

`tomt` starts the single-file workspace in your current directory. For a multi-source install, create a private [registration and grants config](local-daemon.md#explicit-configuration) and run `tomt serve /path/to/config.json`. Open its printed loopback URL for the UI or point an agent at [`/mcp`](mcp.md). The default workspace has no authentication; use bearer profiles for scoped agent access. Stop the foreground daemon with Ctrl+C before offline maintenance and before external edits or Git operations on its registered files.

## Back up and recover

- Back up **all authoritative JSONL files** and your private config (source UUIDs, locations and grants). Back up the credentials separately in a secret store. Keep `installation-id` when restoring the **same** installation; let a different installation generate its own. In an implicit workspace also preserve `.tomt/source-id` to retain the source pin. These files and config do not belong in the shared memory repository.
- Stop the daemon and other writers, including Git, for a consistent backup across files. Git-friendly files can be stored in private repositories; follow the [merge and repair guide](source-format.md#recovering-an-invalid-file-or-git-merge). A successful text merge may still leave competing heads to review.
- Delete removes an item from normal retrieval by appending a tombstone. It does not erase text from authoritative history, Git history, clones, backups, or old indexes. Do not use a tombstone as a privacy purge. There is no hard-delete tool; plan any history rewrite and removal of copies with the repository and backup operators.
- Do not back up derived indexes as authoritative data. To rebuild, stop the daemon, restore the valid source files and config, remove the affected `index-*.sqlite3` files from the state directory if necessary, and start `tomt serve` again. Lexical indexes rebuild at startup. [Vector caches](local-daemon.md#cache-and-recover-embeddings) live next to the sources by default and rebuild in the background when a provider is available. `tomt reindex /path/to/config.json` is an offline check and rebuild of the lexical indexes. If a source is still unavailable, fix the file or registry rather than editing SQLite. Keep the installation identity separate from the derived files.

## Verify the release

From the repository on Linux or macOS:

```sh
cargo test --release --locked
sh scripts/package-release.sh
```

The script writes a host-specific `tomt-<version>-<target>.tar.gz` under `target/dist/`, containing the release executable, license, and documentation. On Linux, `ldd` on the executable should not report dependencies on SQLite or sqlite-vec. The archive build does not publish anything.

Extract the archive and point the MCP smoke test at the extracted binary (Node.js 20+ and npm are needed for this test, not for `tomt`):

```sh
npm ci --ignore-scripts --prefix tests/mcp-client
TOMT_BIN=/absolute/path/to/extracted/tomt npm test --prefix tests/mcp-client
```

The test starts in a fresh temporary workspace using two registered sources, searches globally, performs scoped fact and conflict writes, checks revision errors against REST, deletes the derived indexes while the daemon is stopped, and verifies recovery through the MCP client. It uses scratch copies of fixtures and does not access your memory files or credentials. To also exercise both CPU models, set `TOMT_MODEL_HOME` to a test home directory containing the two installed bundles in `.tomt/`.
