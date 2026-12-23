# WB Code

**Author: WhiteBlack** · **License: MIT** · **Status: Phase 4 groundwork — approval-gated project tools**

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

The current foundation includes a Cargo workspace, validated configuration, structured logging, diagnostics, a CPU GGUF runtime, a sequential five-role coding workflow, and the first approval-gated project tools:

- A 15-crate workspace with explicit subsystem boundaries.
- Strict, versioned `wb.toml` configuration with Vietnamese defaults.
- `wb doctor` reports platform, logical CPU count, host/container memory and a clearly labelled profile heuristic.
- `wb config init|show` manages the starter configuration.
- One local GGUF runtime based on llama.cpp, with cached GGUF chat templates, split prefill/decode metrics, tuned prompt batching, CPU-by-default execution, and optional CUDA/Vulkan/WebGPU/Metal layer offload.
- A cooperative memory preflight using model dimensions, an estimated F16 KV cache, available RAM and process RSS sampling.
- GitHub Actions checks formatting, Clippy, tests, CLI smoke tests, RustSec advisories, and the single-model architecture rule.
- An independent policy crate blocks path traversal, symlink traversal, protected secret paths, shell interpreters, network tools, destructive filesystem commands, Git push/pull/fetch/clone, and destructive Git reset/clean.
- A tool crate exposes bounded directory listing, recursive text search and UTF-8 file reading; it redacts common credentials in returned content and supports approved file replacement with a backup under .wb/checkpoints.
- Direct process execution is never routed through a shell. Build/test/unknown commands require a matching approval grant, with execution timeout and bounded stdout/stderr.

The remaining workspace crates are documented scaffolds. They are not additional inference engines: `wb-agent` will implement one agent loop over the shared model; `wb-orchestrator` will sequence that loop and its tools. Memory, search, index, MCP, browser, safety, TUI, and GUI components must call through or supply data to that same application flow.

## Recommended local coding model: Qwen3.8-27B

WB Code's recommended single-model profile is **Qwen3.8-27B GGUF**. The official model is a dense 27B-parameter model with 64 layers and a native 262,144-token context. Its hybrid layout uses three Gated DeltaNet/linear-attention blocks for each full-attention block. The GGUF community listing identifies its architecture as `qwen35`; the pinned llama.cpp revision in this workspace includes that architecture.

Available community GGUF sizes include approximately 17.4 GB for Q4_K_M and 20.9 GB for Q5_K_M. Those are weight-file sizes, not total runtime requirements: reserve additional RAM/VRAM for context, KV cache, scratch buffers and the operating system. Q4_K_M is the practical starting point; choose Q5_K_M only when the machine has comfortable extra memory. WB Code does not download or load a second model automatically.

Qwen reports strong results on its coding/agentic evaluations (including SWE-bench Pro and Terminal Bench 2.1), but these are vendor-reported scores under a specified harness and do not guarantee the same results on this local runtime. The base model is Apache-2.0. Review the license and source of the exact GGUF quantization you download.

