import assert from "node:assert/strict";
import { test } from "node:test";

import type { Collaboration, CollaborationTask, ReplyJob } from "../src/lib/chat.ts";
import {
  isCollaborationCancellable,
  isReworkTask,
  layoutCollaborationTasks,
  resolveCollaborationLocateTarget,
  resolveTaskLocateTarget,
  selectActiveCollaboration,
  summarizeCollaboration,
  withJobStatus,
} from "../src/lib/collaboration.ts";

function makeTask(overrides: Partial<CollaborationTask> & Pick<CollaborationTask, "id" | "taskKey">): CollaborationTask {
  return {
    collaborationId: 1,
    agentId: "dev",
    agentName: "程序员",
    title: `任务 ${overrides.taskKey}`,
    description: `执行 ${overrides.taskKey}`,
    dependsOn: [],
    status: "waiting",
    resultMessageId: null,
    resultSummary: null,
    error: null,
    lastError: null,
    attempt: 0,
    createdBy: null,
    position: overrides.id,
    ...overrides,
  };
}

function makeCollaboration(overrides: Partial<Collaboration> & Pick<Collaboration, "id">): Collaboration {
  return {
    groupId: "group",
    requestId: `req-${overrides.id}`,
    anchorMessageId: `anchor-${overrides.id}`,
    coordinatorId: "planner",
    participants: ["planner", "dev", "tester"],
    status: "active",
    reworkCount: 0,
    continuationNote: null,
    updatedAt: overrides.id * 1000,
    tasks: [],
    ...overrides,
  };
}

function makeJob(overrides: Partial<ReplyJob> & Pick<ReplyJob, "id">): ReplyJob {
  return {
    agentId: "dev",
    messageId: "req-1",
    status: "running",
    error: null,
    collaborationId: 1,
    collaborationTaskId: null,
    ...overrides,
  };
}

test("layoutCollaborationTasks groups parallel branches and linear dependencies into topological stages", () => {
  const tasks = [
    makeTask({ id: 4, taskKey: "T4", dependsOn: ["T2", "T3"], position: 3 }),
    makeTask({ id: 2, taskKey: "T2", dependsOn: ["T1"], position: 1 }),
    makeTask({ id: 3, taskKey: "T3", dependsOn: ["T1"], position: 2 }),
    makeTask({ id: 1, taskKey: "T1", dependsOn: [], position: 0 }),
  ];

  const stages = layoutCollaborationTasks(tasks);
  assert.deepEqual(
    stages.map((stage) => stage.tasks.map((task) => task.taskKey)),
    [["T1"], ["T2", "T3"], ["T4"]],
  );
});

test("layoutCollaborationTasks orders rework tasks before resumed dependents even with shared positions", () => {
  const resumeSelfTasks = [
    makeTask({ id: 1, taskKey: "T1", dependsOn: [], position: 0, status: "completed" }),
    makeTask({ id: 2, taskKey: "T2", dependsOn: ["T1", "R1"], position: 1, status: "waiting" }),
    makeTask({ id: 3, taskKey: "R1", dependsOn: [], position: 1, status: "running" }),
  ];
  assert.deepEqual(
    layoutCollaborationTasks(resumeSelfTasks).map((stage) => stage.tasks.map((task) => task.taskKey)),
    [["T1", "R1"], ["T2"]],
  );

  const chainedReworkTasks = [
    makeTask({ id: 1, taskKey: "T1", dependsOn: [], position: 0, status: "completed" }),
    makeTask({ id: 2, taskKey: "T2", dependsOn: ["T1"], position: 1, status: "completed" }),
    makeTask({ id: 3, taskKey: "R1", dependsOn: ["T2"], position: 1, status: "running" }),
    makeTask({ id: 4, taskKey: "T3", dependsOn: ["T2", "R1"], position: 2, status: "waiting" }),
  ];
  assert.deepEqual(
    layoutCollaborationTasks(chainedReworkTasks).map((stage) => stage.tasks.map((task) => task.taskKey)),
    [["T1"], ["T2"], ["R1"], ["T3"]],
  );
});

test("layoutCollaborationTasks handles missing dependencies and cycles without dropping tasks", () => {
  const cyclicTasks = [
    makeTask({ id: 1, taskKey: "T1", dependsOn: ["UNKNOWN"], position: 0 }),
    makeTask({ id: 2, taskKey: "T2", dependsOn: ["T3"], position: 1 }),
    makeTask({ id: 3, taskKey: "T3", dependsOn: ["T2"], position: 2 }),
  ];
  const stages = layoutCollaborationTasks(cyclicTasks);
  assert.deepEqual(
    stages.map((stage) => stage.tasks.map((task) => task.taskKey)),
    [["T1"], ["T2", "T3"]],
  );
});

