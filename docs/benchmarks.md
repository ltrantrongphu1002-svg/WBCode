# WB Code — Benchmark ledger

**Status:** CHƯA KIỂM CHỨNG — no project GGUF file or target-machine benchmark has been supplied to this environment.

## Reproducible command

Run from the repository root on the machine that will host WB Code:

```sh
cargo run --release --locked -p wb-cli -- bench \
  --model ./models/your-one-model.gguf \
  --context-tokens 0 \
  --threads 0 \
  --threads-batch 0 \
  --warmup 1 \
  --runs 3 \
  --max-tokens 128 \
  --seed 42 \
  --json > docs/benchmarks-local.json
```

The benchmark keeps the same one model loaded for warmups and measured runs. `--threads` controls token-by-token generation; `--threads-batch` controls prompt/batch evaluation. A zero batch-thread value mirrors the resolved generation-thread count so existing defaults retain their behavior. It uses greedy sampling (`temperature = 0`) and a fixed coding prompt. The model SHA-256 is calculated after timed runs to avoid warming the model file before the load measurement. JSON also records a SHA-256 fingerprint of the exact prompt (without storing prompt text), so results with different prompts are not compared as the same workload.

## Baseline results

| Field | Result |
|---|---|
| Model file / SHA-256 | CHƯA KIỂM CHỨNG |
| Quantization | CHƯA KIỂM CHỨNG |
| Model parameters / layers | CHƯA KIỂM CHỨNG |
| OS / architecture | CHƯA KIỂM CHỨNG |
| CPU / logical threads | CHƯA KIỂM CHỨNG |
| Generation CPU threads (`cpu_threads`) | CHƯA KIỂM CHỨNG |
| Prompt/batch CPU threads (`cpu_threads_batch`) | CHƯA KIỂM CHỨNG |
| RAM total / available | CHƯA KIỂM CHỨNG |
| GPU / VRAM | CHƯA KIỂM CHỨNG |
| Selected context | CHƯA KIỂM CHỨNG |
| Model load time | CHƯA KIỂM CHỨNG |
| TTFT | CHƯA KIỂM CHỨNG |
| Prefill tokens/s | CHƯA KIỂM CHỨNG |
| Decode tokens/s | CHƯA KIỂM CHỨNG |
| Highest sampled RSS / VRAM | CHƯA KIỂM CHỨNG |

## Comparison rules

For before/after results, keep the model SHA-256, prompt, context, generation threads, batch threads, seed, max output tokens, OS, and machine identical. Keep warmup and measured-run counts identical. Report each sample rather than only a best-case result. Do not compare a CPU-only build's missing VRAM metric as zero. `peak_rss_bytes` is the maximum RSS observed at the runtime's sampling points (after context allocation, after prefill, and every eight decode tokens); it is not an OS-provided exact process high-water mark. Do not claim an improvement until the same workload has been measured before and after the change.

## Current limitation

The benchmark JSON is report version 2 and records both effective CPU thread counts. The default `--threads-batch 0` mirrors `--threads`; use the explicit option to compare different prompt-evaluation thread counts on the same model and machine. This first benchmark implementation measures the current runtime, which still creates a fresh inference context per completion. Persistent context, KV-prefix reuse, GPU offload, and alternative batch/KV settings must be measured as separate follow-up changes. No model weights are modified by `wb bench`.