WB Code starts with one GGUF, one loaded `LocalModel`, one shared inference runtime and up to five sequential prompt-specialized roles. The current coding path sends text source/task context; the model's vision capability is not yet wired into image/video project input. Thinking is disabled in the streamed coding path so private reasoning tokens are not printed to the terminal.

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
cargo run -p wb-cli -- tools list --project . .
cargo run -p wb-cli -- tools read --project . README.md
cargo run -p wb-cli -- tools search "TODO" --project . --path crates
cargo run -p wb-cli -- tools status
cargo run -p wb-cli -- run --help
cargo run -p wb-cli -- code --help
```

Run the one local GGUF model (download exactly one model file separately and review its license):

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
  --agent-max-tokens 2048 \
  --context-tokens 0 \
  --memory-budget-mib 0
~~~

The five roles are Architect/Planner, Codebase Analyst, Implementer, Adversarial Reviewer, and Test/Verification Lead. All roles execute sequentially through one mutable reference to the same loaded model. Each role receives a bounded handoff from previous roles and the same deterministic, read-only source snapshot. The source scan skips build/dependency directories, sensitive credential paths and symlinks; common credential assignments are redacted before snapshot text reaches the model. Snapshot capacity scales with the loaded GGUF context (up to one byte per context token, capped at 512 KiB), and individual file excerpts are capped at 64,000 characters. The model's own Jinja/chat template is cached once and used to separate role policy (system message) from task/source/handoffs (user message); user spans are tokenized as plaintext so source text cannot forge control tokens. A safe plaintext fallback is retained for models without usable templates. Default per-role output is 2,048 tokens and is automatically reduced to at most one-eighth of the model context for smaller-context models. The workflow prints per-role token and memory metrics. By default, agents only analyze and propose; they never modify project files. To opt into gated changes, append `--apply` to the `wb code` command. All five roles still run sequentially on the same single model: Implementer emits one unified diff, Reviewer must finish with `REVIEW_STATUS: CLEAN`, and Verifier must finish with `PATCH_STATUS: READY`. WB Code verifies SHA-256 fingerprints for the exact full files the model read, validates every hunk, previews paths/change counts, and asks you to type `APPLY` before checkpointed writes. Fingerprints are checked at preview and again immediately before writing. `--apply` is blocked when the source snapshot is empty or truncated. Agent patches are restricted to files actually present in the source snapshot. Directory scans stop at 20,000 entries instead of allocating an unbounded listing; the shared file reader accepts at most 2 MiB and re-checks the opened file/path identity after reading. Writes preserve ordinary permission bits but strip setuid/setgid bits, compare the current file with the prepared original, verify the checkpoint copy, and refuse rollback over newer external edits. Patches are limited to 64 existing UTF-8 files and 32 MiB aggregate original/result content. A missing/invalid diff, non-READY status, concurrently changed file, or cancelled confirmation prevents that file from being overwritten. Build/test commands are not run automatically. Example: `wb code --model ./models/your-one-model.gguf --project . --task "Fix the parser bug" --agents 5 --apply`.

The --agents option accepts 1 through 5. The --agent-max-tokens option caps output separately for each role to prevent the team from consuming the whole context window in every pass. The model weights are loaded once; per-completion inference contexts are temporary runtime state associated with that same model.

The runtime streams decoded UTF-8 chunks to stdout and prints prefill throughput, decode throughput, end-to-end latency, selected GPU layer count, context and memory metrics to stderr. A zero setting selects an automatic resource-aware value:
- `--context-tokens 0`: ask llama.cpp `fit_params` to choose a context that fits the currently available CPU/GPU memory, up to the GGUF training context. This applies to CPU-only runs too.
- `--max-tokens 0`: generate until the model emits EOS or the remaining fitted context is exhausted.
- `--memory-budget-mib 0`: use currently available system/container memory while keeping 1 GiB of headroom for the OS and other processes.
- `--batch-size 0`: use a 2,048-token prompt batch (capped by context) with a 512-token micro-batch to bound scratch memory.

You can set explicit values larger than the training context only when the model's RoPE/scaling configuration supports it; output quality and stability beyond the trained length are model-dependent. The runtime checks a KV-cache estimate and samples process RSS, but the guard is cooperative rather than an OS hard limit. No weights are bundled or fetched automatically: provide one GGUF file that you are licensed to use.

Build the executable with the CPU backend (default):

```sh
cargo build --release -p wb-cli
```

Optional GPU backends are compile-time choices. Build only the backend supported by your GPU and driver:

```sh
# NVIDIA CUDA
cargo build --release -p wb-cli --features wb-llm/cuda

# Vulkan on supported Windows/Linux GPUs
cargo build --release -p wb-cli --features wb-llm/vulkan

# WebGPU
cargo build --release -p wb-cli --features wb-llm/webgpu

# Apple Metal
cargo build --release -p wb-cli --features wb-llm/metal
```

Example for the recommended Qwen3.8-27B Q4_K_M GGUF:

```sh
wb code --model ./models/Qwen3.8-27B-Q4_K_M.gguf --project . \
  --task "Audit and fix the highest-impact bug" --agents 5 \
  --gpu-layers-auto --context-tokens 0 --batch-size 2048
``

`--gpu-layers-auto` uses llama.cpp's no-allocation fit probe to select an available GPU layer count and context. `--gpu-layers N` requests a specific layer count and is validated against the device fit. CPU-only builds remain the default and reject GPU flags instead of pretending to offload. The host-memory estimate for hybrid models is conservative and cooperative; the actual allocator/driver remains authoritative.

The binary is named `wb` and is written under `target/release/` (or `target/debug/` for a debug build).

### Policy-gated tools

The CLI can inspect a project without invoking a model:

