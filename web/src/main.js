import "./styles.css";

import { runAgentTeam } from "./agent-team.js";
import { buildProjectSnapshot } from "./project-snapshot.js";
import { BrowserModelRuntime } from "./model-runtime.js";
import {
  getBrowserResourcePlan,
  validateContextTokens,
  validateModelFile
} from "./memory-policy.js";

const byId = (id) => document.getElementById(id);
const runtime = new BrowserModelRuntime();
const modelFile = byId("model-file");
const modelFileMeta = byId("model-file-meta");
const modelState = byId("model-state");
const loadButton = byId("load-model");
const unloadButton = byId("unload-model");
const runButton = byId("run-task");
const loadStatus = byId("load-status");
const runState = byId("run-state");
const results = byId("results");
const deviceProfile = byId("device-profile");
const cpuThreads = byId("cpu-threads");
const projectFolder = byId("project-folder");
const projectFolderStatus = byId("project-folder-status");

const resourcePlan = getBrowserResourcePlan();
cpuThreads.value = String(resourcePlan.threads);
const threadingProfile = resourcePlan.multiThreadEnabled
  ? `WebAssembly đa luồng: ${resourcePlan.threads} threads.`
  : "WebAssembly một luồng: host chưa bật cross-origin isolation.";
deviceProfile.textContent = resourcePlan.reportedDeviceMemoryGiB
  ? `CPU logic: ${resourcePlan.logicalCpuCount} · ${threadingProfile} RAM thiết bị báo cáo xấp xỉ: ${resourcePlan.reportedDeviceMemoryGiB} GiB (không phải RAM trống).`
  : `CPU logic: ${resourcePlan.logicalCpuCount} · ${threadingProfile} Trình duyệt không cung cấp ước lượng RAM thiết bị.`;

let isRunning = false;

function setStatus(element, message, state = "") {
  element.textContent = message;
  element.dataset.state = state;
}

function setModelControls(loaded) {
  loadButton.disabled = loaded;
  unloadButton.disabled = !loaded || isRunning;
  modelFile.disabled = loaded;
  runButton.disabled = !loaded || isRunning;
  modelState.textContent = loaded ? "Đã nạp" : "Chưa nạp";
  modelState.dataset.state = loaded ? "ready" : "";
}

function createAgentCard(role) {
  const article = document.createElement("article");
  article.className = "agent-card";
  const heading = document.createElement("div");
  heading.className = "agent-card-heading";
  const title = document.createElement("h3");
  title.textContent = role.name;
  const state = document.createElement("span");
  state.className = "agent-progress";
  state.textContent = "Đang xử lý…";
  const body = document.createElement("pre");
  body.className = "agent-output";
  heading.append(title, state);
  article.append(heading, body);
  results.append(article);
  return { article, state, body };
}

const activeCards = new Map();

projectFolder.addEventListener("change", async () => {
  const files = Array.from(projectFolder.files ?? []);
  if (!files.length) return;

  projectFolder.disabled = true;
  setStatus(projectFolderStatus, `Đang quét snapshot read-only từ ${files.length} file được chọn…`, "working");
  try {
    const snapshot = await buildProjectSnapshot(files);
    byId("project-context").value = snapshot.content;
    setStatus(
      projectFolderStatus,
      `Đã nạp ${snapshot.includedFiles}/${snapshot.totalFiles} file source · ${(snapshot.includedBytes / 1024).toFixed(0)} KiB. Bỏ qua ${snapshot.omittedByFilter} file theo bộ lọc và ${snapshot.skippedByBudget} file do giới hạn dung lượng.`,
      "success"
    );
  } catch (error) {
    setStatus(projectFolderStatus, `Không thể đọc thư mục: ${error?.message ?? String(error)}`, "error");
  } finally {
    projectFolder.disabled = false;
  }
});


