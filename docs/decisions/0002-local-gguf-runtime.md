# ADR 0002 — Local GGUF inference runtime

- **Date:** 2026-12-19
- **Status:** Accepted for Phase 2 initial CPU runtime
- **Scope:** GGUF loading, CPU execution, streaming completion, cooperative memory budget

## 1. Inference backend

**Goal:** Add a local GGUF runtime with no dependency on hosted model APIs and no automatic model download.

**Options considered:**
1. Implement llama.cpp FFI directly: maximum control, but duplicates native lifetime and ABI maintenance.
2. Use the utilityai llama-cpp-2 wrapper: close to upstream but its repository documentation explicitly notes the wrapper is not fully safe and requires clang/bindgen.
3. Use llama-cpp-4: safe Rust wrappers that closely track llama.cpp, expose model/context/token/sampler and memory metadata APIs.

**Decision:** Use `llama-cpp-4 0.9.0` with default features disabled and only `openmp` enabled. The runtime pins model parameters during model creation, sets GPU layers to zero, and therefore uses CPU execution in this phase.

**Why:** The crate provides GGUF model loading, context creation, tokenization, batched decode, sampling, model dimension introspection, and token-to-byte conversion. See the [crate README](https://docs.rs/crate/llama-cpp-4/0.9.0/source/README.md) and [model API](https://docs.rs/llama-cpp-4/0.9.0/llama_cpp_4/model/struct.LlamaModel.html). Version checked: 2026-12-19.

**Feature policy:** Default features are intentionally disabled because the crate defaults include additional native functionality such as multimodal and RPC backends. OpenMP is enabled for multithreaded CPU inference. CUDA, Metal, Vulkan, RPC, and multimodal processing are not part of this initial runtime.

**Build requirements:** The native wrapper needs clang/libclang for bindgen and a C++17 toolchain; Linux CI installs clang, libclang-dev, CMake, Ninja, and OpenMP development libraries. Windows and macOS native build verification remains a follow-up task.

## 2. Generation and streaming

**Goal:** Stream output incrementally without corrupting UTF-8 when a multibyte character spans several model tokens.

**Decision:** Tokenize the prompt, prefill in batches no larger than the configured context batch size, sample a token, decode it, and convert its byte piece through an incremental UTF-8 decoder. The callback receives each available string chunk as soon as it can be decoded.

**Sampling:** Greedy decoding is selected when temperature is zero. Otherwise the runtime applies top-k, top-p, temperature, and a seeded distribution sampler. The CLI exposes context size, maximum output tokens, threads, top-k, top-p, temperature, seed, and memory budget.

## 3. Cooperative memory budget

**Goal:** Reject obviously oversized model/context combinations before allocating the full context and detect sustained RSS growth while generating.

**Decision:** The preflight projection includes:
- current process RSS before model loading;
- the larger of the GGUF file size and the model-reported size;
- an estimated F16 KV cache based on transformer layer count, embedding width, attention heads, KV heads, and context length;
- a runtime reserve of at least 384 MiB or 20% of the estimated KV cache.

The runtime also compares the model file and reserve against currently available system memory, respecting a detected Linux cgroup limit. In automatic mode, context length comes from the GGUF model's `n_ctx_train` metadata, generation uses all remaining context tokens until EOS/context end, and the cooperative memory budget uses available RAM minus 1 GiB of system headroom. A caller may override these values. Context beyond the training length is accepted only as an explicit override and emits a warning because usable quality/stability depends on model RoPE/scaling support. During generation it samples RSS every eight tokens and stops if a sample exceeds the configured budget.

**Limitations:** This is a cooperative guard, not an OS-enforced hard cap. Native allocations may spike between samples, memory mapping affects resident pages, and recurrent or non-standard model architectures may not follow the standard F16 KV-cache formula. The estimate is deliberately conservative and must not be represented as a measured guarantee. The exact model/context/hardware combination still requires runtime testing. The automatic policy is intended for a single local user; it is not a multi-tenant quota or isolation mechanism.

## 4. Single-model ownership

This crate is the only model-loading and inference backend in WB Code. One `LocalModel` instance is loaded for the application run and reused by every AI capability. Agent roles are prompt/workflow states, while tools, search, and memory supply data or actions; they do not load models. No specialist, embedding, reranker, planner, reviewer, fallback, or per-agent model is permitted. The complete architectural contract is recorded in [ADR 0003](0003-single-model-architecture.md).

## 5. Model distribution and tests

No model weights are bundled, downloaded, or redistributed by WB Code. Users provide a GGUF file and are responsible for its license and permitted use.

CI compiles the native CPU backend, checks formatting and Clippy, runs workspace tests, and checks CLI help. It does not download a multi-gigabyte model, so real-model end-to-end latency and memory benchmarks remain a manual/release validation task.