test("selectActiveCollaboration respects preferred id, surfaces in-flight rounds, and falls back to newest", () => {
  const newestCompleted = makeCollaboration({ id: 3, status: "completed" });
  const activeEarlier = makeCollaboration({ id: 2, status: "active" });
  const oldestFailed = makeCollaboration({ id: 1, status: "failed" });

  assert.equal(selectActiveCollaboration([newestCompleted, activeEarlier, oldestFailed], null)?.id, 2);
  assert.equal(selectActiveCollaboration([newestCompleted, activeEarlier, oldestFailed], 1)?.id, 1);
  assert.equal(selectActiveCollaboration([newestCompleted, oldestFailed], null)?.id, 3);
  assert.equal(selectActiveCollaboration([newestCompleted, oldestFailed], 999)?.id, 3);
  assert.equal(selectActiveCollaboration([], null), null);
});

test("summarizeCollaboration computes counts, progress percent, and rework indicator", () => {
  const collaboration = makeCollaboration({
    id: 1,
    reworkCount: 1,
    tasks: [
      makeTask({ id: 1, taskKey: "T1", status: "completed" }),
      makeTask({ id: 2, taskKey: "R1", status: "skipped" }),
      makeTask({ id: 3, taskKey: "T2", status: "running" }),
      makeTask({ id: 4, taskKey: "T3", status: "failed" }),
    ],
  });
  const summary = summarizeCollaboration(collaboration);
  assert.equal(summary.total, 4);
  assert.equal(summary.completed, 1);
  assert.equal(summary.skipped, 1);
  assert.equal(summary.running, 1);
  assert.equal(summary.failed, 1);
  assert.equal(summary.doneCount, 2);
  assert.equal(summary.progressPercent, 50);
  assert.equal(summary.hasRework, true);
  assert.equal(isReworkTask(collaboration.tasks[1]), true);
  assert.equal(isReworkTask(collaboration.tasks[0]), false);
});

test("locate target resolution prefers saved messages and falls back to active reply jobs", () => {
  const messageIds = new Set(["req-1", "anchor-1", "msg-t1"]);
  const completedTask = makeTask({ id: 10, taskKey: "T1", status: "completed", resultMessageId: "msg-t1" });
  const runningTask = makeTask({ id: 11, taskKey: "T2", status: "running", resultMessageId: null });
  const deletedResultTask = makeTask({ id: 12, taskKey: "T3", status: "completed", resultMessageId: "missing" });
  const jobs = [
    makeJob({ id: 100, collaborationId: 1, collaborationTaskId: null }),
    makeJob({ id: 101, collaborationId: 1, collaborationTaskId: 11 }),
  ];

  assert.deepEqual(resolveTaskLocateTarget(completedTask, jobs, messageIds), { kind: "message", id: "msg-t1" });
  assert.deepEqual(resolveTaskLocateTarget(runningTask, jobs, messageIds), { kind: "job", id: 101 });
  assert.equal(resolveTaskLocateTarget(deletedResultTask, jobs, messageIds), null);

  const collaboration = makeCollaboration({ id: 1, requestId: "req-1", anchorMessageId: "anchor-1" });
  assert.deepEqual(resolveCollaborationLocateTarget(collaboration, jobs, messageIds), { kind: "message", id: "anchor-1" });
  assert.deepEqual(
    resolveCollaborationLocateTarget(collaboration, jobs, new Set(["req-1"])),
    { kind: "message", id: "req-1" },
  );
  assert.deepEqual(
    resolveCollaborationLocateTarget(collaboration, jobs, new Set()),
    { kind: "job", id: 100 },
  );
});

test("isCollaborationCancellable allows planning, active, and failed collaborations only", () => {
  assert.equal(isCollaborationCancellable("planning"), true);
  assert.equal(isCollaborationCancellable("active"), true);
  assert.equal(isCollaborationCancellable("failed"), true);
  assert.equal(isCollaborationCancellable("retrying"), true);
  assert.equal(isCollaborationCancellable("interrupted"), true);
  assert.equal(isCollaborationCancellable("completed"), false);
  assert.equal(isCollaborationCancellable("cancelled"), false);
});

test("waiting for retry and interruption preserve completed progress without counting a failure", () => {
  const round = makeCollaboration({
    id: 1, status: "failed",
    tasks: [
      makeTask({ id: 1, taskKey: "T1", status: "completed" }),
      makeTask({ id: 2, taskKey: "T2", status: "failed" }),
    ],
  });
  for (const status of ["interrupted", "retrying"] as const) {
    const current = withJobStatus(round, [
      makeJob({ id: 3, status: "interrupted", collaborationId: 2 }),
      makeJob({ id: 4, status, collaborationTaskId: 2 }),
    ])!;
    assert.equal(current.status, status);
    const summary = summarizeCollaboration(current);
    assert.equal(summary.failed, 0);
    assert.equal(summary[status], 1);
    assert.equal(summary.progressPercent, 50);
    assert.equal(round.tasks[1].status, "failed");
  }
});
