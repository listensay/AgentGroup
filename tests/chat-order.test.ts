import assert from "node:assert/strict";
import { test } from "node:test";

import { conversationEntries, type ConversationEntry, type Message, type ReplyJob } from "../src/lib/chat.ts";

function message(id: string, replyTo: string | null = null, terminalId: number | null = null): Message {
  return {
    id, replyTo, terminalId, authorId: null, authorName: null,
    authorRole: null, authorCli: null, authorModel: null,
    text: id, at: 1,
  };
}

function job(id: number, agentId: string, messageId: string, status: ReplyJob["status"] = "queued"): ReplyJob {
  return { id, agentId, messageId, status, error: status === "failed" ? "执行失败" : null };
}

function names(entries: ConversationEntry[]) {
  return entries.map((entry) => entry.kind === "message" ? entry.message.id : entry.job.agentId);
}

test("dispatch failure follows completed artist and programmer replies", () => {
  const messages = [message("request"), message("planner", "request", 18), message("artist", "request", 19), message("programmer", "request", 20)];
  assert.deepEqual(names(conversationEntries(messages, [job(21, "tester", "planner", "failed")])),
    ["request", "planner", "artist", "programmer", "tester"]);
});

test("member order stays stable as each job becomes a completed reply", () => {
  const messages = [message("request"), message("planner", "request", 18)];
  const jobs = [job(19, "artist", "planner", "running"), job(20, "programmer", "planner"), job(21, "tester", "planner")];
  const expected = ["request", "planner", "artist", "programmer", "tester"];
  assert.deepEqual(names(conversationEntries(messages, [...jobs].reverse())), expected);
  for (const completed of jobs) {
    messages.push(message(completed.agentId, "request", completed.id));
    assert.deepEqual(names(conversationEntries(messages, jobs.filter((pending) => pending.id > completed.id))), expected);
  }
});

test("independent requests keep their own jobs and stored message chronology", () => {
  const messages = [message("first"), message("second"), message("first-planner", "first"), message("second-planner", "second")];
  const entries = conversationEntries(messages, [job(7, "second-tester", "second-planner"), job(6, "first-artist", "first")]);
  assert.deepEqual(names(entries), ["first", "second", "first-planner", "first-artist", "second-planner", "second-tester"]);
  assert.deepEqual(entries.flatMap((entry) => entry.kind === "message" ? [entry.message] : []), messages);
});

test("missing source messages keep pending jobs visible at the end", () => {
  assert.deepEqual(names(conversationEntries([message("request")], [job(4, "tester", "unavailable")])), ["request", "tester"]);
});

test("multi-bot collaboration rework and continuation messages keep chronological order", () => {
  // Scenario 3: rework loop appends programmer fix and tester re-verify under the original request.
  const reworkMessages = [
    message("req1"),
    message("prog-1", "req1", 10),
    message("tester-fail", "req1", 11),
    message("prog-fix", "req1", 12),
  ];
  assert.deepEqual(
    names(conversationEntries(reworkMessages, [job(13, "tester", "req1", "running")])),
    ["req1", "prog-1", "tester-fail", "prog-fix", "tester"],
  );

  // Scenario 6: continuation message anchors resumed DevOps job beneath the new user message.
  const resumedMessages = [
    message("req1"),
    message("git-done", "req1", 20),
    message("devops-fail", "req1", 21),
    message("req2-continue"),
  ];
  assert.deepEqual(
    names(conversationEntries(resumedMessages, [job(22, "devops", "req2-continue", "running")])),
    ["req1", "git-done", "devops-fail", "req2-continue", "devops"],
  );
});
