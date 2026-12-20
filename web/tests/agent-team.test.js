import test from "node:test";
import assert from "node:assert/strict";

import {
  AGENT_ROLES,
  MAX_CODE_AGENTS,
  buildHandoff,
  buildPrompt,
  runAgentTeam
} from "../src/agent-team.js";

test("the coding team exposes exactly five ordered prompt roles", () => {
  assert.equal(AGENT_ROLES.length, MAX_CODE_AGENTS);
  assert.deepEqual(
    AGENT_ROLES.map((role) => role.id),
    ["architect", "analyst", "implementer", "reviewer", "verifier"]
  );
});

test("prompt identifies missing source rather than inventing repository contents", () => {
  const prompt = buildPrompt(AGENT_ROLES[0], "Review this code");
  assert.match(prompt, /Chưa cung cấp source project/);
  assert.match(prompt, /một model/);
});

test("handoff prioritizes recent agent output and stays bounded", () => {
  const results = [
    { role: { name: "Architect" }, output: "A".repeat(1000) },
    { role: { name: "Reviewer" }, output: "LATEST_REVIEW" }
  ];
  const handoff = buildHandoff(results, 256);
  assert.match(handoff, /Reviewer/);
  assert.match(handoff, /LATEST_REVIEW/);
  assert.ok(handoff.length <= 256);
});

test("agent workflow serializes all role calls through one runtime", async () => {
  const calls = [];
  let active = 0;
  const runtime = {
    modelInfo: { contextTokens: 4096 },
    async generate(prompt, { onChunk }) {
      active += 1;
      assert.equal(active, 1);
      calls.push(prompt);
      onChunk("response");
      active -= 1;
    }
  };
  const completed = await runAgentTeam({
    runtime,
    task: "Review",
    agentCount: 3,
    onAgentComplete: () => {}
  });
  assert.equal(completed.length, 3);
  assert.equal(calls.length, 3);
  assert.match(calls[2], /HANDOFF TỪ CÁC VAI TRÒ TRƯỚC/);
});

test("agent workflow rejects output limits that leave no prompt context", async () => {
  const runtime = {
    modelInfo: { contextTokens: 2048 },
    async generate() {
      throw new Error("generation should not run");
    }
  };
  await assert.rejects(
    runAgentTeam({ runtime, task: "Review", agentCount: 1, maxTokens: 1536 }),
    /một nửa context/
  );
});

test("agent workflow bounds oversized project context to the model window", async () => {
  let observedPrompt = "";
  const runtime = {
    modelInfo: { contextTokens: 4096 },
    async generate(prompt) {
      observedPrompt = prompt;
    }
  };
  await runAgentTeam({
    runtime,
    task: "Review source",
    projectContext: "project-source-".repeat(3000),
    agentCount: 1,
    maxTokens: 1024
  });
  assert.ok(observedPrompt.length < 11000);
  assert.match(observedPrompt, /context truncated to fit/);
});
