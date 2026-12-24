import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  AtSign,
  Ban,
  CheckCircle2,
  ChevronLeft,
  ChevronRight,
  CirclePause,
  Clock,
  Crosshair,
  Plus,
  SkipForward,
  Square,
  X,
} from "lucide-react";

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Separator } from "@/components/ui/separator";
import { Spinner } from "@/components/ui/spinner";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import {
  canRetryJob,
  type RunJobAction,
  type AgentCatalog,
  type AgentId,
  type Collaboration,
  type CollaborationTask,
  type CollaborationTaskStatus,
  type Group,
  type Message,
  type Project,
  type ReplyJob,
} from "@/lib/chat";
import {
  COLLABORATION_STATUS_META,
  TASK_STATUS_META,
  findPlanningJob,
  findTaskJob,
  isCollaborationCancellable,
  isReworkTask,
  layoutCollaborationTasks,
  resolveCollaborationLocateTarget,
  resolveTaskLocateTarget,
  selectActiveCollaboration,
  summarizeCollaboration,
  withJobStatus,
  type LocateTarget,
} from "@/lib/collaboration";
import { cn } from "@/lib/utils";
import { usePendingAction } from "./dialogs";
import { GitChangesPanel } from "./git-changes-panel";
import { MemberIdentity } from "./identity";
import { JobControls, JobStatus } from "./job-controls";

interface DetailsProps {
  group: Group;
  project?: Project;
  agents: AgentCatalog;
  messages: Message[];
  collaborations: Collaboration[];
  onMention: (id: AgentId) => void;
  onReferenceFile?: (relativePath: string) => void;
  onAddMembers: (trigger: HTMLButtonElement) => void;
  onLocate: (target: LocateTarget) => void;
  onCancelCollaboration: (id: number) => Promise<boolean>;
  onRetryJob: RunJobAction;
}

function TaskStatusIcon({ status }: { status: CollaborationTaskStatus }) {
  switch (status) {
    case "running":
      return <Spinner className="size-3.5 shrink-0 text-mention" aria-hidden="true" />;
    case "completed":
      return <CheckCircle2 className="size-3.5 shrink-0 text-specimen-green-border" aria-hidden="true" />;
    case "failed":
      return <AlertCircle className="size-3.5 shrink-0 text-destructive" aria-hidden="true" />;
    case "skipped":
      return <SkipForward className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />;
    case "cancelled":
      return <Ban className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />;
    case "interrupted":
      return <CirclePause className="size-3.5 shrink-0" aria-hidden="true" />;
    case "retrying":
    case "waiting":
    case "queued":
      return <Clock className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />;
  }
}

const TASK_BADGE_COLORS = ["blue", "orange", "teal", "purple", "pink", "green"] as const;

function taskBadgeColor(task: CollaborationTask) {
  const number = Number(task.taskKey.match(/\d+$/)?.[0]);
  const index = number > 0 ? number - 1 : task.position;
  return TASK_BADGE_COLORS[index % TASK_BADGE_COLORS.length];
}

function taskCardTone(status: CollaborationTaskStatus): string {
  switch (status) {
    case "running":
      return "border-specimen-blue-border bg-specimen-blue/50";
    case "failed":
      return "border-destructive/60 bg-destructive/5";
    case "completed":
      return "border-border bg-card";
    case "interrupted":
    case "retrying":
    case "queued":
      return "border-border bg-secondary/50";
    case "waiting":
    case "skipped":
    case "cancelled":
      return "border-border/80 bg-secondary/30";
  }
}

function progressBarColor(status: Collaboration["status"]): string {
  switch (status) {
    case "completed":
      return "bg-specimen-green-border";
    case "failed":
      return "bg-destructive";
    case "cancelled":
    case "interrupted":
      return "bg-muted-foreground/60";
    case "retrying":
    case "planning":
    case "active":
      return "bg-primary";
  }
}

