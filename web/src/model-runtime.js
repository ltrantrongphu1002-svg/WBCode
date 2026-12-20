import { LoggerWithoutDebug, Wllama } from "@wllama/wllama";
import wasmUrl from "@wllama/wllama/esm/wasm/wllama.wasm?url";
import compatWasmUrl from "@wllama/wllama-compat/wasm/wllama.wasm?url";

import { hasWebGpuAdapter, validateContextTokens, validateModelFile } from "./memory-policy.js";

export class BrowserModelRuntime {
  #engine = null;
  #busy = false;
  #modelInfo = null;

  get isLoaded() {
    return this.#engine !== null;
  }

  get isBusy() {
    return this.#busy;
  }

  get modelInfo() {
    return this.#modelInfo ? { ...this.#modelInfo } : null;
  }

  async load(file, {
    contextTokens = 4096,
    threads = 2,
    useWebGpu = true
  } = {}) {
    if (this.#engine) {
      throw new Error("Đã có một model được nạp. Hãy giải phóng model cũ trước.");
    }
    if (this.#busy) {
      throw new Error("Runtime đang bận.");
    }
    validateModelFile(file);
    const nCtx = validateContextTokens(contextTokens);
    if (!Number.isInteger(threads) || threads < 1 || threads > 8) {
      throw new RangeError("CPU threads phải nằm trong khoảng 1–8.");
    }

    // Set the lock before probing adapters or allocating worker/model resources.
    // This prevents concurrent callers from racing into two model loads.
    this.#busy = true;
    let engine = null;
    let webGpuEnabled = false;
    try {
      // Wllama enables WebGPU automatically. Probe for an actual adapter first;
      // unsupported/blocked browsers explicitly select the CPU/WebAssembly path.
      webGpuEnabled = Boolean(useWebGpu && await hasWebGpuAdapter());
      engine = new Wllama(
        { default: wasmUrl },
        { logger: LoggerWithoutDebug }
      );
      engine.setCompat({ wasm: compatWasmUrl });

      const loadParams = {
        n_ctx: nCtx,
        n_threads: threads,
        n_parallel: 1,
        jinja: true
      };
      if (!webGpuEnabled) loadParams.n_gpu_layers = 0;

      // One engine and one loaded model are shared by every sequential role.
      await engine.loadModel([file], loadParams);
      const info = engine.getLoadedContextInfo();
      this.#engine = engine;
      this.#modelInfo = {
        contextTokens: nCtx,
        trainedContextTokens: Number(info.n_ctx_train) || null,
        layers: Number(info.n_layer) || null,
        threads,
        webGpuRequested: Boolean(useWebGpu),
        webGpuEnabled,
        inferenceDevice: webGpuEnabled ? "WebGPU + CPU/WebAssembly" : "CPU/WebAssembly",
        modelName: file.name,
        modelBytes: file.size
      };
      return this.modelInfo;
    } catch (error) {
      if (engine) await engine.exit().catch(() => {});
      throw error;
    } finally {
      this.#busy = false;
    }
  }
  async generate(prompt, { maxTokens = 1024, onChunk = () => {} } = {}) {
    if (!this.#engine) throw new Error("Chưa nạp model GGUF.");
    if (this.#busy) throw new Error("Model đang xử lý yêu cầu khác; inference được xếp tuần tự.");
    if (typeof prompt !== "string" || !prompt.trim()) {
      throw new TypeError("Prompt không được để trống.");
    }
    if (!Number.isInteger(maxTokens) || maxTokens < 1) {
      throw new RangeError("maxTokens phải là số nguyên dương.");
    }

    this.#busy = true;
    try {
      const stream = await this.#engine.createChatCompletion({
        messages: [{ role: "user", content: prompt }],
        max_tokens: maxTokens,
        temperature: 0.2,
        top_k: 40,
        top_p: 0.9,
        stream: true
      });
      let received = false;
      for await (const chunk of stream) {
        const text = chunk?.choices?.[0]?.delta?.content;
        if (typeof text === "string" && text.length > 0) {
          received = true;
          onChunk(text);
        }
      }
      if (!received) {
        throw new Error("Model không trả về nội dung. Hãy kiểm tra model/chat template và context.");
      }
    } finally {
      this.#busy = false;
    }
  }

  async unload() {
    if (this.#busy) {
      throw new Error("Không thể giải phóng model khi inference đang chạy.");
    }
    const engine = this.#engine;
    this.#engine = null;
    this.#modelInfo = null;
    if (engine) await engine.exit();
  }
}
