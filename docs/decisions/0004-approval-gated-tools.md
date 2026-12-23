# ADR 0004 — Approval-gated project tools and independent safety policy

- **Date:** 2026-12-21
- **Status:** Accepted for Phase 4 groundwork
- **Scope:** Project path access, direct process execution, approval, and credential redaction

## Context

The Phase 3 coding workflow can inspect a bounded project snapshot and produce recommendations, but it does not modify source files. A useful next step is to expose deterministic file and process tools without allowing model-generated text to override safety policy.

The model, source files, command output, repository metadata, and retrieved documents are untrusted. The safety checks therefore live in `wb-safety`, outside the model prompt and separate from the agent loop.

## Decision

1. **Policy outside the model.** `wb-safety` is a deterministic Rust library. The model cannot change its rules through a prompt or tool result.
2. **Project-relative paths only.** Paths are resolved against one canonical project root. Absolute paths, parent traversal, symlinks, protected metadata directories, and likely secret files are rejected.
3. **Read-only by default.** Listing, bounded UTF-8 reads, and bounded recursive text search are permitted. Search and agent source snapshots skip generated/dependency directories, symlinks, and protected credential paths. Common credential assignments are redacted before file contents, search matches, source snapshots, or process output are returned to the caller or supplied to the local model.
4. **Explicit approval for mutation and execution.** File replacement, Git mutations, and commands that may execute project code require a grant tied to the exact action and target. The host must obtain human confirmation before issuing that grant.
5. **Deny high-risk actions.** Shell interpreters, common network utilities, Git network operations, destructive filesystem commands, `git clean`, and `git reset --hard` are denied by this first policy layer.
6. **Direct process invocation only.** `wb-tools` passes the executable and argument vector to the operating system; it never constructs or invokes a shell command string. It clears the inherited environment and restores a small execution allowlist.
7. **Bounded execution.** The process runner has a caller-supplied timeout (1–3600 seconds) and caps retained stdout/stderr output (at 1 MiB). It continues draining pipes after the retention cap to avoid blocking the child.
8. **Recoverable file replacement.** Approved writes stage a temporary file in the destination directory. Existing content is checkpointed under `.wb/checkpoints` before replacement; ordinary replacement failures attempt to restore the previous file.

## CLI entry points

- `wb tools list --project . src`
- `wb tools read --project . crates/wb-core/src/config.rs`
- `wb tools status --project .`
- `wb tools apply-patch --project . changes.diff`
- `wb tools exec --project . -- cargo test --workspace`

The patch CLI validates all unified-diff context before showing a per-file summary, then asks for the exact word `APPLY`. It applies only existing UTF-8 files, requires an exact-path approval for every file, checkpoints each previous version, and attempts to roll back earlier writes if a later write fails. It rejects fuzzy matches, path traversal, renames, creates/deletes, binary files, mixed line endings, and no-newline markers. This is best-effort rollback, not crash-atomic multi-file transaction support.

The coding inference path initializes the GGUF-provided Jinja chat template once per loaded model and reuses it for all sequential roles. Role instructions are sent as a system message; task, repository snapshot and previous-role handoffs remain user content. Template-aware tokenization marks untrusted source/user spans as plaintext so source text cannot forge special control tokens. A safe plaintext fallback is used when no usable template exists. Project snapshot capacity scales with model context (one byte per token, bounded at 1 KiB–512 KiB), with per-file excerpts capped at 64,000 characters and a default per-role output cap of 2,048 tokens.

The optional `wb code --apply` mode uses all five roles over the same model. Implementer must produce one unified diff, Reviewer must end with `REVIEW_STATUS: CLEAN`, and Verifier must end with `PATCH_STATUS: READY` before a deterministic preview is shown. Each included file has a SHA-256 fingerprint of its exact raw bytes; preview and apply re-read targets and reject any mismatch, including edits outside the diff hunk. A separate exact `APPLY` confirmation is required before checkpointed writes. Apply is blocked when the source snapshot is empty or truncated, and the agent-generated patch may only target files explicitly included in that snapshot. Directory enumeration is bounded at 20,000 entries per directory, and the shared no-follow reader is capped at 2 MiB per file with path/handle identity rechecks after reading. Patch application is limited to 64 existing UTF-8 files and 32 MiB aggregate original/result content. Before replacement, the writer compares the current source with the prepared original, verifies the renamed checkpoint against that original, preserves only ordinary permission bits (never setuid/setgid), and checks checkpoint directory identity before recovery/rollback. Rollback verifies both the checkpoint and exact post-write contents; if an external editor changed the file, rollback leaves it untouched and preserves the checkpoint. Parent paths are re-canonicalized before mutation and rollback. This model status is a workflow gate, not a security boundary; the diff parser, exact-path grants, and human confirmation remain authoritative. Build/test commands are not automatically run.

