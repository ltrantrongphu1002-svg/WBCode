# WB Code

**Author: WhiteBlack** · **License: MIT** · **Status: Studio + local model + Agent Skills preview — feature branch validation**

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

The foundation and local inference slice provide a Cargo workspace, validated configuration, structured logging, diagnostics, and a CPU GGUF runtime:

- A 16-crate workspace with explicit subsystem boundaries.
- Strict, versioned `wb.toml` configuration with Vietnamese defaults.
- `wb doctor` reports platform, logical CPU count, host/container memory and a clearly labelled profile heuristic.
- `wb config init|show` manages the starter configuration.
- One CPU-only GGUF runtime based on llama.cpp, with token streaming and generation metrics.
- A cooperative memory preflight using model dimensions, an estimated F16 KV cache, available RAM and process RSS sampling.
- `wb-tools` provides bounded UTF-8 workspace reads, non-mutating edit previews, exact-state-guarded create/replace/patch operations, and hard path blocks for environment secrets, credential stores, and private keys.
- `wb-index` parses bounded Rust source files into a deterministic AST symbol index with qualified names and line spans; the coding team and edit planner receive compact navigation hints.
- `wb-skills` installs and validates project-local Agent Skills (`.wb/skills/*/SKILL.md`) from explicit public GitHub folder URLs; Skills are never executed and are injected as bounded, untrusted guidance.
- `wb-gui` has a lightweight Tauri 2 desktop shell with Explorer, text editor, safe save/create, quick-open, Skills manager and a single local GGUF streaming chat panel. The model lives on one dedicated worker thread; inference is serial and CPU-only.
- GitHub Actions checks formatting, Clippy, tests, CLI smoke tests, RustSec advisories, and the single-model architecture rule.

`wb-agent` implements up to five sequential coding roles; `wb-orchestrator` supplies the shared read-only source snapshot and injects AST-derived Rust symbol locations into each role's context. The same loaded model also proposes structured edits, which `wb-tools` validates and previews before the CLI requests explicit approval. Rust indexing is bounded to 2 MiB of source input per scan; invalid Rust files are skipped and counted. The remaining memory, MCP, browser, safety and TUI crates remain separate capability work; none may load another model.

## Requirements

- Rust stable **1.95 or newer** (the current `sysinfo` dependency sets the workspace minimum).
- Cargo.
- A C/C++17 toolchain, clang/libclang, CMake, and Ninja for building the llama.cpp backend.
- Windows, macOS, and Linux are intended targets. Linux quality CI and the native Windows x64 preview build (`wb.exe` + `wb-studio.exe`) pass on this feature branch; macOS runtime build and real GGUF inference remain unverified.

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
cargo run -p wb-cli -- bench --help
cargo run -p wb-cli -- skills --help
cargo run -p wb-cli -- search --help
cargo run -p wb-cli -- index --help
```

Run the one local GGUF model on CPU (obtain model weights separately and review their license):
Run a repeatable local benchmark before tuning runtime options:

```sh
cargo run --release --locked -p wb-cli -- bench \
  --model ./models/your-one-model.gguf \
  --context-tokens 0 \
  --threads 0 \
  --threads-batch 0 \
  --warmup 1 \
  --runs 3 \
  --max-tokens 128 \
  --json
```

The report records the model SHA-256, model-load time, TTFT, prompt prefill throughput, decode throughput, peak process RSS, selected context, generation threads, and prompt/batch threads. `--threads-batch 0` mirrors `--threads`; explicit values let you measure prompt evaluation separately without assuming more threads are always faster. This build is CPU-only, so GPU/VRAM fields are explicitly unavailable. The benchmark does not modify or quantize model weights. See [docs/benchmarks.md](docs/benchmarks.md) before comparing results.


```sh
cargo run --release -p wb-cli -- run \
  --model ./models/your-one-model.gguf \
  --prompt "Explain this Rust function and suggest improvements." \
  --context-tokens 0 \
  --max-tokens 0 \
  --memory-budget-mib 0