function TaskCard({
  task,
  stageNumber,
  parallelCount,
  agents,
  taskByKey,
  taskJob,
  locateTarget,
  onLocate,
  onRetryJob,
}: {
  task: CollaborationTask;
  stageNumber: number;
  parallelCount: number;
  agents: AgentCatalog;
  taskByKey: Map<string, CollaborationTask>;
  taskJob?: ReplyJob;
  locateTarget: LocateTarget | null;
  onLocate: (target: LocateTarget) => void;
  onRetryJob: RunJobAction;
}) {
  const [detailsOpen, setDetailsOpen] = useState(false);
  const detailsButtonRef = useRef<HTMLButtonElement>(null);
  const statusMeta = TASK_STATUS_META[task.status];
  const ownerName = (task.agentId ? agents[task.agentId]?.name : undefined) ?? task.agentName;
  const rework = isReworkTask(task);
  const activeError = task.status === "failed" ? (task.error || task.lastError) : null;
  const paused = task.status === "interrupted" || task.status === "retrying";
  const previousError = !paused && task.status !== "failed" ? task.lastError : null;
  const CardContent = locateTarget ? "button" : "div";

  const content = (
    <CardContent
      type={locateTarget ? "button" : undefined}
      onClick={locateTarget ? () => onLocate(locateTarget) : undefined}
      className={cn(
        "block w-full rounded-cards p-3 pb-0 text-left",
        locateTarget && "cursor-pointer transition-colors hover:bg-foreground/[0.04] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring",
      )}
    >
      <span className="flex flex-wrap items-center justify-between gap-2">
        <span className="flex min-w-0 flex-wrap items-center gap-1.5">
          <Badge variant={taskBadgeColor(task)} className="px-1.5 py-0.5 font-mono text-[12px] tracking-normal">
            {task.taskKey}
          </Badge>
          <span className="text-[12px] font-medium text-muted-foreground">
            阶段 {stageNumber}{parallelCount > 1 && ` · 并行 ${parallelCount}`}
          </span>
          {rework && (
            <Badge variant="orange" className="px-1.5 py-0.5 text-[12px] tracking-normal">
              返工
            </Badge>
          )}
          {task.attempt > 1 && (
            <span className="text-[12px] tabular-nums text-muted-foreground">第 {task.attempt} 次</span>
          )}
        </span>
        <span
          className={cn(
            "inline-flex shrink-0 items-center gap-1 text-[12px] font-medium",
            task.status === "failed" && "text-destructive",
            task.status === "running" && "text-mention",
            task.status === "completed" && "text-specimen-green-border",
            task.status !== "failed" && task.status !== "running" && task.status !== "completed" && "text-muted-foreground",
          )}
        >
          <TaskStatusIcon status={task.status} />
          {taskJob ? <JobStatus job={taskJob} /> : statusMeta.label}
        </span>
      </span>

      <span className="mt-2 block text-[14px] font-medium leading-5 text-foreground wrap-anywhere">{task.title}</span>
    </CardContent>
  );

  return (
    <article
      aria-label={`任务 ${task.taskKey} ${task.title}`}
      className={cn("rounded-cards border", taskCardTone(task.status))}
    >
      {content}
      <div className="mt-1.5 flex min-h-5.5 items-center justify-between gap-2 px-3 pb-3 text-[12px] leading-5 text-muted-foreground">
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <span className="min-w-0 truncate font-medium text-foreground/80">{ownerName}</span>
          {task.dependsOn.length > 0 && (
            <span className="flex max-w-[50%] shrink-0 flex-wrap items-center gap-1">
              <span>依赖</span>
              {task.dependsOn.map((dependencyKey, index) => {
                const dependency = taskByKey.get(dependencyKey.toLowerCase());
                const badge = (
                  <Badge
                    key={`${dependencyKey}-${index}`}
                    variant={dependency ? taskBadgeColor(dependency) : "secondary"}
                    className="px-1.5 py-0 font-mono text-[12px] tracking-normal"
                  >
                    {dependency?.taskKey ?? dependencyKey}
                  </Badge>
                );
                if (!dependency) return badge;
                return (
                  <Tooltip key={`${dependencyKey}-${index}`}>
                    <TooltipTrigger asChild>{badge}</TooltipTrigger>
                    <TooltipContent>
                      {dependency.taskKey} · {dependency.title}（{TASK_STATUS_META[dependency.status].label}）
                    </TooltipContent>
                  </Tooltip>
                );
              })}
            </span>
          )}
        </div>
        <Button
          ref={detailsButtonRef}
          type="button"
          variant="link"
          size="sm"
          className="h-auto px-0 py-0 text-[12px] font-medium leading-5 tracking-normal text-mention"
          aria-haspopup="dialog"
          aria-expanded={detailsOpen}
          onClick={() => setDetailsOpen(true)}
        >
          详情
        </Button>
      </div>
      {(activeError || (paused && taskJob?.error) || previousError) && (
        <div className="px-3 pb-3">
          {activeError && (
            <span
              role="alert"
              className="block rounded-sm border border-destructive/30 bg-destructive/5 px-2 py-1.5 text-[12px] leading-5 whitespace-pre-wrap wrap-anywhere text-destructive"
            >
              {activeError}
            </span>
          )}
          {paused && taskJob?.error && (
            <span className="block text-[12px] leading-5 text-muted-foreground wrap-anywhere">
              {taskJob.error}
            </span>
          )}
          {previousError && (
            <span className="text-[12px] leading-5 text-muted-foreground line-clamp-2 wrap-anywhere">
              上次失败：{previousError}
            </span>
          )}
        </div>
      )}
      {taskJob && canRetryJob(taskJob) && (
        <div className="flex flex-wrap items-center gap-1 px-3 pb-3">
          <JobControls job={taskJob} onAction={onRetryJob} />
        </div>
      )}
      <Dialog open={detailsOpen} onOpenChange={setDetailsOpen}>
        <DialogContent
          className="max-w-2xl select-text"
          aria-describedby={undefined}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            detailsButtonRef.current?.focus();
          }}
        >
          <DialogHeader>
            <DialogTitle className="text-heading-sm">阶段 {stageNumber} · {task.taskKey} 详情</DialogTitle>
          </DialogHeader>
          <p className="text-[14px] font-medium leading-6 whitespace-pre-wrap wrap-anywhere">{task.title}</p>
          <dl className="grid grid-cols-[auto_minmax(0,1fr)] items-start gap-x-4 gap-y-3 text-[14px] leading-6">
            <dt className="text-muted-foreground">状态</dt>
            <dd className="flex flex-wrap items-center gap-2">
              <Badge variant={statusMeta.variant} className="text-[12px] tracking-normal">
                {taskJob ? <JobStatus job={taskJob} /> : statusMeta.label}
              </Badge>
              {rework && <Badge variant="orange" className="text-[12px] tracking-normal">返工</Badge>}
              {parallelCount > 1 && <span>并行 {parallelCount}</span>}
            </dd>
            <dt className="text-muted-foreground">负责人</dt>
            <dd className="wrap-anywhere">{ownerName}</dd>
            {task.attempt > 1 && (
              <>
                <dt className="text-muted-foreground">执行次数</dt>
                <dd className="tabular-nums">{task.attempt}</dd>
              </>
            )}
            {task.dependsOn.length > 0 && (
              <>
                <dt className="text-muted-foreground">依赖任务</dt>
                <dd className="space-y-2">
                  {task.dependsOn.map((dependencyKey, index) => {
                    const dependency = taskByKey.get(dependencyKey.toLowerCase());
                    return (
                      <div key={`${dependencyKey}-${index}`} className="space-y-1">
                        <div className="flex flex-wrap items-center gap-2">
                          <Badge
                            variant={dependency ? taskBadgeColor(dependency) : "secondary"}
                            className="font-mono text-[12px] tracking-normal"
                          >
                            {dependency?.taskKey ?? dependencyKey}
                          </Badge>
                          {dependency && <span className="text-muted-foreground">{TASK_STATUS_META[dependency.status].label}</span>}
                        </div>
                        {dependency && <p className="wrap-anywhere">{dependency.title}</p>}
                      </div>
                    );
                  })}
                </dd>
              </>
            )}
          </dl>
          {task.description?.trim() && (
            <section className="space-y-2">
              <h3 className="text-[14px] font-semibold">任务说明</h3>
              <p className="text-[14px] leading-6 whitespace-pre-wrap wrap-anywhere">{task.description}</p>
            </section>
          )}
          {task.resultSummary?.trim() && (
            <section className="space-y-2">
              <h3 className="text-[14px] font-semibold">执行结果</h3>
              <p className="text-[14px] leading-6 whitespace-pre-wrap wrap-anywhere">{task.resultSummary}</p>
            </section>
          )}
          {(task.error || taskJob?.error) && (
            <section className="space-y-2">
              <h3 className="text-[14px] font-semibold">{task.status === "failed" ? "失败原因" : "执行信息"}</h3>
              <p className={cn("text-[14px] leading-6 whitespace-pre-wrap wrap-anywhere", task.status === "failed" && "text-destructive")}>
                {taskJob?.error || task.error}
              </p>
            </section>
          )}
          {task.lastError && task.lastError !== task.error && task.lastError !== taskJob?.error && (
            <section className="space-y-2">
              <h3 className="text-[14px] font-semibold">上次失败</h3>
              <p className="text-[14px] leading-6 whitespace-pre-wrap wrap-anywhere">{task.lastError}</p>
            </section>
          )}
        </DialogContent>
      </Dialog>
    </article>
  );
}