The CLI asks for the exact word `YES` before executing commands classified as requiring approval. Only narrowly parameterized Git status and branch-list queries can run without approval. Git diff/log/show require approval because repository-local configuration can activate external helpers; Git fsmonitor is explicitly disabled for managed Git invocations. Denied commands fail closed.

## Alternatives considered

1. **Allow the model to run arbitrary shell text:** rejected because shell parsing, quoting, redirection, command chaining, and prompt injection enlarge the attack surface.
2. **Allow writes or builds automatically inside the project directory:** rejected because project-local scripts can have effects outside the root and a path allowlist is not an execution sandbox.
3. **Require approval for every read operation:** rejected as excessive friction for bounded source inspection; reads still use canonical-root checks and protected-path rules.

## Limitations and risks

- This layer is **not an OS-enforced sandbox**. An approved build/test or other direct executable runs with the current user's operating-system permissions and may access files outside the project.
- Killing the direct child on timeout does not guarantee descendant-process termination or provide CPU/RAM quotas.
- The command denylist is not a network firewall. A user-approved interpreter or build tool may still have network capabilities; never interpret the policy as proof that network access is impossible.
- Filename and output redaction are conservative heuristics, not a full secret scanner. The application must continue to avoid logging raw secrets.
- The two-rename replacement flow has a crash window between moving the original into the checkpoint directory and installing the new file. Recovery tooling should be added before enabling automatic edits from agents.
- The path layer re-canonicalizes parents, rechecks directory identity, and uses a bounded reader that compares file device/inode on Unix after opening. Patch writes compare the prepared source with the live file and verify the checkpoint after rename; rollback checks both the checkpoint and post-write contents before restoring. These checks substantially narrow accidental and common path-swap races, but path-based filesystem APIs still cannot eliminate every time-of-check/time-of-use race against a hostile local process. OS-specific handle-relative APIs (for example, `openat2` with strict resolution flags) and an actual sandbox are still required before treating a hostile shared directory as isolated.

## Local model and device-aware fitting

The recommended model profile is Qwen3.8-27B GGUF, kept as the only loaded model. The official model card describes a dense 27B-parameter, 64-layer hybrid architecture with three Gated DeltaNet/linear-attention blocks per full-attention block and a native 262,144-token context. The community GGUF listing labels the architecture `qwen35`; the llama.cpp submodule pinned by `llama-cpp-4` v0.9.0 contains the `qwen35` model implementation.

The runtime invokes llama.cpp `fit_params` when GPU offload is requested or `context_tokens=0`. It probes with no model allocation held after the fit step, preserves the fitted parameter buffers through model loading, and uses the selected context even in CPU-only auto mode. Manual `gpu_layers` requests are kept exact; automatic mode can choose a different GPU layer count. Optional CUDA, Vulkan, WebGPU and Metal Cargo features leave CPU-only as the default build.

Qwen35 is hybrid. The model exposes `is_hybrid()`, and its scalar `full_attention_interval` metadata is used where available. The upstream implementation defaults to one full-attention block per four layers when no recurrent-layer array is present. Since llama-cpp-rs 0.9.0 does not expose that GGUF array as a typed model API, the preflight KV estimate adds a 50% margin to the interval-derived count; llama.cpp's fit probe and the live RSS guard remain authoritative. Host weight share after GPU offload is also an estimate, not exact tensor residency. This guard is deliberately cooperative, not an OS memory limit.

Prompt prefill uses a configurable batch (default 2,048) and a 512-token micro-batch. CLI output is buffered and flushed in 4 KiB blocks. Generation metrics separate prompt prefill throughput from decode throughput and total latency. Flash Attention is not claimed because this Rust wrapper does not yet expose a validated context flag for it.

## Verification

Unit tests cover path traversal, protected filenames, missing-leaf handling, action-bound approvals, command denial/approval classification, credential redaction, symlink-resistant bounded reads, recursive search, exact-context multi-file patches, concurrent-edit protection, permission preservation, checkpoint verification and rollback. Workspace CI remains responsible for formatting, Clippy, full tests, CLI smoke tests, the single-model architecture check, and RustSec audit.

No OS sandbox, network firewall, or process-tree controller is claimed by this ADR. Agent-proposed patches are opt-in and still require a complete snapshot, deterministic diff validation, and explicit human confirmation; this is not equivalent to an OS sandbox.
