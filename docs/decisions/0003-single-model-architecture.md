# ADR 0003 — One model for the entire application

- **Date:** 2026-12-20
- **Status:** Accepted
- **Scope:** Inference ownership, agent flow, tools, memory, retrieval, and future application features

## Context

WB Code is a single-user local application focused exclusively on software engineering. The project should use the user's resources on one capable local model rather than split work across multiple models. Up to five logical coding agents are allowed, but they must all share the same loaded model instance and weights. Multiple model instances or specialist models would consume extra RAM/VRAM, complicate state and configuration, and violate the product requirement.

The current implementation already has one native inference crate: `wb-llm`. Its `LocalModel` owns the GGUF model and CPU backend. The CLI loads one instance for a run. Other workspace crates are scaffolds and must preserve this boundary as features are implemented.

## Decision

**WB Code will have exactly one configured and loaded AI model for the entire application process, with at most five logical coding agents.** Every agent role uses that same model through the central `wb-llm` runtime. The product is code-focused; agents do not perform unrelated general-purpose roles.

The model is the single reasoning engine for:
- coding, refactoring, explanation, and review;
- task understanding, planning, and step selection;
- tool selection and interpreting tool results;
- search-result synthesis and source comparison;
- project-aware question answering using retrieved files and memory;
- verification and final response composition.

## Architecture contract

1. **Single owner:** only `crates/wb-llm` may depend directly on or call the native model-loading backend. It is the only crate that creates a native model.
2. **One loaded instance:** the application loads one user-selected GGUF file and keeps one shared model instance. Future GUI/TUI/agent components receive access to this runtime; they do not load model copies.
3. **At most five coding agents, one model:** Architect/Planner, Codebase Analyst, Implementer, Adversarial Reviewer, and Test/Verification Lead are independent logical roles with separate prompts and handoffs. They are not separate models and must all borrow the same loaded LocalModel. AI calls are serialized; tools and source reads may run independently.
4. **Code-only scope:** Agent roles focus on software architecture, codebase analysis, implementation proposals, code review, debugging, and test verification. Do not add agents for unrelated general tasks.\n5. **Tools are not models:** shell, filesystem, Git, browser, MCP, tests, and other integrations are deterministic tool adapters. Tool output is returned to the same model for the next decision.
6. **Memory is data:** working/project/long-term memory stores files, notes, and structured metadata. It must not introduce an embedding model. Retrieval can use lexical search, AST/symbol indexes, metadata, and direct file reads.
7. **Search is data retrieval:** search providers fetch documents and metadata. The one model performs query planning and synthesis. Do not add a separate reranker or research model.
8. **No specialist/model routing:** no planner/coder/reviewer model split, embedding model, reranker model, vision model, fallback model, model pool, model registry, or automatic model download.
9. **No hidden model copies:** parallel work may run independent tools, but AI decisions must be serialized through the shared runtime. Do not load one model per thread, task, tab, agent, or workspace.
10. **Same model file:** do not generate or fine-tune additional models as part of normal application execution. Users provide the one licensed GGUF file.

A llama.cpp inference context may be created for an individual completion because it is runtime state associated with the loaded model. A context is not a second model and must not load separate weights.

## Trade-offs

- **Lower resource consumption:** only one set of model weights is resident.
- **Consistent behavior:** planning, tool decisions, and final answers come from the same model.
- **Simpler configuration:** there is one model path and one set of model loading/resource options.
- **Serialized AI throughput:** the five roles execute one after another on the shared model. The orchestrator may parallelize non-AI tools but must not duplicate model weights for concurrency.
- **Capability ceiling:** tasks requiring a specialist model are handled by the configured model plus deterministic tools/data. This is intentional.

## Enforcement

The repository's `scripts/check-single-model.sh` checks that native model-runtime dependencies and model-loading calls remain inside `wb-llm`. CI runs this check before the Rust lint/test suite. Any proposed exception would contradict this decision and must not be implemented without an explicit product requirement change.

## Consequences for future phases

- Add capability through tools, retrieval, prompt templates, structured output, and memory—not by adding more models.
- Keep one central inference service shared by CLI, GUI, TUI, and the five-role coding-agent team.
- Use a single request queue or mutex around mutable inference state where needed; do not duplicate model weights to obtain concurrency.
- Benchmark the exact user-provided model and hardware. Do not claim that context length or memory use is unlimited.
