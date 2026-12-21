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

The optional `wb code --apply` mode uses all five roles over the same model. Implementer must produce one unified diff, Reviewer must inspect it, and Verifier must end with `PATCH_STATUS: READY` before a deterministic preview is shown. A separate exact `APPLY` confirmation is required before checkpointed writes. This model status is a workflow gate, not a security boundary; the diff parser, exact-path grants, and human confirmation remain authoritative. Build/test commands are not automatically run.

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
- Symlink checks followed by ordinary filesystem operations can have a time-of-check/time-of-use race if another local process concurrently changes the project tree. Use OS-specific handle-relative APIs and an actual sandbox before treating a hostile shared directory as isolated.

## Verification

Unit tests cover path traversal, protected filenames, missing-leaf handling, action-bound approvals, command denial/approval classification, credential redaction, bounded reads and recursive search, and checkpointed writes. Workspace CI remains responsible for formatting, Clippy, full tests, CLI smoke tests, the single-model architecture check, and RustSec audit.

No OS sandbox, network firewall, process-tree controller, or automatic agent-driven patch application is claimed by this ADR. The manually approved unified-diff command is a separate user-driven tool.