```

WB Code uses the chat template stored in GGUF metadata by default. If the model does not include usable chat-template metadata, provide a reviewed local Jinja template with `--chat-template ./templates/chat.jinja` (supported by both `run` and `code`). The template file is read locally, must be UTF-8, non-empty and at most 256 KiB. System policy and user/project content are passed as separate messages; user/source spans are tokenized as plaintext so strings such as `<|im_start|>` inside repository files do not become control tokens. The rendered conversation adds BOS exactly once.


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

To ask the same model for a structured file-edit plan, preview it, and require an explicit approval before writing:

~~~sh
cargo run --release -p wb-cli -- code \
  --model ./models/your-one-model.gguf \
  --project . \
  --task "Implement the smallest safe fix for the issue you found." \
  --agents 5 \
  --edit \
  --edit-plan-max-tokens 2048
~~~

Without `--edit`, the workflow stays read-only. With `--edit`, the same loaded model produces a bounded JSON plan. Existing-file changes use minimal literal patches anchored to source text visible in the prompt; WB Code applies those patches to the captured full file state, rejects missing or ambiguous anchors, re-checks the exact original content, displays the resulting preview, and writes only after the user types `APPLY`. New files still use complete content. Plans are limited to 12 files, 32 patches per file, and 512 KiB of combined patch/content bytes. Exact source snapshots are capped at 8 MiB per project scan. Each file is revalidated at write time. Multi-file application is sequential rather than transactional, so a later conflict can leave earlier approved files already applied.

The five roles are Architect/Planner, Codebase Analyst, Implementer, Adversarial Reviewer, and Test/Verification Lead. All roles execute sequentially through one mutable reference to the same loaded model. Each role receives a bounded handoff from previous roles and the same deterministic, read-only source snapshot. The source scan skips build/dependency directories, follows no symlinks, and caps context to a portion of the model's configured context window. The workflow prints per-role token and memory metrics. In this initial implementation, agents analyze and propose changes; they do not write or modify project files automatically.

The --agents option accepts 1 through 5. The --agent-max-tokens option caps output separately for each role to prevent the team from consuming the whole context window in every pass. The model weights are loaded once; per-completion inference contexts are temporary runtime state associated with that same model.

The runtime streams decoded UTF-8 chunks to stdout and prints context/RAM/token metrics to stderr. It uses GGUF chat-template metadata automatically; `--chat-template FILE` can override it with a UTF-8 Jinja template (maximum 256 KiB). System policy and user/source content are passed as separate chat messages; the binding tokenizes template spans as control markup and untrusted input spans as plaintext, and adds BOS exactly once. A zero setting means automatic maximum for the selected model and machine:
- `--context-tokens 0`: automatically select the largest context not exceeding the GGUF training limit that fits the cooperative process-memory budget and RAM still available after model load. This is an estimate, not a hard OS memory limit.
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

## Agent Skills

Install a project-local skill from a folder in a public GitHub repository that contains `SKILL.md`:

```sh
wb skills list --project .
wb skills install https://github.com/OWNER/REPO/tree/main/path/to/skill --project .
wb skills show rust-review --project .
wb skills remove rust-review --project .
```

Skills are stored under `.wb/skills/`. `wb skills scan` resolves mutable branches to an immutable commit SHA, downloads bounded text files into memory, and runs static heuristics before writing anything. Prompt override, secret-exfiltration, destructive commands, and encoded/dynamic execution patterns can block installation; script assets trigger review. `wb skills install` only installs a clean bundle, or a warning-only bundle after explicit `--allow-review`, and pins the reviewed commit. This is a static heuristic gate, not antivirus or proof of safety. Bundles are capped at 128 files and 2 MiB; symlinks, hidden paths and binary assets are rejected. Scripts/resources are never automatically executed. Installed instructions are untrusted and lower priority than user/security instructions.

## Offline search and project scale

Build a local project index and search source/documents without a network connection:

```sh
wb index --project .
wb search "authentication middleware" --project .
```

Search the web explicitly when connected, or use only cached web results while offline:

```sh
wb search "Rust ureq redirect configuration" --web --project .
wb search "Rust ureq redirect configuration" --web --offline --project .
```

The local index is stored under `.wb/search/`, skips protected credential/secret paths, symlinks and generated folders, and is bounded by file count and bytes. Web results use an HTTPS search provider, are filtered to public HTTPS destinations and cached locally for offline reuse. WB Code does not fetch result pages automatically or execute their content. Offline mode never attempts a network request; without a cached query it reports that no offline result is available.

Coding workflows classify repositories as Tiny, Small, Medium or Large from discovered source-file count and estimated source size. The scan budget, selected source files, Rust symbol indexing budget, Skills context budget and recommended sequential coding roles adapt to the profile. Use `--agents 0` (default) for automatic role selection or explicitly request 1–5 roles with `--agents`.
## WB Studio desktop

WB Studio is a Tauri 2 desktop application using the operating system WebView rather than bundling Chromium. Its UI is static HTML/CSS/JavaScript without a large frontend framework or CDN dependency. The desktop shell includes project Explorer, bounded text-file editor, exact-version saves, file creation, quick-open (`Ctrl+P`), and Agent Skills management. The assistant can load exactly one user-selected GGUF model on CPU and stream coding chat from that same runtime. Chat context includes a bounded project snapshot, the Rust AST index, and installed Skills. Model generations are serialized by one worker thread.

Build and run the desktop app:

```sh
cargo run --release -p wb-gui --features desktop --bin wb-studio
```

On Linux, install the Tauri/WebKitGTK development packages as documented by Tauri before building. The Windows x64 desktop preview build has passed CI; the macOS desktop build still needs its own CI validation. The current editor is a lightweight source-text editor rather than Monaco; syntax-language services, debugger/terminal process runner, integrated Git operations, AI patch previews in the GUI, and remaining agent workflow controls are still being developed. The Terminal panel is informational only and does not execute shell commands in this preview.
## Windows preview package

The feature branch includes a GitHub Actions workflow that builds native Windows x64 versions of `wb.exe` and `wb-studio.exe`, then packages them with checksums. The first fully successful build is [run #53314483660](https://github.com/ltrantrongphu1002-svg/WBCode/actions/runs/53314483660) on commit `9a8e24f`; Linux quality checks also passed in [run #53314483667](https://github.com/ltrantrongphu1002-svg/WBCode/actions/runs/53314483667). Download the `WBCode-Windows-x64` artifact from a successful **Windows preview build** run. This is an unsigned preview ZIP, not an installer; see [docs/BUILD-WINDOWS.md](docs/BUILD-WINDOWS.md). It requires a separate user-supplied GGUF model and does not download model weights.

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

The Balanced/Power recommendation remains a heuristic. The CPU GGUF runtime adds a preflight estimate based on GGUF file size, model dimensions, an estimated F16 KV cache, a native-runtime reserve, and current process/system memory. In auto mode, the runtime binary-searches for the largest context not exceeding the model's training context whose estimated KV cache and runtime reserve fit both the cooperative process budget and RAM available after the model is loaded. The automatic budget preserves 1 GiB of system headroom. It samples process RSS during generation and stops after a sample exceeds the configured budget. This is a **cooperative guard, not an operating-system hard cap**: native allocation spikes can happen between samples, memory mapping changes residency, and non-standard model architectures may differ from the estimate.

## Workspace layout

| Crate | Responsibility |
|---|---|
| `wb-core` | Shared configuration and core types |
| `wb-llm` | The only model loader and inference backend; one shared model runtime |
| `wb-agent` | Up to five sequential coding roles sharing the same model |
| `wb-orchestrator` | Codebase snapshot and single-model coding-agent workflow |
| `wb-memory` | Working/project/long-term memory; data store only, no embedding model |
| `wb-tools` | Project-scoped UTF-8 reads, previews, and guarded create/replace; no shell execution |
| `wb-search` | Bounded offline project index, local source search, safe HTTPS web search and cache; no search/reranker model |
| `wb-index` | Rust AST/symbol index and bounded local lookup; no embedding model |
| `wb-skills` | Project-local Agent Skills discovery and secure GitHub folder installer; no skill execution |
| `wb-mcp` | MCP client/server |
| `wb-browser` | CDP and document reader |
| `wb-safety` | Policy engine and permission checks |
| `wb-eval` | Reproducible evaluations of the same configured model |
| `wb-cli` | `wb` command-line application |
| `wb-tui` | Terminal interface |
| `wb-gui` | Tauri desktop coding workspace |

The AST index is a navigation aid, not a substitute for reading the referenced source; it does not resolve macros, generated code, conditional compilation, or cross-language symbols. Its file and symbol ordering is deterministic.

Architectural decisions and dependency sources are recorded in [ADR 0001](docs/decisions/0001-phase-1-foundation.md), [ADR 0002](docs/decisions/0002-local-gguf-runtime.md), [ADR 0003](docs/decisions/0003-single-model-architecture.md), and [ADR 0004](docs/decisions/0004-safe-workspace-file-tools.md).

## Quality checks

Run locally:

```sh
cargo fmt --all -- --check
bash scripts/check-single-model.sh
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo audit
```

The repository commits `Cargo.lock` so local builds and CI use the same resolved dependency graph. Use `cargo update` only when intentionally refreshing dependencies, review the lockfile diff, and run the full quality checks before committing. CI uses read-only repository permissions, actions pinned to immutable commit SHAs, and `--locked` for build, test, and smoke-test commands; it never regenerates or pushes the lockfile. The opt-in real-model integration smoke test runs when `WB_TEST_MODEL` points to an existing local GGUF file. Set `WB_TEST_CHAT_TEMPLATE` to a local UTF-8 Jinja file only when that model lacks chat-template metadata. Tests never download model weights.

## Current limitations

- Inference is CPU-only in this phase; CUDA, Metal, Vulkan and RPC backends are not enabled.
- The memory guard is cooperative and does not enforce a hard RSS ceiling. Auto mode reserves 1 GiB for the OS, but actual native allocations can still spike between RSS samples.
- No model is bundled or downloaded automatically; users supply one licensed GGUF file.
- The Windows x64 preview build is validated in CI and packaged as a 14-day GitHub Actions artifact. macOS native inference builds remain unvalidated, and real GGUF inference is still unverified without a test model.
- Model-generated edits are opt-in through `wb code --edit`; patch anchors must be visible and unique, path-level secret protections are enforced by `wb-tools`, and the CLI requires the exact `APPLY` confirmation. Multi-file application is sequential and is not an all-or-nothing transaction.
- Rust AST indexing currently covers Rust declarations only; other languages remain in the source snapshot without language-specific AST parsing.
- Shell/process execution, automated test/diagnostic loops, integrated MCP/browser actions, syntax-aware editor services, GUI patch-review UX, and TUI remain future work.
- Linux CI is not a substitute for Windows/macOS build tests.

Do not interpret the memory estimate as a guarantee that every GGUF model will fit. Test the exact model, context size and target machine before relying on its resource profile. Context beyond the model's trained length requires suitable RoPE/scaling support and may reduce output quality.
