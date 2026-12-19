# WB Code

**Author: WhiteBlack** · **License: MIT** · **Status: Phase 1 — foundation**

WB Code is a local-first AI coding agent project written in Rust. Its design target is a small, resource-aware coding assistant, with an initial application memory budget of 3–4 GiB. That target is an engineering constraint, not a measured result: local model inference and memory governance are not implemented yet.

Ngôn ngữ mặc định của tài liệu và CLI là tiếng Việt; cấu hình và tài liệu cũng hỗ trợ English.

## Phase 1 scope

This phase establishes the Cargo workspace, reusable configuration, structured logging, and the `wb` CLI:

- A 15-crate workspace with explicit subsystem boundaries.
- Strict, versioned `wb.toml` configuration with Vietnamese defaults.
- `wb doctor` reports platform, logical CPU count, host/container memory and a clearly labelled profile heuristic.
- `wb config init|show` manages the starter configuration.
- GitHub Actions checks formatting, Clippy, tests, and RustSec advisories.

The other workspace crates are documented scaffolds. They do not claim to implement inference, agents, indexing, MCP, browser automation, safety policy, TUI, or GUI yet.

## Requirements

- Rust stable **1.95 or newer** (the current `sysinfo` dependency sets the workspace minimum).
- Cargo.
- Windows, macOS, and Linux are intended targets. CI currently validates Linux; cross-platform release validation is still pending.

Install Rust using [rustup](https://rustup.rs/).

## Quick start

```sh
cargo run -p wb-cli -- --help
cargo run -p wb-cli -- doctor
cargo run -p wb-cli -- doctor --json
cargo run -p wb-cli -- config init
cargo run -p wb-cli -- config show
```

Build the executable:

```sh
cargo build --release -p wb-cli
```

The binary is named `wb` and is written under `target/release/` (or `target/debug/` for a debug build).

Global options can appear before or after the subcommand:

```sh
wb --config ./wb.toml doctor
wb doctor --config ./wb.toml
RUST_LOG=debug wb doctor
wb -v doctor
```

## Configuration

Run `wb config init` to create `./wb.toml`. It refuses to overwrite an existing file unless `--force` is supplied.

```toml
config_version = 1
language = "vi"
profile = "balanced"

[logging]
level = "info"
```

Supported values:

- `language`: `vi` or `en`.
- `profile`: `balanced` or `power`.
- `logging.level`: `trace`, `debug`, `info`, `warn`, or `error`.

Configuration lookup order is: explicit `--config` path, `./wb.toml`, the operating-system application config directory, then built-in defaults. An explicitly supplied but invalid or missing file is an error rather than silently falling back.

## Memory reporting

`wb doctor` reads RAM information through `sysinfo`. On Linux it also considers the root cgroup memory limit when available, so a container limit is not hidden by a larger host total.

The displayed Balanced/Power recommendation is a conservative heuristic based on detected memory. It is **not** a benchmark, does not prove that a model fits, and does not enforce a runtime memory cap. Model size, KV-cache, app overhead, and actual RSS will be measured in later phases.

## Workspace layout

| Crate | Responsibility |
|---|---|
| `wb-core` | Shared configuration and core types |
| `wb-llm` | Local GGUF inference backend |
| `wb-agent` | Agent roles and tool-call contracts |
| `wb-orchestrator` | Scheduling, budgets, and multi-agent flow |
| `wb-memory` | Working/project/long-term memory |
| `wb-tools` | Sandboxed tools and execution |
| `wb-search` | DeepSearch and source retrieval |
| `wb-index` | AST, symbol, and local code index |
| `wb-mcp` | MCP client/server |
| `wb-browser` | CDP and document reader |
| `wb-safety` | Policy engine and permission checks |
| `wb-eval` | Reproducible coding evaluation |
| `wb-cli` | `wb` command-line application |
| `wb-tui` | Terminal interface |
| `wb-gui` | Desktop interface |

Architectural decisions and dependency sources are recorded in [ADR 0001](docs/decisions/0001-phase-1-foundation.md).

## Quality checks

Run locally:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo audit
```

The repository commits `Cargo.lock` so local builds and CI use the same resolved dependency graph. Use `cargo update` only when intentionally refreshing dependencies, review the lockfile diff, and run the full quality checks before committing. CI uses `--locked` for build, test, and smoke-test commands to detect an out-of-date lockfile.

## Current limitations

- No GGUF model is loaded; no inference or tokens/second measurement exists yet.
- No memory governor or hard process-RSS enforcement exists yet.
- No agent tool execution, sandbox, index/RAG, MCP, or browser integration exists yet.
- No GUI/TUI is shipped in this phase.
- Linux CI is not a substitute for Windows/macOS build tests.

Do not interpret a successful Phase 1 `doctor` report as evidence that Phase 2 model/runtime requirements have passed.
