import type {
  Collaboration,
  CollaborationStatus,
  CollaborationTask,
  CollaborationTaskStatus,
  ReplyJob,
} from "./chat.ts";

export type LocateTarget =
  | { kind: "message"; id: string }
  | { kind: "job"; id: number };

export type LocateRequest = LocateTarget & { nonce: number };

export interface CollaborationStage {
  stage: number;
  tasks: CollaborationTask[];
}

export interface CollaborationSummary {
  total: number;
  completed: number;
  skipped: number;
  running: number;
  queued: number;
  waiting: number;
  interrupted: number;
  retrying: number;
  failed: number;
  cancelled: number;
  doneCount: number;
  progressPercent: number;
  hasRework: boolean;
}

export type StatusBadgeVariant = "blue" | "green" | "destructive" | "secondary" | "outline" | "orange";

export interface StatusMeta {
  label: string;
  variant: StatusBadgeVariant;
}

export const COLLABORATION_STATUS_META: Record<CollaborationStatus, StatusMeta> = {
  interrupted: { label: "已中断", variant: "orange" },
  retrying: { label: "等待重试", variant: "secondary" },
  planning: { label: "规划中", variant: "blue" },
  active: { label: "进行中", variant: "blue" },
  completed: { label: "已完成", variant: "green" },
  failed: { label: "执行失败", variant: "destructive" },
  cancelled: { label: "已终止", variant: "secondary" },
};

export const TASK_STATUS_META: Record<CollaborationTaskStatus, StatusMeta> = {
  interrupted: COLLABORATION_STATUS_META.interrupted,
  retrying: COLLABORATION_STATUS_META.retrying,
  waiting: { label: "等待依赖", variant: "secondary" },
  queued: { label: "待执行", variant: "outline" },
  running: { label: "执行中", variant: "blue" },
  completed: { label: "已完成", variant: "green" },
  failed: { label: "执行失败", variant: "destructive" },
  skipped: { label: "已跳过", variant: "secondary" },
  cancelled: { label: "已取消", variant: "secondary" },
};

export function isCollaborationCancellable(status: CollaborationStatus): boolean {
  return status !== "completed" && status !== "cancelled";
}

export function withJobStatus(collaboration: Collaboration | null, jobs: ReplyJob[]): Collaboration | null {
  if (!collaboration || !isCollaborationCancellable(collaboration.status)) return collaboration;
  const job = jobs.find((item) => item.collaborationId === collaboration.id
    && (item.status === "interrupted" || item.status === "retrying"));
  const status = job?.status;
  if (status !== "interrupted" && status !== "retrying") return collaboration;
  return {
    ...collaboration,
    status,
    tasks: collaboration.tasks.map((task) => task.id === job?.collaborationTaskId ? { ...task, status } : task),
  };
}

export function isReworkTask(task: Pick<CollaborationTask, "taskKey">): boolean {
  return /^R\d+/i.test(task.taskKey.trim());
}

function compareTasks(left: CollaborationTask, right: CollaborationTask): number {
  return left.position - right.position || left.id - right.id;
}

export function layoutCollaborationTasks(tasks: CollaborationTask[]): CollaborationStage[] {
  if (tasks.length === 0) return [];

  const taskByKey = new Map<string, CollaborationTask>();
  for (const task of tasks) {
    taskByKey.set(task.taskKey.toLowerCase(), task);
  }

  const inDegree = new Map<string, number>();
  const dependents = new Map<string, string[]>();
  const stageByKey = new Map<string, number>();

  for (const task of tasks) {
    const key = task.taskKey.toLowerCase();
    inDegree.set(key, 0);
    dependents.set(key, []);
    stageByKey.set(key, 0);
  }

  for (const task of tasks) {
    const key = task.taskKey.toLowerCase();
    const seenDeps = new Set<string>();
    for (const rawDep of task.dependsOn) {
      const depKey = rawDep.toLowerCase();
      if (depKey === key || seenDeps.has(depKey) || !taskByKey.has(depKey)) continue;
      seenDeps.add(depKey);
      inDegree.set(key, (inDegree.get(key) ?? 0) + 1);
      dependents.get(depKey)?.push(key);
    }
  }

  const ready: string[] = [];
  for (const [key, degree] of inDegree.entries()) {
    if (degree === 0) ready.push(key);
  }
  ready.sort((left, right) => compareTasks(taskByKey.get(left)!, taskByKey.get(right)!));

  const visited = new Set<string>();
  let maxStage = 0;

  while (ready.length > 0) {
    const currentKey = ready.shift()!;
    visited.add(currentKey);
    const currentStage = stageByKey.get(currentKey) ?? 0;
    if (currentStage > maxStage) maxStage = currentStage;

    for (const nextKey of dependents.get(currentKey) ?? []) {
      const nextStage = Math.max(stageByKey.get(nextKey) ?? 0, currentStage + 1);
      stageByKey.set(nextKey, nextStage);
      const remaining = (inDegree.get(nextKey) ?? 1) - 1;
      inDegree.set(nextKey, remaining);
      if (remaining === 0) {
        ready.push(nextKey);
      }
    }
    ready.sort((left, right) => {
      const stageDiff = (stageByKey.get(left) ?? 0) - (stageByKey.get(right) ?? 0);
      if (stageDiff !== 0) return stageDiff;
      return compareTasks(taskByKey.get(left)!, taskByKey.get(right)!);
    });
  }

  if (visited.size < tasks.length) {
    const fallbackStage = visited.size > 0 ? maxStage + 1 : 0;
    for (const task of tasks) {
      const key = task.taskKey.toLowerCase();
      if (!visited.has(key)) {
        stageByKey.set(key, fallbackStage);
      }
    }
  }

  const grouped = new Map<number, CollaborationTask[]>();
  for (const task of tasks) {
    const stage = stageByKey.get(task.taskKey.toLowerCase()) ?? 0;
    const bucket = grouped.get(stage) ?? [];
    bucket.push(task);
    grouped.set(stage, bucket);
  }

  return [...grouped.entries()]
    .sort(([leftStage], [rightStage]) => leftStage - rightStage)
    .map(([stage, stageTasks]) => ({
      stage,
      tasks: [...stageTasks].sort(compareTasks),
    }));
}

