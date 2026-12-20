# ADR 0004 — Browser-local inference using device resources

- **Date:** 2026-12-20
- **Status:** Accepted for the browser runtime slice
- **Scope:** Browser inference, resource policy, privacy, and single-model coding workflow

## Context

WB Code remains a single-user local-first coding system. The product requirement is to use the CPU/RAM of the device opening the web app, not to move the entire AI system or model weights to a hosted AI service. A five-role coding workflow is already implemented in the native Rust path and all roles share one model.

The browser does not grant a remote backend direct access to the visitor's CPU or RAM. Inference must execute on the device in the browser. The browser also does not expose a reliable free-RAM reading or an enforceable per-page RAM reservation.

## Decision

1. Add an optional browser inference target under `web/`, using the published `@wllama/wllama` WebAssembly binding for llama.cpp.
2. Load one user-selected GGUF file locally. Do not upload model weights or prompts to a hosted AI inference service.
3. Keep one `Wllama` runtime instance per active browser runtime. The library owns its worker-based inference implementation; requests are serialized through that instance.
4. Implement no more than five coding roles: Architect/Planner, Codebase Analyst, Implementer, Adversarial Reviewer, and Test & Verification Lead. The roles are prompt/workflow states and execute sequentially; they do not get separate model instances.
5. Use WebGPU when the user enables it and the browser/runtime supports it. CPU/WebAssembly remains the fallback. No remote GPU or cloud model fallback is added.
6. Add COOP/COEP headers in development/preview and Vercel configuration to support cross-origin isolation and multi-threaded WebAssembly where the host permits it.
7. Treat the requested extra 1024 MiB (~1 GiB) as a soft resource target shown transparently in the UI. It is not a memory reservation or hard limit, and no code may claim otherwise.
8. Keep the existing native Rust `wb-llm` runtime intact. Native and browser engines are alternative platform implementations; never load one model per agent or run both runtimes for the same UI session.
9. Do not automatically download models, create/fine-tune additional models, add embeddings/rerankers, or route to external AI services.

## Trade-offs and limitations

- Browser execution avoids hosted inference compute and keeps model data on the user's device.
- WebGPU can improve speed when supported, but actual acceleration depends on the browser, GPU driver, VRAM and model.
- Single-thread WebAssembly can still run without cross-origin isolation but may be slower; multi-threading requires the hosting headers.
- The app cannot inspect free RAM reliably or enforce a 1 GiB page-memory ceiling. OOM/browser-tab termination remains possible.
- The browser slice requires the user to select one local GGUF file and can read either pasted context or a bounded, read-only folder snapshot. Git workspace integration, safe file edits, and shell tools remain future work.
