import test from "node:test";
import assert from "node:assert/strict";

import { buildProjectSnapshot } from "../src/project-snapshot.js";

function file(path, text) {
  const name = path.split("/").at(-1);
  return {
    name,
    size: new TextEncoder().encode(text).byteLength,
    webkitRelativePath: `demo/${path}`,
    async text() { return text; }
  };
}

test("snapshot filters build trees, credentials and non-source files", async () => {
  const files = [
    file("src/main.rs", "fn main() {}"),
    file("node_modules/pkg/index.js", "do not read"),
    file(".env", "SECRET=do-not-read"),
    file("keys/private.pem", "private key"),
    file("image.png", "binary placeholder"),
    file("README.md", "# Project")
  ];
  const result = await buildProjectSnapshot(files);
  assert.equal(result.includedFiles, 2);
  assert.match(result.content, /FILE: README.md/);
  assert.match(result.content, /FILE: src\/main.rs/);
  assert.doesNotMatch(result.content, /SECRET=do-not-read|private key|do not read/);
  assert.equal(result.omittedByFilter, 4);
});

test("snapshot prioritizes manifests and source files deterministically", async () => {
  const files = [
    file("docs/guide.md", "docs"),
    file("src/lib.rs", "source"),
    file("Cargo.toml", "[package]"),
    file("README.md", "readme")
  ];
  const result = await buildProjectSnapshot(files);
  assert.ok(result.content.indexOf("Cargo.toml") < result.content.indexOf("src/lib.rs"));
  assert.ok(result.content.indexOf("src/lib.rs") < result.content.indexOf("docs/guide.md"));
});

test("snapshot respects file-count and byte budgets", async () => {
  const files = [
    file("Cargo.toml", "a".repeat(40)),
    file("src/a.rs", "b".repeat(40)),
    file("src/b.rs", "c".repeat(40))
  ];
  const result = await buildProjectSnapshot(files, {
    maxFiles: 1,
    maxFileBytes: 1024,
    maxTotalBytes: 1024
  });
  assert.equal(result.includedFiles, 1);
  assert.equal(result.skippedByBudget, 2);
  assert.ok(result.includedBytes <= 1024);
});

test("snapshot rejects parent and current-directory path segments", async () => {
  const files = [
    file("../outside.rs", "outside"),
    file("./odd.rs", "current"),
    file("src/safe.rs", "safe")
  ];
  const result = await buildProjectSnapshot(files);
  assert.equal(result.includedFiles, 1);
  assert.match(result.content, /FILE: src\/safe.rs/);
  assert.doesNotMatch(result.content, /outside|current/);
});
