# ADR 0006: bounded text patches and protected secret paths

- Status: Accepted
- Date: 2026-12-24
- Scope: wb-tools, project snapshot collection, and the CLI approval flow

## Context

Full-file replacement plans force the model to regenerate content that is unchanged, waste output tokens, and increase accidental edit risk. Prompt-only instructions not to touch credentials are not sufficient because model output is untrusted.

## Decision

- Existing-file changes prefer literal text patches with 1-32 match/replacement pairs. The anchor must be visible in that file's exact source excerpt and unique in the complete captured file.
- The orchestrator captures exact full-file states for up to 8 MiB per project scan. These bytes are not copied into the model's patch response; they become the exact precondition for preview and write-time conflict checks.
- Every patch is applied in memory before preview. A missing or ambiguous anchor rejects the entire plan before any file is written.
- New files continue to use complete content. Full-file replacement remains available as an explicit fallback.
- The workspace file layer blocks `.env*`, common credential directories/files, SSH private-key names, and common certificate/private-key extensions for both reads and writes.
- The project source scanner applies the same path protection before reading files into model context.
- The existing explicit `APPLY` confirmation and sequential multi-file application semantics remain unchanged.

## Consequences

Patch plans reduce generated output for localized edits while preserving exact-file conflict detection. Secret protections are enforced by code rather than prompt policy alone. The snapshot cap bounds the additional memory retained during planning. These controls are conservative and do not claim to identify every possible secret format; projects should still keep credentials outside source trees.