```sh
wb tools list --project . src
wb tools read --project . crates/wb-core/src/config.rs
wb tools search "TODO" --project . --path crates --limit 100
wb tools apply-patch --project . changes.diff
wb tools status --project .
```

Direct process execution uses an executable and argument vector, never a shell command string:

```sh
wb tools exec --project . -- cargo test --workspace
```

A manually supplied unified diff can be previewed and applied with `wb tools apply-patch --project . changes.diff`; the CLI checks every context line, asks for the exact word `APPLY`, checkpoints each file and attempts group rollback on ordinary write errors. This first patch engine modifies existing UTF-8 text files only; it does not create/delete/rename files, accept fuzzy context, or auto-apply model output. Only a narrow Git status query (and local branch-name listing) is allowed without approval. Git diff/log/show and other operations require typing `YES` because repository-local Git configuration can activate external helpers. Build/test and unknown programs also require approval. Shell interpreters, common network utilities, Git network operations, destructive filesystem commands, `git clean`, and `git reset --hard` are denied. File writes through the library require an approval grant that is bound to the exact action and project-relative target; replacing an existing file creates a backup under `.wb/checkpoints`.

This is a policy-gated process runner, **not an OS sandbox**. An approved build or test can execute repository scripts with the current user's filesystem permissions. Process timeouts kill the direct child; they are not a kernel-enforced process-tree or resource boundary. Use operating-system sandboxing for untrusted repositories.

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

The Balanced/Power recommendation remains a heuristic. The local GGUF runtime uses llama.cpp's memory-fit probe in context-auto mode, followed by a cooperative preflight estimate based on model dimensions, estimated full-attention KV layers (with a hybrid safety margin), host-resident weight share, native-runtime reserve, and current process/system memory. In auto mode it fits context up to the model's training limit and preserves 1 GiB of system headroom. It samples process RSS during generation and stops after a sample exceeds the configured budget. This is a **cooperative guard, not an operating-system hard cap**: native allocation spikes can happen between samples, memory mapping changes residency, and non-standard model architectures may differ from the estimate.

## Workspace layout

| Crate | Responsibility |
|---|---|
| `wb-core` | Shared configuration and core types |
| `wb-llm` | The only model loader and inference backend; one shared model runtime |
| `wb-agent` | Up to five sequential coding roles sharing the same model |
| `wb-orchestrator` | Codebase snapshot and single-model coding-agent workflow |
| `wb-memory` | Working/project/long-term memory; data store only, no embedding model |
| `wb-tools` | Bounded project file tools and approval-gated direct process execution (not an OS sandbox) |
| `wb-search` | Search retrieval and source verification; no search/reranker model |
| `wb-index` | AST, symbol, and local code index; no embedding model |
| `wb-mcp` | MCP client/server |
| `wb-browser` | CDP and document reader |
| `wb-safety` | Model-independent path/action policy, approval grants, command classification and secret redaction |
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

- CPU remains the default build. CUDA, Metal, Vulkan and WebGPU are opt-in Cargo features; a CPU-only binary does not claim GPU acceleration.
- The memory guard is cooperative and does not enforce a hard RSS ceiling. Auto mode reserves 1 GiB for the OS, but actual native allocations can still spike between RSS samples.
- No model is bundled or downloaded automatically; users supply one licensed GGUF file.
- No official cross-platform native inference build has been validated on Windows/macOS yet.
- `wb code --apply` is opt-in and human-gated: a complete snapshot, one unified diff, Reviewer/Verifier approval, exact `APPLY` confirmation, bounded patch size, checkpoint verification and optimistic concurrency checks are required. It preserves basic file permissions and refuses rollback over newer external edits; it does not automatically run builds/tests.
- OS-enforced sandboxing, process-tree limits, and a network firewall are not implemented. The current runner is bounded and approval-gated, but approved project commands execute with the user's operating-system permissions.
- Filesystem path and inode checks reduce symlink/path-swap races, but standard path-based filesystem APIs cannot provide a hard guarantee against a hostile local process racing directory replacements.
- Index/RAG, MCP, browser integration, GUI, and TUI remain future implementation phases.
- Linux CI is not a substitute for Windows/macOS build tests.

Do not interpret the memory estimate as a guarantee that every GGUF model will fit. Test the exact model, context size and target machine before relying on its resource profile. Context beyond the model's trained length requires suitable RoPE/scaling support and may reduce output quality.
