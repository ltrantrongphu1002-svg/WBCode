# ADR 0003 — One model for the entire application

- **Date:** 2026-12-20
- **Status:** Accepted
- **Scope:** Inference ownership, agent flow, tools, memory, retrieval, and future application features

## Context

WB Code is a single-user local application. The project should use the user's resources on one capable local model rather than split work across multiple models. Multiple model instances, specialist models, or model-backed agents would consume extra RAM/VRAM, complicate state and configuration, and violate the product requirement.

The current implementation already has one native inference crate: `wb-llm`. Its `LocalModel` owns the GGUF model and CPU backend. The CLI loads one instance for a run. Other workspace crates are scaffolds and must preserve this boundary as features are implemented.

## Decision

**WB Code will have exactly one configured and loaded AI model for the entire application process.** Every AI task must use that same model through the central `wb-llm` runtime.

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
3. **One agent, many work modes:** Explore, Plan, Act, Verify, and Reflect are states/prompts in one agent loop. They are not independent agents and must not own different models.
4. **Tools are not models:** shell, filesystem, Git, browser, MCP, tests, and other integrations are deterministic tool adapters. Tool output is returned to the same model for the next decision.
5. **Memory is data:** working/project/long-term memory stores files, notes, and structured metadata. It must not introduce an embedding model. Retrieval can use lexical search, AST/symbol indexes, metadata, and direct file reads.
6. **Search is data retrieval:** search providers fetch documents and metadata. The one model performs query planning and synthesis. Do not add a separate reranker or research model.
7. **No specialist/model routing:** no planner/coder/reviewer model split, embedding model, reranker model, vision model, fallback model, model pool, model registry, or automatic model download.
8. **No hidden model copies:** parallel work may run independent tools, but AI decisions must be serialized through the shared runtime. Do not load one model per thread, task, tab, agent, or workspace.
9. **Same model file:** do not generate or fine-tune additional models as part of normal application execution. Users provide the one licensed GGUF file.

A llama.cpp inference context may be created for an individual completion because it is runtime state associated with the loaded model. A context is not a second model and must not load separate weights.

## Trade-offs

- **Lower resource consumption:** only one set of model weights is resident.
- **Consistent behavior:** planning, tool decisions, and final answers come from the same model.
- **Simpler configuration:** there is one model path and one set of model loading/resource options.
- **Serialized AI throughput:** two independent AI tasks cannot run on separate model copies. The orchestrator should queue model requests and may parallelize non-AI tools.
- **Capability ceiling:** tasks requiring a specialist model are handled by the configured model plus deterministic tools/data. This is intentional.

## Enforcement

The repository's `scripts/check-single-model.sh` checks that native model-runtime dependencies and model-loading calls remain inside `wb-llm`. CI runs this check before the Rust lint/test suite. Any proposed exception would contradict this decision and must not be implemented without an explicit product requirement change.

## Consequences for future phases

- Add capability through tools, retrieval, prompt templates, structured output, and memory—not by adding more models.
- Keep one central inference service shared by CLI, GUI, TUI, and the single agent loop.
- Use a single request queue or mutex around mutable inference state where needed; do not duplicate model weights to obtain concurrency.
- Benchmark the exact user-provided model and hardware. Do not claim that context length or memory use is unlimited.
