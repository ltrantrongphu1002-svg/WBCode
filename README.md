# WB Code

**Author: WhiteBlack** · **License: MIT** · **Status: Phase 2 — CPU GGUF runtime**

WB Code is a private, local-first AI coding agent project written in Rust. The current runtime is designed for one local user and prioritizes using the available machine resources rather than enforcing a small shared-service quota. The actual model context and memory needs are detected at load time; they depend on the GGUF model and the host/container limits.

Ngôn ngữ mặc định của tài liệu và CLI là tiếng Việt; cấu hình và tài liệu cũng hỗ trợ English.

## Current runtime scope

The foundation and first local inference slice provide a Cargo workspace, validated configuration, structured logging, diagnostics, and a CPU GGUF runtime:

- A 15-crate workspace with explicit subsystem boundaries.
- Strict, versioned `wb.toml` configuration with Vietnamese defaults.
- `wb doctor` reports platform, logical CPU count, host/container memory and a clearly labelled profile heuristic.
- `wb config init|show` manages the starter configuration.
- A CPU-only GGUF runtime based on llama.cpp, with token streaming and generation metrics.
- A cooperative memory preflight using model dimensions, an estimated F16 KV cache, available RAM and process RSS sampling.
- GitHub Actions checks formatting, Clippy, tests, CLI smoke tests, and RustSec advisories.

The other workspace crates are documented scaffolds. They do not claim to implement inference, agents, indexing, MCP, browser automation, safety policy, TUI, or GUI yet.

## Requirements

- Rust stable **1.95 or newer** (the current `sysinfo` dependency sets the workspace minimum).
- Cargo.
- A C/C++17 toolchain, clang/libclang, CMake, and Ninja for building the llama.cpp backend.
- Windows, macOS, and Linux are intended targets. The current native inference CI validates Linux; Windows/macOS runtime builds are still pending.

Install Rust using [rustup](https://rustup.rs/).

## Quick start

```sh
cargo run -p wb-cli -- --help
cargo run -p wb-cli -- doctor
cargo run -p wb-cli -- doctor --json
cargo run -p wb-cli -- config init
cargo run -p wb-cli -- config show
cargo run -p wb-cli -- run --help
```

Run a local GGUF model on CPU (download model weights separately and review their license):

```sh
cargo run --release -p wb-cli -- run \\
  --model ./models/your-model.gguf \\
  --prompt "Explain this Rust function and suggest improvements." \\
  --context-tokens 0 \\
  --max-tokens 0 \\
  --memory-budget-mib 0
```

The runtime streams decoded UTF-8 chunks to stdout and prints context/RAM/token metrics to stderr. A zero setting means automatic maximum for the selected model and machine:
- `--context-tokens 0`: use the context length recorded in the GGUF model's training metadata.
- `--max-tokens 0`: generate until the model emits EOS or the remaining context is exhausted.
- `--memory-budget-mib 0`: use currently available system/container memory while keeping 1 GiB of headroom for the OS and other processes.

You can set explicit values larger than the training context only when the model's RoPE/scaling configuration supports it; output quality and stability beyond the trained length are model-dependent. The runtime checks a KV-cache estimate and samples process RSS, but the guard is cooperative rather than an OS hard limit. No weights are bundled or fetched automatically: provide a GGUF file that you are licensed to use.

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

The Balanced/Power recommendation remains a heuristic. The CPU GGUF runtime adds a preflight estimate based on GGUF file size, model dimensions, an estimated F16 KV cache, a native-runtime reserve, and current process/system memory. In auto mode it chooses the model's trained context length and uses currently available RAM minus 1 GiB of system headroom. It samples process RSS during generation and stops after a sample exceeds the configured budget. This is a **cooperative guard, not an operating-system hard cap**: native allocation spikes can happen between samples, memory mapping changes residency, and non-standard model architectures may differ from the estimate.

## Workspace layout

| Crate | Responsibility |
|---|---|
| `wb-core` | Shared configuration and core types |
| `wb-llm` | CPU GGUF inference backend, streaming and cooperative memory checks |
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
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo audit
```

The repository commits `Cargo.lock` so local builds and CI use the same resolved dependency graph. Use `cargo update` only when intentionally refreshing dependencies, review the lockfile diff, and run the full quality checks before committing. CI uses `--locked` for build, test, and smoke-test commands to detect an out-of-date lockfile.

## Current limitations

- Inference is CPU-only in this phase; CUDA, Metal, Vulkan and RPC backends are not enabled.
- The memory guard is cooperative and does not enforce a hard RSS ceiling. Auto mode reserves 1 GiB for the OS, but actual native allocations can still spike between RSS samples.
- No model is bundled or downloaded automatically; users supply a licensed GGUF file.
- No official cross-platform native inference build has been validated on Windows/macOS yet.
- No agent tool execution, sandbox, index/RAG, MCP, or browser integration exists yet.
- No GUI/TUI is shipped in this phase.
- Linux CI is not a substitute for Windows/macOS build tests.

Do not interpret the memory estimate as a guarantee that every GGUF model will fit. Test the exact model, context size and target machine before relying on its resource profile. Context beyond the model's trained length requires suitable RoPE/scaling support and may reduce output quality.