export function GroupDetails({
  group,
  project,
  agents,
  messages,
  collaborations,
  onMention,
  onReferenceFile,
  onAddMembers,
  onLocate,
  onCancelCollaboration,
  onRetryJob,
}: DetailsProps) {
  const running = new Set(group.jobs.filter((job) => job.status === "running").map((job) => job.agentId));
  const gitRefreshSignal = `${messages.length}:${group.jobs.map((job) => `${job.id}:${job.status}`).join(",")}`;
  const [selectedCollaborationId, setSelectedCollaborationId] = useState<number | null>(null);
  const [cancelDialogOpen, setCancelDialogOpen] = useState(false);
  const [isGitRepo, setIsGitRepo] = useState(false);
  const { busy: cancelling, run: runCancel } = usePendingAction();

  useEffect(() => {
    setSelectedCollaborationId(null);
    setCancelDialogOpen(false);
  }, [group.id]);

  const defaultCollaboration = useMemo(
    () => selectActiveCollaboration(collaborations, null),
    [collaborations],
  );
  const activeCollaboration = useMemo(
    () => withJobStatus(selectActiveCollaboration(collaborations, selectedCollaborationId), group.jobs),
    [collaborations, selectedCollaborationId, group.jobs],
  );

  const cancellable = activeCollaboration ? isCollaborationCancellable(activeCollaboration.status) : false;

  useEffect(() => {
    if (cancelDialogOpen && !cancellable) {
      setCancelDialogOpen(false);
    }
  }, [cancelDialogOpen, cancellable]);

  const messageIds = useMemo(() => new Set(messages.map((message) => message.id)), [messages]);
  const stages = useMemo(
    () => (activeCollaboration ? layoutCollaborationTasks(activeCollaboration.tasks) : []),
    [activeCollaboration],
  );
  const taskListRef = useRef<HTMLOListElement>(null);
  const scrollable = (activeCollaboration?.tasks.length ?? 0) > 2;
  useLayoutEffect(() => {
    const list = taskListRef.current;
    if (!list || !scrollable) return;
    const [first, second] = list.children;
    const fitTwoCards = () => {
      const height = second.getBoundingClientRect().bottom - first.getBoundingClientRect().top;
      list.style.maxHeight = `${height}px`;
    };
    fitTwoCards();
    const observer = new ResizeObserver(fitTwoCards);
    observer.observe(first);
    observer.observe(second);
    return () => {
      observer.disconnect();
      list.style.removeProperty("max-height");
    };
  }, [stages, scrollable]);
  const taskByKey = useMemo(() => {
    const map = new Map<string, CollaborationTask>();
    if (activeCollaboration) {
      for (const task of activeCollaboration.tasks) {
        map.set(task.taskKey.toLowerCase(), task);
      }
    }
    return map;
  }, [activeCollaboration]);

  const summary = activeCollaboration ? summarizeCollaboration(activeCollaboration) : null;
  const activeIndex = activeCollaboration
    ? collaborations.findIndex((item) => item.id === activeCollaboration.id)
    : -1;
  const roundNumber = activeIndex >= 0 ? collaborations.length - activeIndex : 0;
  const collaborationLocateTarget = activeCollaboration
    ? resolveCollaborationLocateTarget(activeCollaboration, group.jobs, messageIds)
    : null;
  const planningJob = activeCollaboration ? findPlanningJob(activeCollaboration, group.jobs) : undefined;
  const coordinatorName = activeCollaboration?.coordinatorId
    ? (agents[activeCollaboration.coordinatorId]?.name ?? activeCollaboration.coordinatorId)
    : null;

  function selectRoundByIndex(nextIndex: number) {
    const target = collaborations[nextIndex];
    if (!target) return;
    setSelectedCollaborationId(target.id === defaultCollaboration?.id ? null : target.id);
  }

  async function confirmCancelCollaboration() {
    if (!activeCollaboration) return;
    if (await onCancelCollaboration(activeCollaboration.id)) {
      setCancelDialogOpen(false);
    }
  }

  const showCollaboration = Boolean(activeCollaboration && summary);
  const showGitSeparator = showCollaboration && Boolean(project) && isGitRepo;
  const showBotSeparator = showCollaboration || (Boolean(project) && isGitRepo);

  return (
    <>
      <ScrollArea className="h-full min-h-0 select-none">
        <div className={cn("space-y-5 px-4 pb-5 xl:px-5", !showCollaboration && "pt-4")}>
          {showCollaboration && activeCollaboration && summary && (
          <section aria-label="当前协作进度">
            <div data-tauri-drag-region="deep" className="-mx-4 flex items-center justify-between gap-2 px-4 pt-4 pb-3 xl:-mx-5 xl:px-5">
              <h2 className="font-sans text-[14px] font-semibold leading-5 text-foreground">当前协作进度</h2>
              {activeCollaboration && (
                <Badge
                  variant={COLLABORATION_STATUS_META[activeCollaboration.status].variant}
                  className="px-2 py-0.5 text-[12px] tracking-normal"
                >
                  {COLLABORATION_STATUS_META[activeCollaboration.status].label}
                </Badge>
              )}
            </div>

            <div className="space-y-3">
                {collaborations.length > 1 && (
                  <div className="flex items-center justify-between gap-2 rounded-nav border border-border bg-secondary/40 px-2.5 py-1.5">
                    <span className="text-[12px] tabular-nums text-muted-foreground">
                      第 {roundNumber}/{collaborations.length} 轮
                    </span>
                    <div className="flex items-center gap-1">
                      <Tooltip>
                        <TooltipTrigger asChild>
                          <Button
                            type="button"
                            variant="ghost"
                            size="icon-sm"
                            className="size-7"
                            aria-label="上一轮协作"
                            disabled={activeIndex >= collaborations.length - 1}
                            onClick={() => selectRoundByIndex(activeIndex + 1)}
                          >
                            <ChevronLeft className="size-4" aria-hidden="true" />
                          </Button>
                        </TooltipTrigger>
                        <TooltipContent>上一轮</TooltipContent>
                      </Tooltip>
                      <Tooltip>
                        <TooltipTrigger asChild>
                          <Button
                            type="button"
                            variant="ghost"
                            size="icon-sm"
                            className="size-7"
                            aria-label="下一轮协作"
                            disabled={activeIndex <= 0}
                            onClick={() => selectRoundByIndex(activeIndex - 1)}
                          >
                            <ChevronRight className="size-4" aria-hidden="true" />
                          </Button>
                        </TooltipTrigger>
                        <TooltipContent>下一轮</TooltipContent>
                      </Tooltip>
                    </div>
                  </div>
                )}

                <div className="rounded-cards border border-border bg-secondary/35 p-3">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[14px] font-medium leading-5 text-foreground tabular-nums">
                      {summary.total > 0
                        ? `已完成 ${summary.doneCount}/${summary.total}`
                        : planningJob ? <JobStatus job={planningJob} /> : COLLABORATION_STATUS_META[activeCollaboration.status].label}
                    </span>
                    <div className="-my-1 -mr-1 flex shrink-0 items-center gap-1">
                      {collaborationLocateTarget && (
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <Button
                              type="button"
                              variant="ghost"
                              size="icon-sm"
                              className="size-7"
                              aria-label="定位消息"
                              onClick={() => onLocate(collaborationLocateTarget)}
                            >
                              <Crosshair className="size-3.5" aria-hidden="true" />
                            </Button>
                          </TooltipTrigger>
                          <TooltipContent>定位消息</TooltipContent>
                        </Tooltip>
                      )}
                      {cancellable && (
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <Button
                              type="button"
                              variant="ghost"
                              size="icon-sm"
                              className="size-7 text-destructive hover:bg-destructive/10 hover:text-destructive"
                              aria-label="终止协作"
                              onClick={() => setCancelDialogOpen(true)}
                            >
                              <Square className="size-3.5 fill-current" aria-hidden="true" />
                            </Button>
                          </TooltipTrigger>
                          <TooltipContent>终止协作</TooltipContent>
                        </Tooltip>
                      )}
                    </div>
                  </div>
                  {(activeCollaboration.reworkCount > 0 || summary.failed > 0) && (
                    <div className="mt-2 flex flex-wrap items-center gap-1.5">
                      {activeCollaboration.reworkCount > 0 && (
                        <Badge variant="orange" className="px-1.5 py-0.5 text-[12px] tracking-normal tabular-nums">
                          返工 {activeCollaboration.reworkCount} 次
                        </Badge>
                      )}
                      {summary.failed > 0 && (
                        <Badge variant="destructive" className="px-1.5 py-0.5 text-[12px] tracking-normal tabular-nums">
                          失败 {summary.failed}
                        </Badge>
                      )}
                    </div>
                  )}

                  {summary.total > 0 && (
                    <div
                      role="progressbar"
                      aria-label="协作完成进度"
                      aria-valuenow={summary.doneCount}
                      aria-valuemin={0}
                      aria-valuemax={summary.total}
                      className="mt-2.5 h-1.5 w-full overflow-hidden rounded-full bg-secondary"
                    >
                      <div
                        className={cn("h-full rounded-full transition-[width] duration-300", progressBarColor(activeCollaboration.status))}
                        style={{ width: `${summary.progressPercent}%` }}
                      />
                    </div>
                  )}

                  {activeCollaboration.continuationNote?.trim() && (
                    <p className="mt-2.5 text-[12px] leading-5 text-muted-foreground line-clamp-2 wrap-anywhere select-text">
                      继续指令：{activeCollaboration.continuationNote.trim()}
                    </p>
                  )}

                  {planningJob && canRetryJob(planningJob) && (
                    <div className="mt-3 flex flex-wrap items-center gap-1">
                      <JobControls job={planningJob} onAction={onRetryJob} />
                    </div>
                  )}
                </div>

                {stages.length === 0 ? (
                  <div className="rounded-cards border border-border bg-card p-3">
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-[14px] font-medium text-foreground">
                        {coordinatorName ? `协调者：${coordinatorName}` : "任务拆解"}
                      </span>
                      {activeCollaboration.status === "planning" && (
                        <Spinner className="size-4 text-mention" aria-label="规划中" />
                      )}
                    </div>
                    {planningJob && canRetryJob(planningJob) && planningJob.error && (
                      <p role={planningJob.status === "failed" ? "alert" : "status"}
                        className={cn("mt-2 text-[12px] leading-5 whitespace-pre-wrap wrap-anywhere", planningJob.status === "failed" ? "text-destructive" : "text-muted-foreground")}>
                        {planningJob.error}
                      </p>
                    )}
                  </div>
                ) : (
                  <ol
                    key={activeCollaboration.id}
                    ref={taskListRef}
                    className={cn("space-y-2 overflow-x-hidden overflow-y-auto", scrollable && "-mr-2.5 pr-2.5")}
                    aria-label="协作任务依赖顺序"
                  >
                    {stages.flatMap((stage, stageIndex) => stage.tasks.map((task) => (
                      <li key={task.id}>
                        <TaskCard
                          task={task}
                          stageNumber={stageIndex + 1}
                          parallelCount={stage.tasks.length}
                          agents={agents}
                          taskByKey={taskByKey}
                          taskJob={findTaskJob(task, group.jobs)}
                          locateTarget={resolveTaskLocateTarget(task, group.jobs, messageIds)}
                          onLocate={onLocate}
                          onRetryJob={onRetryJob}
                        />
                      </li>
                    )))}
                  </ol>
                )}
              </div>
          </section>
          )}

          {project && (
            <>
              {showGitSeparator && <Separator />}

              <GitChangesPanel
                project={project}
                groupId={group.id}
                refreshSignal={gitRefreshSignal}
                onReferenceFile={onReferenceFile}
                onRepoChange={setIsGitRepo}
              />
            </>
          )}

          {showBotSeparator && <Separator />}

          <section aria-label={group.botId ? "Bot" : "群组 Bot"}>
            <div className="flex items-center justify-between gap-2">
              <h2 className="font-sans text-[14px] font-semibold leading-5 text-foreground">{group.botId ? "Bot" : "群组 Bot"}</h2>
              {!group.botId && (
                <Tooltip>
                  <TooltipTrigger asChild>
                    <Button type="button" variant="ghost" size="icon-sm" aria-label="添加 Bot"
                      onClick={(event) => onAddMembers(event.currentTarget)}><Plus aria-hidden="true" /></Button>
                  </TooltipTrigger>
                  <TooltipContent>添加 Bot</TooltipContent>
                </Tooltip>
              )}
            </div>
            <ul className="-mx-1.5 mt-3 grid gap-1 [&_strong]:text-[14px]">
              {group.members.map((id) => {
                const agent = agents[id];
                if (!agent) return null;
                const disabled = agent.enabled === false;
                return (
                  <li key={id}>
                    <Button
                      type="button"
                      variant="ghost"
                      data-disabled-bot={disabled || undefined}
                      className={cn(
                        "group/person h-auto w-full justify-start gap-2.5 rounded-nav px-1.5 py-2 whitespace-normal",
                        disabled && "bg-muted/45 opacity-75 hover:bg-muted/65",
                      )}
                      onClick={() => onMention(id)}
                      aria-label={disabled ? `提及 ${agent.name}（已停用）` : `提及 ${agent.name}`}
                    >
                      <MemberIdentity
                        name={agent.name}
                        role={agent.model || agent.defaultModel || "默认模型"}
                        avatar={agent.avatar}
                        disabled={disabled}
                      />
                      {disabled && (
                        <Badge
                          variant="secondary"
                          className="ml-auto shrink-0 border-border/80 bg-muted px-1.5 py-0.5 text-[12px] tracking-normal text-muted-foreground"
                        >
                          已停用
                        </Badge>
                      )}
                      {running.has(id)
                        ? <Spinner className={cn("size-4 text-muted-foreground", !disabled && "ml-auto")} aria-label={`${agent.name}执行中`} />
                        : !disabled && <AtSign className="ml-auto size-4 text-mention opacity-0 group-hover/person:opacity-100 group-focus-visible/person:opacity-100" aria-hidden="true" />}
                    </Button>
                  </li>
                );
              })}
            </ul>
          </section>
        </div>
      </ScrollArea>

      <AlertDialog open={cancelDialogOpen} onOpenChange={setCancelDialogOpen}>
        <AlertDialogContent onBackdropClick={() => setCancelDialogOpen(false)}>
          <DialogHeader>
            <AlertDialogTitle className="text-heading-sm">终止协作</AlertDialogTitle>
          </DialogHeader>
          <AlertDialogDescription className="wrap-anywhere">
            将停止当前协作中尚未完成的任务，已生成的回复会保留。
          </AlertDialogDescription>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            className="absolute right-3 top-4"
            aria-label="关闭"
            onClick={() => setCancelDialogOpen(false)}
          >
            <X aria-hidden="true" />
          </Button>
          <DialogFooter>
            <AlertDialogCancel size="sm">取消</AlertDialogCancel>
            <AlertDialogAction
              size="sm"
              variant="destructive"
              disabled={cancelling}
              onClick={(event) => {
                event.preventDefault();
                void runCancel(confirmCancelCollaboration);
              }}
            >
              终止协作
            </AlertDialogAction>
          </DialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  );
}
