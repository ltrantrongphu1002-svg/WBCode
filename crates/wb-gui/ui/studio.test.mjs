import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const studioSource = readFileSync(new URL('./studio.js', import.meta.url), 'utf8');

function makeElement() {
  return {
    value: '',
    textContent: '',
    innerHTML: '',
    disabled: false,
    style: {},
    classList: {
      add() {},
      remove() {},
      toggle() {},
    },
    addEventListener() {},
    appendChild() {},
    replaceChildren() {},
    showModalCalls: 0,
    showModal() { this.showModalCalls += 1; },
    close() {},
    scrollIntoView() {},
  };
}

function createHarness(invoke = null) {
  const elements = new Map();
  const document = {
    getElementById(id) {
      if (!elements.has(id)) elements.set(id, makeElement());
      return elements.get(id);
    },
    querySelectorAll() { return []; },
    querySelector() { return null; },
    addEventListener() {},
  };
  const window = invoke
    ? { __TAURI__: { core: { invoke }, event: { listen() {} } } }
    : {};
  const context = {
    document,
    window,
    navigator: {},
    crypto: { randomUUID: () => 'test-request-id' },
    console,
    confirm: () => true,
    setTimeout: () => 1,
    clearTimeout() {},
  };
  return { context, elements };
}

test('welcome Open project button opens the folder dialog when no project is active', () => {
  const { context, elements } = createHarness();
  runInNewContext(
    `${studioSource}\nwelcome('Start with a project');\n$('welcomeOpen').onclick();`,
    context,
    { timeout: 1_000 },
  );
  assert.equal(elements.get('openDialog').showModalCalls, 1);
});

test('WB Studio forwards the selected GGUF path to the single-model loader', async () => {
  const calls = [];
  const modelPath = 'C:\\Models\\coder.gguf';
  const modelInfo = {
    path: modelPath,
    parameters: 3_000_000_000,
    layers: 28,
    context_tokens: 2_048,
    cpu_threads: 8,
    cpu_threads_batch: 3,
    weight_bytes: 1_800_000_000,
  };
  const invoke = async (command, args) => {
    calls.push({ command, args });
    assert.equal(command, 'load_model');
    return modelInfo;
  };
  const { context, elements } = createHarness(invoke);
  elements.set('modelPath', makeElement());
  elements.get('modelPath').value = modelPath;
  runInNewContext(
    `${studioSource}\nglobalThis.__loadPromise = loadLocalModel();`,
    context,
    { timeout: 1_000 },
  );
  await context.__loadPromise;
  assert.equal(calls.length, 1);
  assert.equal(calls[0].args.path, modelPath);
  assert.equal(calls[0].args.contextTokens, 0);
  assert.equal(calls[0].args.threads, 0);
  assert.equal(calls[0].args.threadsBatch, 0);
  assert.equal(calls[0].args.memoryBudgetMib, 0);
  assert.equal(elements.get('modelInfo').textContent.includes('8 gen / 3 batch'), true);
});