export function selectActiveCollaboration(
  collaborations: Collaboration[],
  preferredId: number | null,
): Collaboration | null {
  if (collaborations.length === 0) return null;
  if (preferredId !== null) {
    const matched = collaborations.find((item) => item.id === preferredId);
    if (matched) return matched;
  }
  const inFlight = collaborations.find(
    (item) => item.status === "active" || item.status === "planning",
  );
  return inFlight ?? collaborations[0];
}

export function summarizeCollaboration(collaboration: Collaboration): CollaborationSummary {
  let completed = 0;
  let skipped = 0;
  let running = 0;
  let queued = 0;
  let waiting = 0;
  let interrupted = 0;
  let retrying = 0;
  let failed = 0;
  let cancelled = 0;
  let hasReworkTask = false;

  for (const task of collaboration.tasks) {
    if (isReworkTask(task)) hasReworkTask = true;
    switch (task.status) {
      case "completed":
        completed += 1;
        break;
      case "skipped":
        skipped += 1;
        break;
      case "running":
        running += 1;
        break;
      case "queued":
        queued += 1;
        break;
      case "waiting":
        waiting += 1;
        break;
      case "interrupted":
        interrupted += 1;
        break;
      case "retrying":
        retrying += 1;
        break;
      case "failed":
        failed += 1;
        break;
      case "cancelled":
        cancelled += 1;
        break;
    }
  }

  const total = collaboration.tasks.length;
  const doneCount = completed + skipped;
  const progressPercent = total > 0
    ? Math.round((doneCount / total) * 100)
    : collaboration.status === "completed"
      ? 100
      : 0;

  return {
    total,
    completed,
    skipped,
    running,
    queued,
    waiting,
    interrupted,
    retrying,
    failed,
    cancelled,
    doneCount,
    progressPercent,
    hasRework: collaboration.reworkCount > 0 || hasReworkTask,
  };
}

export function findTaskJob(task: CollaborationTask, jobs: ReplyJob[]): ReplyJob | undefined {
  return jobs.find((job) => job.collaborationTaskId === task.id);
}

export function findPlanningJob(collaboration: Collaboration, jobs: ReplyJob[]): ReplyJob | undefined {
  return jobs.find(
    (job) => job.collaborationId === collaboration.id && job.collaborationTaskId == null,
  );
}

export function resolveTaskLocateTarget(
  task: CollaborationTask,
  jobs: ReplyJob[],
  messageIds: ReadonlySet<string>,
): LocateTarget | null {
  if (task.resultMessageId && messageIds.has(task.resultMessageId)) {
    return { kind: "message", id: task.resultMessageId };
  }
  const taskJob = findTaskJob(task, jobs);
  if (taskJob) {
    return { kind: "job", id: taskJob.id };
  }
  return null;
}

export function resolveCollaborationLocateTarget(
  collaboration: Collaboration,
  jobs: ReplyJob[],
  messageIds: ReadonlySet<string>,
): LocateTarget | null {
  if (messageIds.has(collaboration.anchorMessageId)) {
    return { kind: "message", id: collaboration.anchorMessageId };
  }
  if (messageIds.has(collaboration.requestId)) {
    return { kind: "message", id: collaboration.requestId };
  }
  const planningJob = findPlanningJob(collaboration, jobs);
  if (planningJob) {
    return { kind: "job", id: planningJob.id };
  }
  return null;
}
