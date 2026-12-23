# ADR 0004: Safe workspace file tools

- Status: accepted
- Phase: 4 foundation
- Scope: project-scoped text reads, previews, and explicit file writes

## Context

The Phase 3 coding workflow can inspect a bounded source snapshot and produce implementation proposals, but it cannot safely interact with project files. Before adding automatic model-directed edits or command execution, WB Code needs a small deterministic file API with explicit boundaries and testable failure behavior.

WB Code remains a single-user, local-first application. File tools must not load a model, make AI calls, or introduce a second inference path. The one configured GGUF model remains the only reasoning engine.

## Decision

The `wb-tools` crate owns a `Workspace` API for opening a project, reading bounded UTF-8 text files, previewing full-file replacements without mutation, and applying one explicitly requested create/replace after checking the exact prior file state.

The API rejects absolute paths, parent/current-directory traversal, `.git`, symbolic-link path components, and non-regular targets. Parent directories must already exist. A per-file byte limit applies, and binary/NUL-containing data is rejected. New files must be absent; replacements must match exact prior UTF-8 contents. Output is staged and synced in the destination directory. Existing file permissions are preserved.

The API does not execute shell commands, call external services, load models, or automatically apply model output. The Phase 3 `wb code` command remains read-only until a later phase connects structured model proposals to previews, user approval, and this apply API.

## Consequences

- File operations have a focused, unit-testable owner instead of leaking into the inference runtime or orchestrator.
- A caller can display a preview and request explicit approval before a write. Stale edits fail with a conflict instead of silently overwriting changed content.
- A sequence of edits is not a cross-file transaction; callers must recover if a later file operation fails.
- Path validation rejects observed symlinks but is not a hardened OS sandbox against a hostile process concurrently replacing filesystem entries. Callers should avoid concurrent external writers to the same project while applying changes.
- Shell/process execution, unified-diff application, automatic edit loops, multi-file rollback, and platform-specific sandboxing remain future decisions.
