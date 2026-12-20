# WB Code — Browser Runtime

This is the first browser-local inference slice for WB Code. It is deliberately separate from the existing Rust CLI runtime.

## What it does

- Runs one user-selected GGUF model locally in the browser using `@wllama/wllama` 4.0.0.
- Uses the library's worker-based inference runtime; the browser UI remains responsive while inference runs.
- Probes for a real WebGPU adapter before loading; when WebGPU is unavailable or disabled, it explicitly selects CPU/WebAssembly.
- Executes up to five coding roles sequentially through the same loaded runtime instance.
- Keeps the selected model file and prompts in the browser; there is no AI inference server and no model upload.
- Applies a 1024 MiB (~1 GiB) soft additional RAM allowance as a resource target, not a hard limit.

## Start

Requires Node.js 22 or newer.

```sh
npm install
npm run dev
```

Open the local URL printed by Vite, choose one GGUF file, load it, then provide a task. You may paste code or select a project folder. Folder scanning is deterministic and read-only; it prioritizes manifests/source and skips build/dependency trees, secrets, and files outside the allowlist.

## Test and production build

```sh
npm test
npm run build
npm run preview
```

## Hosting and cross-origin isolation

For multi-threaded WebAssembly, browsers require cross-origin isolation. The Vite dev and preview servers add:

- `Cross-Origin-Opener-Policy: same-origin`
- `Cross-Origin-Embedder-Policy: require-corp`

The included `vercel.json` applies those headers on Vercel. On a static host that cannot set them (for example, a basic GitHub Pages site), wllama can use a single-thread path when supported, but browser CPU throughput may be lower. Do not remove the headers from deployments where they can be configured.

## The 1 GiB allowance: what it means

The app labels an additional 1024 MiB as its requested soft resource allowance. It is **not** an actual RAM upgrade, reservation, or enforceable memory cap. Browser APIs do not reliably expose free system RAM, and browsers may terminate a tab when the device is under memory pressure. Model weights, context/KV cache, WebAssembly runtime, and GPU resources all affect actual usage. Start with a smaller quantized GGUF and 2K–4K context on low-memory devices.

The browser's `navigator.deviceMemory` value, when available, is only a coarse estimate of total device RAM, not free RAM. WB Code does not use it as a hard admission gate.

## Current scope and limitations

- The browser screen accepts one local GGUF file. It does not send the file to a server.
- Project context can be pasted or built from a user-selected folder. The bounded snapshot is read-only; Git workspace integration is not yet wired into this web slice.
- The workflow analyzes and proposes changes only. It does not modify source files or execute shell commands.
- Five roles are sequential prompt specializations, not five model instances.
- Only one model can be loaded by a single `BrowserModelRuntime` instance. Unload it before selecting another model.
- Native Rust `wb-llm` and the browser `wllama` path are alternative platform runtimes. Do not run both for the same session or load model copies per role.