modelFile.addEventListener("change", () => {
  const file = modelFile.files?.[0];
  if (!file) {
    modelFileMeta.textContent = "Chọn một file GGUF trên thiết bị.";
    return;
  }
  try {
    const info = validateModelFile(file);
    modelFileMeta.textContent = `${info.name} · ${info.sizeMiB.toFixed(1)} MiB · File chỉ được đọc trong trình duyệt.`;
  } catch (error) {
    modelFileMeta.textContent = error.message;
  }
});

loadButton.addEventListener("click", async () => {
  const file = modelFile.files?.[0];
  if (!file) {
    setStatus(loadStatus, "Hãy chọn một file GGUF trước.", "error");
    return;
  }
  loadButton.disabled = true;
  setStatus(loadStatus, "Đang khởi tạo WebAssembly worker và nạp model trên thiết bị…", "working");
  try {
    const contextTokens = validateContextTokens(byId("context-tokens").value);
    const threads = Number(cpuThreads.value);
    const info = await runtime.load(file, {
      contextTokens,
      threads,
      useWebGpu: byId("use-webgpu").checked
    });
    const trained = info.trainedContextTokens
      ? ` · Training context: ${info.trainedContextTokens.toLocaleString("vi-VN")}`
      : "";
    setStatus(
      loadStatus,
      `Đã nạp ${info.modelName} · ${info.layers ?? "?"} layers · ${info.contextTokens.toLocaleString("vi-VN")} context · ${info.inferenceDevice}${trained}. Model vẫn ở trên thiết bị.`,
      "success"
    );
    setModelControls(true);
  } catch (error) {
    setStatus(loadStatus, `Nạp model thất bại: ${error?.message ?? String(error)}`, "error");
    setModelControls(false);
  }
});

unloadButton.addEventListener("click", async () => {
  try {
    await runtime.unload();
    setModelControls(false);
    setStatus(loadStatus, "Đã giải phóng model khỏi runtime.", "success");
    setStatus(runState, "Chờ model", "");
  } catch (error) {
    setStatus(loadStatus, error.message, "error");
  }
});

runButton.addEventListener("click", async () => {
  const task = byId("task").value;
  const projectContext = byId("project-context").value;
  const agentCount = Number(byId("agent-count").value);
  const maxTokens = Number(byId("max-tokens").value);
  if (!task.trim()) {
    setStatus(runState, "Hãy nhập nhiệm vụ trước.", "error");
    return;
  }

  isRunning = true;
  results.replaceChildren();
  activeCards.clear();
  setModelControls(true);
  unloadButton.disabled = true;
  setStatus(runState, "Đang chạy tuần tự…", "working");
  try {
    const completed = await runAgentTeam({
      runtime,
      task,
      projectContext,
      agentCount,
      maxTokens,
      onAgentStart: (role, index, total) => {
        setStatus(runState, `Vai trò ${index + 1}/${total}: ${role.name}`, "working");
        activeCards.set(role.id, createAgentCard(role));
      },
      onChunk: (role, chunk) => {
        const card = activeCards.get(role.id);
        if (card) {
          card.body.textContent += chunk;
          card.body.scrollTop = card.body.scrollHeight;
        }
      },
      onAgentComplete: (result, index, total) => {
        const card = activeCards.get(result.role.id);
        if (card) card.state.textContent = `Hoàn tất · ${(result.elapsedMs / 1000).toFixed(1)}s`;
        setStatus(runState, `Đã hoàn tất ${index + 1}/${total} vai trò.`, "working");
      }
    });
    const totalSeconds = completed.reduce((sum, item) => sum + item.elapsedMs, 0) / 1000;
    setStatus(runState, `Hoàn tất ${completed.length} vai trò · ${totalSeconds.toFixed(1)} giây suy luận.`, "success");
  } catch (error) {
    setStatus(runState, `Workflow bị dừng: ${error?.message ?? String(error)}`, "error");
  } finally {
    isRunning = false;
    setModelControls(runtime.isLoaded);
    unloadButton.disabled = !runtime.isLoaded;
  }
});

window.addEventListener("pagehide", () => {
  void runtime.unload().catch(() => {});
});

