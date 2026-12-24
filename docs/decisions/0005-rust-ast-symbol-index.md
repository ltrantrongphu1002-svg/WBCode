# ADR 0005: bounded Rust AST symbol index

- Status: Accepted
- Date: 2026-12-24
- Scope: wb-index, wb-orchestrator, and project snapshot collection

## Context

The coding roles previously received a deterministic text snapshot but had no structured declaration map. Finding a function or type in a medium-sized Rust project therefore depended on the model scanning raw files and remembering names from the prompt. A separate embedding or reranking model would violate WB Code's one-model architecture and add memory cost.

## Decision

- Implement a deterministic Rust declaration index in wb-index using the syn parser.
- Index functions, modules, structs, enums, unions, traits, impl methods, trait methods, constants, statics, types, and named macros with qualified names and source line spans.
- Collect at most 2 MiB of Rust source per project scan for AST parsing. Count malformed files and continue indexing remaining source.
- Feed a compact, context-budgeted symbol listing into all sequential coding roles and the same-model edit planner.
- Treat index records as navigation hints only. Source text remains authoritative; do not claim type resolution, macro expansion, generated-code discovery, or cross-language AST support.

## Consequences

The model can locate relevant Rust declarations without scanning every source line. The index has deterministic ordering and bounded memory input. The workspace adds one parser dependency but no inference backend, embedding model, background service, or network requirement. Non-Rust files remain available in the text snapshot without AST indexing.
