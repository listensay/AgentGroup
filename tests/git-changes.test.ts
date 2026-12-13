import assert from "node:assert/strict";
import { test } from "node:test";

import {
  filterGitFilesByScope,
  gitStatusMeta,
  parseUnifiedDiff,
  splitGitPath,
  summarizeGitFiles,
  type GitChangedFile,
} from "../src/lib/git-changes.ts";

function makeFile(path: string, overrides: Partial<GitChangedFile> = {}): GitChangedFile {
  return {
    path,
    displayPath: path,
    absolutePath: `/repo/${path}`,
    status: "M",
    additions: 10,
    deletions: 3,
    binary: false,
    staged: false,
    unstaged: true,
    inRound: false,
    committedInRound: false,
    ...overrides,
  };
}

test("parseUnifiedDiff tracks old and new line numbers across hunks", () => {
  const sample = [
    "diff --git a/src/app.ts b/src/app.ts",
    "index 1111111..2222222 100644",
    "--- a/src/app.ts",
    "+++ b/src/app.ts",
    "@@ -10,4 +10,5 @@ function demo() {",
    " const a = 1;",
    "-const b = 2;",
    "+const b = 3;",
    "+const c = 4;",
    " return a + b;",
  ].join("\n");

  const lines = parseUnifiedDiff(sample);
  assert.deepEqual(lines, [
    { kind: "hunk", text: "@@ -10,4 +10,5 @@ function demo() {", oldLine: null, newLine: null },
    { kind: "context", text: "const a = 1;", oldLine: 10, newLine: 10 },
    { kind: "del", text: "const b = 2;", oldLine: 11, newLine: null },
    { kind: "add", text: "const b = 3;", oldLine: null, newLine: 11 },
    { kind: "add", text: "const c = 4;", oldLine: null, newLine: 12 },
    { kind: "context", text: "return a + b;", oldLine: 12, newLine: 13 },
  ]);
});

test("filterGitFilesByScope and summarizeGitFiles aggregate round and workspace totals", () => {
  const files = [
    makeFile("src/a.ts", { additions: 12, deletions: 4, inRound: true }),
    makeFile("src/b.ts", { additions: 5, deletions: 0, status: "U", inRound: true }),
    makeFile("README.md", { additions: 2, deletions: 1, inRound: false }),
  ];

  const roundFiles = filterGitFilesByScope(files, "round");
  assert.deepEqual(roundFiles.map((f) => f.path), ["src/a.ts", "src/b.ts"]);
  assert.deepEqual(summarizeGitFiles(roundFiles), { fileCount: 2, additions: 17, deletions: 4 });
  assert.deepEqual(summarizeGitFiles(filterGitFilesByScope(files, "all")), {
    fileCount: 3,
    additions: 19,
    deletions: 5,
  });
});

test("splitGitPath and gitStatusMeta format paths and statuses cleanly", () => {
  assert.deepEqual(splitGitPath("src/components/chat/sidebar.tsx"), {
    name: "sidebar.tsx",
    dir: "src/components/chat",
  });
  assert.deepEqual(splitGitPath("README.md"), { name: "README.md", dir: "" });
  assert.equal(gitStatusMeta("U").code, "?");
  assert.equal(gitStatusMeta("D").label, "已删除");
  assert.equal(gitStatusMeta("UNKNOWN").code, "M");
});
