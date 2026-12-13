import { useEffect, useMemo, useState } from "react";
import {
  AlertCircle,
  ArrowDown,
  AtSign,
  Ban,
  CheckCircle2,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  Clock,
  Crosshair,
  Pencil,
  Plus,
  RotateCcw,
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
import { DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Separator } from "@/components/ui/separator";
import { Spinner } from "@/components/ui/spinner";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import {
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
  type LocateTarget,
} from "@/lib/collaboration";
import { cn } from "@/lib/utils";
import { usePendingAction } from "./dialogs";
import { GitChangesPanel } from "./git-changes-panel";
import { MemberIdentity } from "./identity";

interface DetailsProps {
  group: Group;
  project?: Project;
  agents: AgentCatalog;
  messages: Message[];
  collaborations: Collaboration[];
  onMention: (id: AgentId) => void;
  onReferenceFile?: (relativePath: string) => void;
  onAddMembers: (trigger: HTMLButtonElement) => void;
  onEditGroup: (trigger: HTMLButtonElement) => void;
  onLocate: (target: LocateTarget) => void;
  onCancelCollaboration: (id: number) => Promise<boolean>;
  onRetryJob: (id: number) => Promise<boolean>;
}

function TaskStatusIcon({ status }: { status: CollaborationTaskStatus }) {
  switch (status) {
    case "running":
      return <Spinner className="size-3.5 shrink-0 text-specimen-blue-border" aria-hidden="true" />;
    case "completed":
      return <CheckCircle2 className="size-3.5 shrink-0 text-specimen-green-border" aria-hidden="true" />;
    case "failed":
      return <AlertCircle className="size-3.5 shrink-0 text-destructive" aria-hidden="true" />;
    case "skipped":
      return <SkipForward className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />;
    case "cancelled":
      return <Ban className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />;
    case "waiting":
    case "queued":
      return <Clock className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />;
  }
}

function taskCardTone(status: CollaborationTaskStatus): string {
  switch (status) {
    case "running":
      return "border-specimen-blue-border/70 bg-specimen-blue/15";
    case "failed":
      return "border-destructive/60 bg-destructive/5";
    case "completed":
      return "border-border bg-card";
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
      return "bg-muted-foreground/60";
    case "planning":
    case "active":
      return "bg-primary";
  }
}

function TaskCard({
  task,
  agents,
  taskByKey,
  taskJob,
  locateTarget,
  expanded,
  onToggleExpand,
  onLocate,
  onRetryJob,
}: {
  task: CollaborationTask;
  agents: AgentCatalog;
  taskByKey: Map<string, CollaborationTask>;
  taskJob?: ReplyJob;
  locateTarget: LocateTarget | null;
  expanded: boolean;
  onToggleExpand: () => void;
  onLocate: (target: LocateTarget) => void;
  onRetryJob: (id: number) => Promise<boolean>;
}) {
  const { busy, run } = usePendingAction();
  const statusMeta = TASK_STATUS_META[task.status];
  const ownerName = (task.agentId ? agents[task.agentId]?.name : undefined) ?? task.agentName;
  const rework = isReworkTask(task);
  const activeError = task.status === "failed" ? (task.error || task.lastError) : null;
  const previousError = task.status !== "failed" && task.lastError ? task.lastError : null;
  const canRetry = taskJob?.status === "failed" && taskJob.error !== "前序任务执行失败，后续任务已停止";
  const hasExtraDetail = (
    task.description.trim().length > 0 && task.description.trim() !== task.title.trim()
  ) || Boolean(task.resultSummary?.trim());

  return (
    <article
      aria-label={`任务 ${task.taskKey} ${task.title}`}
      className={cn("rounded-cards border p-3 transition-colors", taskCardTone(task.status))}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
          <Badge variant="outline" className="px-1.5 py-0.5 font-mono text-[12px] tracking-normal">
            {task.taskKey}
          </Badge>
          {rework && (
            <Badge variant="orange" className="px-1.5 py-0.5 text-[12px] tracking-normal">
              返工
            </Badge>
          )}
          {task.attempt > 1 && (
            <span className="text-[12px] tabular-nums text-muted-foreground">第 {task.attempt} 次</span>
          )}
        </div>
        <span
          className={cn(
            "inline-flex shrink-0 items-center gap-1 text-[12px] font-medium",
            task.status === "failed" && "text-destructive",
            task.status === "running" && "text-specimen-blue-border",
            task.status === "completed" && "text-specimen-green-border",
            task.status !== "failed" && task.status !== "running" && task.status !== "completed" && "text-muted-foreground",
          )}
        >
          <TaskStatusIcon status={task.status} />
          {statusMeta.label}
        </span>
      </div>

      <p className="mt-2 text-[14px] font-medium leading-5 text-foreground wrap-anywhere">{task.title}</p>

      <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px] leading-5 text-muted-foreground">
        <span className="truncate font-medium text-foreground/80">{ownerName}</span>
        {task.dependsOn.length > 0 && (
          <div className="flex flex-wrap items-center gap-1">
            <span>依赖</span>
            {task.dependsOn.map((dependencyKey, index) => {
              const dependency = taskByKey.get(dependencyKey.toLowerCase());
              const badge = (
                <Badge
                  key={`${dependencyKey}-${index}`}
                  variant="secondary"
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
          </div>
        )}
      </div>

      {activeError && (
        <p
          role="alert"
          className="mt-2 rounded-sm border border-destructive/30 bg-destructive/5 px-2 py-1.5 text-[12px] leading-5 whitespace-pre-wrap wrap-anywhere text-destructive"
        >
          {activeError}
        </p>
      )}

      {previousError && (
        <p className="mt-1.5 text-[12px] leading-5 text-muted-foreground line-clamp-2 wrap-anywhere">
          上次失败：{previousError}
        </p>
      )}

      {expanded && hasExtraDetail && (
        <div className="mt-2 space-y-1.5 border-t border-separator/80 pt-2 text-[12px] leading-5 text-muted-foreground select-text">
          {task.description.trim().length > 0 && task.description.trim() !== task.title.trim() && (
            <p className="whitespace-pre-wrap wrap-anywhere">{task.description.trim()}</p>
          )}
          {task.resultSummary?.trim() && (
            <p className="whitespace-pre-wrap wrap-anywhere text-foreground/85">
              结果摘要：{task.resultSummary.trim()}
            </p>
          )}
        </div>
      )}

      {(locateTarget || canRetry || hasExtraDetail) && (
        <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
          {locateTarget && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="h-7 gap-1 px-2 text-[12px]"
              onClick={() => onLocate(locateTarget)}
            >
              <Crosshair className="size-3.5" aria-hidden="true" />
              定位消息
            </Button>
          )}
          {canRetry && taskJob && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="h-7 gap-1 px-2 text-[12px]"
              disabled={busy}
              onClick={() => void run(() => onRetryJob(taskJob.id))}
            >
              <RotateCcw className="size-3.5" aria-hidden="true" />
              重试
            </Button>
          )}
          {hasExtraDetail && (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="ml-auto h-7 gap-1 px-1.5 text-[12px] text-muted-foreground"
              onClick={onToggleExpand}
              aria-expanded={expanded}
            >
              {expanded ? "收起" : "详情"}
              {expanded
                ? <ChevronUp className="size-3.5" aria-hidden="true" />
                : <ChevronDown className="size-3.5" aria-hidden="true" />}
            </Button>
          )}
        </div>
      )}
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
  onEditGroup,
  onLocate,
  onCancelCollaboration,
  onRetryJob,
}: DetailsProps) {
  const running = new Set(group.jobs.filter((job) => job.status === "running").map((job) => job.agentId));
  const gitRefreshSignal = `${messages.length}:${group.jobs.map((job) => `${job.id}:${job.status}`).join(",")}`;
  const [selectedCollaborationId, setSelectedCollaborationId] = useState<number | null>(null);
  const [expandedTaskIds, setExpandedTaskIds] = useState<ReadonlySet<number>>(() => new Set());
  const [requirementExpanded, setRequirementExpanded] = useState(false);
  const [cancelDialogOpen, setCancelDialogOpen] = useState(false);
  const { busy: cancelling, run: runCancel } = usePendingAction();
  const { busy: retryingPlanning, run: runRetryPlanning } = usePendingAction();

  useEffect(() => {
    setSelectedCollaborationId(null);
    setExpandedTaskIds(new Set());
    setRequirementExpanded(false);
    setCancelDialogOpen(false);
  }, [group.id]);

  const defaultCollaboration = useMemo(
    () => selectActiveCollaboration(collaborations, null),
    [collaborations],
  );
  const activeCollaboration = useMemo(
    () => selectActiveCollaboration(collaborations, selectedCollaborationId),
    [collaborations, selectedCollaborationId],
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
  const trimmedTopic = group.topic.trim();
  const topicExpandable = trimmedTopic.length > 96 || trimmedTopic.includes("\n");

  function selectRoundByIndex(nextIndex: number) {
    const target = collaborations[nextIndex];
    if (!target) return;
    setSelectedCollaborationId(target.id === defaultCollaboration?.id ? null : target.id);
    setExpandedTaskIds(new Set());
  }

  function toggleTaskDetail(taskId: number) {
    setExpandedTaskIds((current) => {
      const next = new Set(current);
      if (next.has(taskId)) next.delete(taskId);
      else next.add(taskId);
      return next;
    });
  }

  async function confirmCancelCollaboration() {
    if (!activeCollaboration) return;
    if (await onCancelCollaboration(activeCollaboration.id)) {
      setCancelDialogOpen(false);
    }
  }

  return (
    <>
      <ScrollArea className="h-full min-h-0 select-none">
        <div className="space-y-5 px-4 py-5 pt-4 xl:px-5">
          <section aria-label="当前协作进度">
            <div className="flex items-center justify-between gap-2">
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

            {!activeCollaboration || !summary ? (
              <p className="mt-2.5 text-[14px] leading-5 text-muted-foreground">暂无协作任务</p>
            ) : (
              <div className="mt-3 space-y-3">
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
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span className="text-[14px] font-medium leading-5 text-foreground tabular-nums">
                      {summary.total > 0
                        ? `已完成 ${summary.doneCount}/${summary.total}`
                        : activeCollaboration.status === "planning"
                          ? "规划任务中"
                          : COLLABORATION_STATUS_META[activeCollaboration.status].label}
                    </span>
                    <div className="flex flex-wrap items-center gap-1.5">
                      {activeCollaboration.reworkCount > 0 && (
                        <Badge variant="orange" className="px-1.5 py-0.5 text-[12px] tracking-normal tabular-nums">
                          返工 {activeCollaboration.reworkCount}/{activeCollaboration.maxReworkRounds}
                        </Badge>
                      )}
                      {summary.failed > 0 && (
                        <Badge variant="destructive" className="px-1.5 py-0.5 text-[12px] tracking-normal tabular-nums">
                          失败 {summary.failed}
                        </Badge>
                      )}
                    </div>
                  </div>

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

                  {(collaborationLocateTarget || cancellable || planningJob?.status === "failed") && (
                    <div className="mt-3 flex flex-wrap items-center gap-2">
                      {collaborationLocateTarget && (
                        <Button
                          type="button"
                          variant="outline"
                          size="sm"
                          className="h-8 gap-1.5 px-2.5 text-[14px]"
                          onClick={() => onLocate(collaborationLocateTarget)}
                        >
                          <Crosshair className="size-3.5" aria-hidden="true" />
                          定位消息
                        </Button>
                      )}
                      {planningJob?.status === "failed" && (
                        <Button
                          type="button"
                          variant="outline"
                          size="sm"
                          className="h-8 gap-1.5 px-2.5 text-[14px]"
                          disabled={retryingPlanning}
                          onClick={() => void runRetryPlanning(() => onRetryJob(planningJob.id))}
                        >
                          <RotateCcw className="size-3.5" aria-hidden="true" />
                          重试
                        </Button>
                      )}
                      {cancellable && (
                        <Button
                          type="button"
                          variant="outline"
                          size="sm"
                          className="h-8 gap-1.5 border-destructive/40 px-2.5 text-[14px] text-destructive hover:bg-destructive/10 hover:text-destructive"
                          onClick={() => setCancelDialogOpen(true)}
                        >
                          <Square className="size-3 fill-current" aria-hidden="true" />
                          终止协作
                        </Button>
                      )}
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
                        <Spinner className="size-4 text-specimen-blue-border" aria-label="规划中" />
                      )}
                    </div>
                    {planningJob?.status === "failed" && planningJob.error && (
                      <p role="alert" className="mt-2 text-[12px] leading-5 whitespace-pre-wrap wrap-anywhere text-destructive">
                        {planningJob.error}
                      </p>
                    )}
                  </div>
                ) : (
                  <ol className="space-y-2" aria-label="协作任务依赖顺序">
                    {stages.map((stage, stageIndex) => (
                      <li key={stage.stage}>
                        {stageIndex > 0 && (
                          <div className="flex justify-center py-1 text-muted-foreground" aria-hidden="true">
                            <ArrowDown className="size-3.5" />
                          </div>
                        )}
                        <div className="space-y-2">
                          <div className="flex items-center justify-between gap-2 text-[12px] font-medium text-muted-foreground">
                            <span>阶段 {stageIndex + 1}</span>
                            {stage.tasks.length > 1 && <span>并行 {stage.tasks.length}</span>}
                          </div>
                          <div className="space-y-2">
                            {stage.tasks.map((task) => (
                              <TaskCard
                                key={task.id}
                                task={task}
                                agents={agents}
                                taskByKey={taskByKey}
                                taskJob={findTaskJob(task, group.jobs)}
                                locateTarget={resolveTaskLocateTarget(task, group.jobs, messageIds)}
                                expanded={expandedTaskIds.has(task.id)}
                                onToggleExpand={() => toggleTaskDetail(task.id)}
                                onLocate={onLocate}
                                onRetryJob={onRetryJob}
                              />
                            ))}
                          </div>
                        </div>
                      </li>
                    ))}
                  </ol>
                )}
              </div>
            )}
          </section>

          <Separator />

          <GitChangesPanel
            project={project}
            groupId={group.id}
            refreshSignal={gitRefreshSignal}
            onReferenceFile={onReferenceFile}
          />

          <Separator />

          <section aria-label="群组需求">
            <div className="flex items-center justify-between gap-2">
              <h2 className="font-sans text-[14px] font-semibold leading-5 text-foreground">群组需求</h2>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    aria-label="编辑需求"
                    onClick={(event) => onEditGroup(event.currentTarget)}
                  >
                    <Pencil className="size-4" aria-hidden="true" />
                  </Button>
                </TooltipTrigger>
                <TooltipContent>编辑需求</TooltipContent>
              </Tooltip>
            </div>
            {trimmedTopic ? (
              <div className="mt-2.5 rounded-cards border border-border bg-secondary/35 p-3">
                <p
                  className={cn(
                    "select-text whitespace-pre-wrap wrap-anywhere text-[14px] leading-6 text-foreground",
                    !requirementExpanded && "line-clamp-4",
                  )}
                >
                  {trimmedTopic}
                </p>
                {topicExpandable && (
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    className="-ml-2 mt-1 h-7 px-2 text-[14px] text-primary"
                    onClick={() => setRequirementExpanded((current) => !current)}
                    aria-expanded={requirementExpanded}
                  >
                    {requirementExpanded ? "收起" : "展开"}
                  </Button>
                )}
              </div>
            ) : (
              <p className="mt-2.5 text-[14px] leading-5 text-muted-foreground">暂无需求</p>
            )}
          </section>

          <Separator />

          <section aria-label="群组 Bot">
            <div className="flex items-center justify-between gap-2">
              <h2 className="font-sans text-[14px] font-semibold leading-5 text-foreground">群组 Bot</h2>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Button type="button" variant="ghost" size="icon-sm" aria-label="添加 Bot"
                    onClick={(event) => onAddMembers(event.currentTarget)}><Plus aria-hidden="true" /></Button>
                </TooltipTrigger>
                <TooltipContent>添加 Bot</TooltipContent>
              </Tooltip>
            </div>
            <ul className="-mx-1.5 mt-3 grid gap-1 [&_strong]:text-[14px]">
              {group.members.map((id) => {
                const agent = agents[id];
                if (!agent) return null;
                return (
                  <li key={id}>
                    <Button
                      type="button" variant="ghost" className="group/person h-auto w-full justify-start gap-2.5 rounded-nav px-1.5 py-2 whitespace-normal"
                      onClick={() => onMention(id)}
                      aria-label={`提及 ${agent.name}`}
                    >
                      <MemberIdentity name={agent.name} role={agent.model || agent.defaultModel || "默认模型"} avatar={agent.avatar} />
                      {running.has(id)
                        ? <Spinner className="ml-auto size-4 text-muted-foreground" aria-label={`${agent.name}执行中`} />
                        : <AtSign className="ml-auto size-4 text-muted-foreground opacity-0 group-hover/person:opacity-100 group-focus-visible/person:opacity-100" aria-hidden="true" />}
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
