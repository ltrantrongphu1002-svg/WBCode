# WB Code

**Author: WhiteBlack** · **License: MIT** · **Status: Phase 4 — browser-local inference, one model, up to five code agents**

WB Code is a private, local-first AI coding agent project written in Rust. It is designed for one local user and prioritizes using the available machine resources rather than enforcing a small shared-service quota. The inference architecture is deliberately **one model only**: one GGUF file, one loaded model instance, and one central inference runtime shared by every AI capability.

Ngôn ngữ mặc định của tài liệu và CLI là tiếng Việt; cấu hình và tài liệu cũng hỗ trợ English.

## The one-model rule

WB Code has one AI brain, not a collection of cooperating models:

- Load exactly one user-selected GGUF model into the central `wb-llm` runtime.
- All coding, planning, explanation, review, search synthesis, and tool orchestration use that same loaded model.
- Up to five coding-agent roles are prompt/workflow specializations, not separate model instances.
- Tools, project memory, AST indexing, and retrieved documents provide data and actions. They do not create or host another AI model.
- No planner model, coder model, reviewer model, embedding model, reranker model, specialist model, model router, model pool, or automatic model fallback.
- Do not download, generate, fine-tune, or create additional model files as part of the application.
- Future inference calls must be routed through the same central runtime. The application must not initialize a second native model backend elsewhere.

The runtime may create a short-lived inference context for a completion because llama.cpp requires one, but that context belongs to the same loaded model; it is not another model. Future UI/agent workflows should queue or reuse this shared model rather than loading model copies to run roles in parallel.

## Current runtime scope

The native foundation provides a Cargo workspace, validated configuration, structured logging, diagnostics, and a CPU GGUF runtime:

- A 15-crate workspace with explicit subsystem boundaries.
- Strict, versioned `wb.toml` configuration with Vietnamese defaults.
- `wb doctor` reports platform, logical CPU count, host/container memory and a clearly labelled profile heuristic.
- `wb config init|show` manages the starter configuration.
- One CPU-only GGUF runtime based on llama.cpp, with token streaming and generation metrics.
- A cooperative memory preflight using model dimensions, an estimated F16 KV cache, available RAM and process RSS sampling.
- GitHub Actions checks formatting, Clippy, tests, CLI smoke tests, RustSec advisories, and the single-model architecture rule.

The other workspace crates provide subsystem boundaries; several integrations remain scaffolds. `wb-agent` and `wb-orchestrator` now implement the native five-role coding workflow over one model. The optional browser runtime lives under `web/` and is a separate platform implementation of the same one-model rule.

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
cargo run -p wb-cli -- code --help
```

Run the one local GGUF model on CPU (download model weights separately and review their license):

```sh
cargo run --release -p wb-cli -- run \
  --model ./models/your-one-model.gguf \
  --prompt "Explain this Rust function and suggest improvements." \
  --context-tokens 0 \
  --max-tokens 0 \
  --memory-budget-mib 0
