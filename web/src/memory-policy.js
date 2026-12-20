export const EXTRA_RAM_BUDGET_MIB = 1024;
export const DEFAULT_CONTEXT_TOKENS = 4096;
export const MIN_CONTEXT_TOKENS = 2048;
export const MAX_CONTEXT_TOKENS = 8192;

export function getBrowserResourcePlan(
  environment = globalThis.navigator,
  crossOriginIsolated = globalThis.crossOriginIsolated === true
) {
  const reportedCpuCount = Number(environment?.hardwareConcurrency);
  const logicalCpuCount = Number.isFinite(reportedCpuCount) && reportedCpuCount > 0
    ? Math.floor(reportedCpuCount)
    : 2;
  const multiThreadEnabled = Boolean(
    crossOriginIsolated && typeof SharedArrayBuffer !== "undefined"
  );
  const threads = multiThreadEnabled
    ? Math.max(1, Math.min(8, Math.floor(logicalCpuCount / 2) || 1))
    : 1;
  const reportedMemory = Number(environment?.deviceMemory);
  const reportedDeviceMemoryGiB = Number.isFinite(reportedMemory) && reportedMemory > 0
    ? reportedMemory
    : null;

  return {
    logicalCpuCount,
    threads,
    reportedDeviceMemoryGiB,
    extraRamBudgetMiB: EXTRA_RAM_BUDGET_MIB,
    multiThreadEnabled,
    memoryLimitEnforced: false
  };
}

export function validateModelFile(file) {
  if (!file || typeof file.name !== "string" || typeof file.size !== "number") {
    throw new TypeError("Hãy chọn một file GGUF hợp lệ.");
  }
  if (!file.name.toLowerCase().endsWith(".gguf")) {
    throw new TypeError("WB Code hiện chỉ nhận file model có đuôi .gguf.");
  }
  if (!Number.isFinite(file.size) || file.size <= 0) {
    throw new RangeError("File GGUF rỗng hoặc có kích thước không hợp lệ.");
  }
  return {
    name: file.name,
    sizeBytes: file.size,
    sizeMiB: file.size / (1024 * 1024)
  };
}

export function validateContextTokens(value) {
  const tokens = Number(value);
  if (!Number.isInteger(tokens) || tokens < MIN_CONTEXT_TOKENS || tokens > MAX_CONTEXT_TOKENS) {
    throw new RangeError(
      `Context phải là số nguyên từ ${MIN_CONTEXT_TOKENS} đến ${MAX_CONTEXT_TOKENS} tokens.`
    );
  }
  return tokens;
}

export async function hasWebGpuAdapter(environment = globalThis.navigator) {
  const gpu = environment?.gpu;
  if (!gpu || typeof gpu.requestAdapter !== "function") return false;
  try {
    return Boolean(await gpu.requestAdapter());
  } catch {
    return false;
  }
}
