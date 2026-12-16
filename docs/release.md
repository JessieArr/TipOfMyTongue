# Install and verify a release

## Installation

Unzip the archive for your platform and put `tomt` (`tomt.exe` on Windows) somewhere on your `PATH` (for example, `~/.local/bin` on Linux or macOS). The archive is built for a specific OS, architecture, and system runtime. The daemon does not need Rust, Node, system SQLite, or an external SQLite extension at runtime. Optional hybrid search can run [in-process](local-daemon.md#opt-into-hybrid-search); Ollama is not required.

From a source checkout, install with a current Rust toolchain and a C compiler for bundled SQLite:

```sh
cargo install --path . --locked
```

`tomt` uses `tomt.json` in your current directory, or starts a single-file workspace there if no config is present. To override the local config, run `tomt serve /path/to/config.json`. Open its printed loopback URL for the UI or point an agent at [`/mcp`](mcp.md). The default workspace has no authentication; use bearer profiles for scoped agent access. Stop the foreground daemon with Ctrl+C before offline maintenance and before external edits or Git operations on its registered files.

## Back up and recover

- Back up **all authoritative JSONL files** and your private config (source UUIDs, locations and grants). Back up the credentials separately in a secret store. Keep `installation-id` when restoring the **same** installation; let a different installation generate its own. These files and config do not belong in the shared memory repository.
- Stop the daemon and other writers, including Git, for a consistent backup across files. Git-friendly files can be stored in private repositories; follow the [merge and repair guide](source-format.md#recovering-an-invalid-file-or-git-merge). A successful text merge may still leave competing heads to review.
- Delete removes an item from normal retrieval by appending a tombstone. It does not erase text from authoritative history, Git history, clones, backups, or old indexes. Do not use a tombstone as a privacy purge. There is no hard-delete tool; plan any history rewrite and removal of copies with the repository and backup operators.
- Do not back up derived indexes as authoritative data. To rebuild, stop the daemon, restore the valid source files and config, remove the affected `index-*.sqlite3` files from the state directory if necessary, and start `tomt serve` again. Lexical indexes rebuild at startup. [Vector caches](local-daemon.md#cache-and-recover-embeddings) live next to the sources by default and rebuild in the background when a provider is available. `tomt reindex /path/to/config.json` is an offline check and rebuild of the lexical indexes. If a source is still unavailable, fix the file or config rather than editing SQLite. Keep the installation identity separate from the derived files.

## Build release ZIPs

Run `sh scripts/package-release.sh` to build the host first, then try every Linux, macOS, and Windows target whose Rust standard library is installed for the active toolchain. The script does not install cross-toolchains. If an automatic cross-build fails, the script reports it and continues; a host build failure stops the script.

To build only specific targets, pass their Rust target triples. Explicit builds stop at the first failure. For example, on x86-64 Linux with a MinGW-w64 x86-64 C compiler and linker installed:

```sh
rustup target add x86_64-pc-windows-gnu
sh scripts/package-release.sh x86_64-unknown-linux-gnu x86_64-pc-windows-gnu
```

Each target needs the Rust standard library and a compatible C compiler and linker (for bundled SQLite and other native dependencies). Install `zip` on the build host. For macOS, use `aarch64-apple-darwin` (Apple Silicon) or `x86_64-apple-darwin` (Intel) on a Mac with Xcode Command Line Tools, or use a configured cross-toolchain with an Apple SDK. Installing the Rust target alone does not set up macOS cross-compilation on Linux. The script does not sign or notarize the builds.

The script writes one `tomt-<version>-<target>.zip` per successful build to `dist/`, with the executable, license, documentation, examples, and test fixtures. It leaves existing archives in place for targets that fail or were not attempted. Linux ZIP filenames omit the `unknown` vendor field (for example, `tomt-0.1.0-x86_64-linux-gnu.zip`). It does not publish anything.

## Verify the release

Run `cargo test --release --locked` on the host. On Linux, `ldd` on the release executable should not report dependencies on SQLite or sqlite-vec.

Extract the archive and point the MCP smoke test at the extracted binary (Node.js 20+ and npm are needed for this test, not for `tomt`):

```sh
npm ci --ignore-scripts --prefix tests/mcp-client
TOMT_BIN=/absolute/path/to/extracted/tomt npm test --prefix tests/mcp-client
```

The test starts in a fresh temporary workspace using registered sources, searches globally, performs scoped fact, conflict, and tag writes, checks revision errors against REST, deletes the derived indexes while the daemon is stopped, and verifies recovery through the MCP client. It uses scratch copies of fixtures and does not access your memory files or credentials. To also exercise both CPU models, set `TOMT_MODEL_HOME` to a test home directory containing the two installed bundles in `.tomt/`.