```


Run the code-focused five-role workflow against the current project:

~~~sh
cargo run --release -p wb-cli -- code \
  --model ./models/your-one-model.gguf \
  --project . \
  --task "Audit the codebase, find correctness/performance issues, and propose a safe implementation." \
  --agents 5 \
  --agent-max-tokens 1024 \
  --context-tokens 0 \
  --memory-budget-mib 0
~~~

The five roles are Architect/Planner, Codebase Analyst, Implementer, Adversarial Reviewer, and Test/Verification Lead. All roles execute sequentially through one mutable reference to the same loaded model. Each role receives a bounded handoff from previous roles and the same deterministic, read-only source snapshot. The source scan skips build/dependency directories, follows no symlinks, and caps context to a portion of the model's configured context window. The workflow prints per-role token and memory metrics. In this initial implementation, agents analyze and propose changes; they do not write or modify project files automatically.

The --agents option accepts 1 through 5. The --agent-max-tokens option caps output separately for each role to prevent the team from consuming the whole context window in every pass. The model weights are loaded once; per-completion inference contexts are temporary runtime state associated with that same model.

The runtime streams decoded UTF-8 chunks to stdout and prints context/RAM/token metrics to stderr. A zero setting means automatic maximum for the selected model and machine:
- `--context-tokens 0`: use the context length recorded in the GGUF model's training metadata.
- `--max-tokens 0`: generate until the model emits EOS or the remaining context is exhausted.
- `--memory-budget-mib 0`: use currently available system/container memory while keeping 1 GiB of headroom for the OS and other processes.

You can set explicit values larger than the training context only when the model's RoPE/scaling configuration supports it; output quality and stability beyond the trained length are model-dependent. The runtime checks a KV-cache estimate and samples process RSS, but the guard is cooperative rather than an OS hard limit. No weights are bundled or fetched automatically: provide one GGUF file that you are licensed to use.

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
| `wb-llm` | The only model loader and inference backend; one shared model runtime |
| `wb-agent` | Up to five sequential coding roles sharing the same model |
| `wb-orchestrator` | Codebase snapshot and single-model coding-agent workflow |
| `wb-memory` | Working/project/long-term memory; data store only, no embedding model |
| `wb-tools` | Sandboxed tools and execution |
| `wb-search` | Search retrieval and source verification; no search/reranker model |
| `wb-index` | AST, symbol, and local code index; no embedding model |
| `wb-mcp` | MCP client/server |
| `wb-browser` | CDP and document reader |
| `wb-safety` | Policy engine and permission checks |
| `wb-eval` | Reproducible evaluations of the same configured model |
| `wb-cli` | `wb` command-line application |
| `wb-tui` | Terminal interface |
| `wb-gui` | Desktop interface |

Architectural decisions and dependency sources are recorded in [ADR 0001](docs/decisions/0001-phase-1-foundation.md), [ADR 0002](docs/decisions/0002-local-gguf-runtime.md), and [ADR 0003](docs/decisions/0003-single-model-architecture.md).

## Quality checks

Run locally:

```sh
cargo fmt --all -- --check
bash scripts/check-single-model.sh
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo audit
```

The repository commits `Cargo.lock` so local builds and CI use the same resolved dependency graph. Use `cargo update` only when intentionally refreshing dependencies, review the lockfile diff, and run the full quality checks before committing. CI uses `--locked` for build, test, and smoke-test commands to detect an out-of-date lockfile.

## Current limitations

- The native Rust GGUF runtime is CPU-only; CUDA, Metal, Vulkan and RPC backends are not enabled. The optional browser runtime uses WebAssembly and WebGPU where available.
- The memory guard is cooperative and does not enforce a hard RSS ceiling. Auto mode reserves 1 GiB for the OS, but actual native allocations can still spike between RSS samples.
- No model is bundled or downloaded automatically; users supply one licensed GGUF file.
- No official cross-platform native inference build has been validated on Windows/macOS yet.
- Browser project-folder scanning, Git workspace integration, sandboxed command execution, automatic file editing, index/RAG, MCP, native GUI, and TUI remain future implementation phases.
- Linux CI is not a substitute for Windows/macOS build tests.

Do not interpret the memory estimate as a guarantee that every GGUF model will fit. Test the exact model, context size and target machine before relying on its resource profile. Context beyond the model's trained length requires suitable RoPE/scaling support and may reduce output quality.


## Browser-local inference (Phase 4)

WB Code is adding an optional browser runtime under [web/](web/). It loads one user-selected GGUF file locally and runs inference in the browser through `@wllama/wllama` (llama.cpp WebAssembly, with WebGPU when available). The browser inference library runs its model worker separately from the UI; up to five coding roles are executed sequentially through that one loaded model instance.

The browser path does not upload model weights or prompts to an AI server. It is a separate runtime target from the existing native Rust CLI: one runtime is loaded per active application session, never one model per role. The browser path currently accepts a local GGUF file and optional pasted project context; automatic project-folder scanning and write-capable coding tools are not included yet.

The requested additional **1024 MiB (~1 GiB) RAM allowance** is treated as a soft resource target. Browsers do not expose a reliable free-RAM reading or a hard per-page RAM quota, so WB Code cannot guarantee or reserve that amount. Model loading can still fail or the browser may terminate a tab when the device is under memory pressure. Keep the OS and other applications' headroom in mind.

Run the browser app locally:

```sh
cd web
npm install
npm run dev
```

Build and test it:

```sh
npm test
npm run build
```

See [web/README.md](web/README.md) and [ADR 0004](docs/decisions/0004-browser-device-inference.md) for deployment headers, memory limits, privacy, and browser-runtime behavior.
