import assert from "node:assert/strict";
import { test } from "node:test";

import {
  fileRefRanges,
  formatFileRef,
  groupJobStatus,
  groupWorktreeLabel,
  isFileRefStart,
  joinProjectPath,
  messageExcerpt,
  type ReplyJob,
} from "../src/lib/chat.ts";

function makeJob(id: number, status: ReplyJob["status"]): ReplyJob {
  return { id, agentId: "programmer", messageId: "m1", status, error: status === "failed" ? "失败" : null };
}

test("groupJobStatus prioritizes running/queued over failed and returns null when idle", () => {
  assert.equal(groupJobStatus([]), null);
  assert.equal(groupJobStatus([makeJob(1, "failed")]), "failed");
  assert.equal(groupJobStatus([makeJob(1, "queued")]), "queued");
  assert.equal(groupJobStatus([makeJob(1, "running")]), "running");
  assert.equal(groupJobStatus([makeJob(1, "failed"), makeJob(2, "running")]), "running");
  assert.equal(groupJobStatus([makeJob(1, "failed"), makeJob(2, "queued")]), "queued");
  assert.equal(groupJobStatus([makeJob(1, "queued"), makeJob(2, "running")]), "running");
  assert.equal(groupJobStatus([makeJob(1, "waiting")]), "waiting");
  assert.equal(groupJobStatus([makeJob(1, "interrupted"), makeJob(2, "waiting")]), "interrupted");
  assert.equal(groupJobStatus([makeJob(1, "retrying"), makeJob(2, "waiting")]), "retrying");
});

test("fileRefRanges extracts project file references and ignores hashtags, versions, and URLs", () => {
  assert.equal(isFileRefStart("#src/App.tsx", 0), true);
  assert.equal(isFileRefStart("查看#src/App.tsx", 2), true);
  assert.equal(isFileRefStart("C#", 1), false);
  assert.equal(isFileRefStart("## 标题", 1), false);

  const text = "请检查#src/components/chat/composer.tsx，以及 #package.json 和 #\"docs/design spec.png\"；忽略 #123 #v1.0 ## 标题 https://example.com/a#section.md";
  const refs = fileRefRanges(text);
  assert.deepEqual(
    refs.map((ref) => ({ path: ref.path, raw: text.slice(ref.start, ref.end) })),
    [
      { path: "src/components/chat/composer.tsx", raw: "#src/components/chat/composer.tsx" },
      { path: "package.json", raw: "#package.json" },
      { path: "docs/design spec.png", raw: "#\"docs/design spec.png\"" },
    ],
  );
});

test("formatFileRef quotes paths containing whitespace", () => {
  assert.equal(formatFileRef("src/App.tsx"), "#src/App.tsx");
  assert.equal(formatFileRef("docs/my file.md"), "#\"docs/my file.md\"");
});

test("joinProjectPath normalizes POSIX and Windows paths", () => {
  assert.equal(joinProjectPath("/Users/dev/app/", "src/App.tsx"), "/Users/dev/app/src/App.tsx");
  assert.equal(joinProjectPath("C:\\repo\\", "src/components/chat/composer.tsx"), "C:\\repo\\src\\components\\chat\\composer.tsx");
});

test("messageExcerpt formats image-only messages and compacts whitespace", () => {
  assert.equal(
    messageExcerpt({
      text: "[图片]",
      attachments: [
        { id: "1", name: "error.png", mimeType: "image/png", path: "/tmp/a.png", byteSize: 10 },
        { id: "2", name: "ui.png", mimeType: "image/png", path: "/tmp/b.png", byteSize: 20 },
      ],
    }),
    "[图片] error.png、ui.png",
  );
  assert.equal(messageExcerpt({ text: "第一行\n\n第二行   内容" }), "第一行 第二行 内容");
  assert.equal(messageExcerpt({ text: "1234567890" }, 6), "123456…");
});

test("groupWorktreeLabel prefers branch name and falls back to directory name", () => {
  assert.equal(groupWorktreeLabel({}), null);
  assert.equal(groupWorktreeLabel({ worktreePath: null, worktreeBranch: null }), null);
  assert.equal(
    groupWorktreeLabel({ worktreePath: "/repo/wt-a", worktreeBranch: "feat/worktree" }),
    "feat/worktree",
  );
  assert.equal(
    groupWorktreeLabel({ worktreePath: "/repo/wt-a/", worktreeBranch: null }),
    "wt-a",
  );
  assert.equal(
    groupWorktreeLabel({ worktreePath: "C:\\worktrees\\feat-b\\", worktreeBranch: "  " }),
    "feat-b",
  );
});
