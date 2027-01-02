# ADR 0007 — Reproducible single-model benchmark reporting

- **Date:** 2027-01-01
- **Status:** Accepted for Phase 1 benchmark foundation
- **Scope:** `wb bench`, `wb-llm::GenerationStats`, and `docs/benchmarks.md`

## Context

The project must optimize one user-supplied GGUF on the actual target machine. Throughput claims are not useful unless the model bytes, machine, context, seed, and workload are recorded. Benchmarking must not download, mutate, quantize, or initialize another model.

## Decision

- Add `wb bench --model FILE` with deterministic greedy sampling, configurable warmups/runs/context/threads, and machine-readable JSON.
- Record SHA-256 of the exact model file and prompt, file size, model dimensions, selected context, memory projection, CPU thread count, OS/architecture, and initial RAM snapshot. The prompt itself is not stored in the report.
- Record model load time separately from generation. Per generation record context creation, TTFT, prompt prefill tokens/s, decode tokens/s, and the highest process RSS sample observed. This sampled metric is not an OS-provided exact high-water mark.
- TTFT starts at request entry and ends when the first output token is sampled. Prefill throughput measures prompt-token evaluation only. Decode throughput covers the decode loop after prefill. These metrics are not interchangeable with the legacy aggregate `tokens_per_second`.
- The current runtime is CPU-only; `peak_vram_bytes` is explicitly `null`, not estimated or fabricated.
- Hashing occurs after timed runs so reading a multi-GiB model for SHA-256 does not prewarm the model file before load/inference measurements.
- Keep benchmark data local. The command never contacts a model host and never changes GGUF weights.

## Dependency review

- SHA-256 uses `sha2 0.11.3`, already present in `Cargo.lock` transitively. Its incremental `Sha256::new/update/finalize` API is documented. The crate is dual MIT/Apache-2.0 and declares Rust 1.88, below the workspace Rust 1.95 MSRV.
- No new inference backend, model, embedding, reranker, router, or network dependency is introduced.

## Limitations

- A successful CLI/CI test does not establish a real model baseline. A developer must run `wb bench` with the exact local GGUF and record its SHA-256 and machine report in `docs/benchmarks.md`.
- The first implementation measures the current per-completion context lifecycle. Persistent context and prefix/KV reuse are separate optimizations and must be compared against this baseline using the same model, prompt, seed, context, and machine.
