import test from "node:test";
import assert from "node:assert/strict";

import {
  EXTRA_RAM_BUDGET_MIB,
  getBrowserResourcePlan,
  validateContextTokens,
  validateModelFile
} from "../src/memory-policy.js";

test("resource plan caps threads and includes the requested one-GiB soft allowance", () => {
  const plan = getBrowserResourcePlan({ hardwareConcurrency: 32, deviceMemory: 16 });
  assert.equal(plan.threads, 8);
  assert.equal(plan.extraRamBudgetMiB, 1024);
  assert.equal(EXTRA_RAM_BUDGET_MIB, 1024);
  assert.equal(plan.memoryLimitEnforced, false);
});

test("resource plan handles unavailable browser hardware signals safely", () => {
  const plan = getBrowserResourcePlan({});
  assert.equal(plan.logicalCpuCount, 2);
  assert.equal(plan.threads, 1);
  assert.equal(plan.reportedDeviceMemoryGiB, null);
});

test("model validation accepts non-empty GGUF files case-insensitively", () => {
  const result = validateModelFile({ name: "Model.GGUF", size: 1024 * 1024 });
  assert.equal(result.name, "Model.GGUF");
  assert.equal(result.sizeMiB, 1);
});

test("model and context validation reject unsafe inputs", () => {
  assert.throws(() => validateModelFile({ name: "model.bin", size: 10 }), /\.gguf/);
  assert.throws(() => validateModelFile({ name: "model.gguf", size: 0 }), /rỗng/);
  assert.equal(validateContextTokens(4096), 4096);
  assert.throws(() => validateContextTokens(1024), /Context phải là số nguyên/);
  assert.throws(() => validateContextTokens(16384), /Context phải là số nguyên/);
});
