import { Fragment, Suspense, lazy, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { ChevronRight, MessageSquare } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger } from "@/components/ui/context-menu";
import { Empty, EmptyDescription, EmptyMedia } from "@/components/ui/empty";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Spinner } from "@/components/ui/spinner";
import {
  SELF_NAME,
  conversationEntries,
  dayLabel,
  timeLabel,
  type AgentCatalog,
  type AgentId,
  type Message,
  type ReplyActivity,
  type ReplyJob,
} from "@/lib/chat";
import { cliName } from "@/lib/cli";
import { Composer, type ComposerProps } from "./composer";
import { usePendingAction } from "./dialogs";
import { Avatar } from "./identity";
import { MarkdownContent } from "./markdown";
import { MentionText } from "./mention-text";

const ReplyTerminal = lazy(() => import("./reply-terminal").then((module) => ({ default: module.ReplyTerminal })));

type RoleBadgeVariant = "blue" | "teal" | "pink" | "green" | "orange" | "purple";

const ROLE_BADGE_PALETTE: readonly RoleBadgeVariant[] = [
  "blue",
  "teal",
  "pink",
  "green",
  "orange",
  "purple",
];

const CUSTOM_ROLE_BADGE_ORDER: readonly RoleBadgeVariant[] = [
  "orange",
  "purple",
  "blue",
  "teal",
  "pink",
  "green",
];

const BUILTIN_ROLE_BADGES: Record<string, RoleBadgeVariant> = {
  planner: "blue",
  programmer: "teal",
  artist: "pink",
  tester: "green",
};

const KNOWN_ROLE_NAME_BADGES: Record<string, RoleBadgeVariant> = {
  策划: "blue",
  "策划 AI": "blue",
  程序: "teal",
  程序员: "teal",
  "程序员 AI": "teal",
  美术: "pink",
  "美术 AI": "pink",
  测试: "green",
  测试工程师: "green",
  "测试员 AI": "green",
};

function hashRoleKey(key: string): number {
  let hash = 2166136261;
  for (let index = 0; index < key.length; index += 1) {
    hash ^= key.charCodeAt(index);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

function buildRoleBadgeMap(agents: AgentCatalog): Map<AgentId, RoleBadgeVariant> {
  const map = new Map<AgentId, RoleBadgeVariant>();
  const customIds: AgentId[] = [];
  for (const id of Object.keys(agents)) {
    const builtin = BUILTIN_ROLE_BADGES[id];
    if (builtin) map.set(id, builtin);
    else customIds.push(id);
  }
  customIds.sort((left, right) => left.localeCompare(right));
  customIds.forEach((id, index) => {
    map.set(id, CUSTOM_ROLE_BADGE_ORDER[index % CUSTOM_ROLE_BADGE_ORDER.length]);
  });
  return map;
}

function resolveRoleBadge(
  badgeMap: Map<AgentId, RoleBadgeVariant>,
  authorId: AgentId | null | undefined,
  authorName: string | null | undefined,
): RoleBadgeVariant {
  if (authorId) {
    const assigned = badgeMap.get(authorId) ?? BUILTIN_ROLE_BADGES[authorId];
    if (assigned) return assigned;
  }
  if (authorName) {
    const known = KNOWN_ROLE_NAME_BADGES[authorName];
    if (known) return known;
  }
  const key = authorId || authorName || "agent";
  return ROLE_BADGE_PALETTE[hashRoleKey(key) % ROLE_BADGE_PALETTE.length];
}

function TerminalPanel({ jobId, active, label }: { jobId: number; active: boolean; label: string }) {
  const [open, setOpen] = useState(active);
  useEffect(() => { setOpen(active); }, [active]);
  return (
    <Collapsible open={open} onOpenChange={setOpen} className="group/terminal mt-1 mb-2.5 w-full min-w-0">
      <div className="flex flex-wrap items-center gap-2">
        <CollapsibleTrigger asChild>
          <button
            type="button"
            aria-label={label}
            className="inline-flex h-7 cursor-pointer items-center gap-1 rounded-sm text-body-sm leading-none font-medium text-chat-muted transition-colors hover:text-chat-foreground focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-4 focus-visible:outline-ring"
          >
            <span>终端</span>
            <ChevronRight aria-hidden="true" className="size-4 shrink-0 transition-transform duration-150 group-data-[state=open]/terminal:rotate-90" />
          </button>
        </CollapsibleTrigger>
        {active && (
          <span className="inline-flex h-7 items-center gap-1.5 text-caption leading-none text-chat-muted">
            <Spinner className="size-3.5" aria-hidden="true" />
            <span>执行中</span>
          </span>
        )}
      </div>
      <CollapsibleContent forceMount={active || undefined} className="mt-2.5 data-[state=closed]:hidden">
        <Suspense fallback={<Spinner aria-label="加载终端" />}><ReplyTerminal jobId={jobId} active={active} label={label} /></Suspense>
      </CollapsibleContent>
    </Collapsible>
  );
}

function AvatarMenu({ name, onMention }: { name: string; onMention: () => void }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const movingToComposer = useRef(false);
  const label = `${name}的头像菜单`;

  return (
    <ContextMenu open={open} modal={false} onOpenChange={(next) => {
      if (next) {
        movingToComposer.current = false;
        trigger.current?.focus({ preventScroll: true });
      }
      setOpen(next);
    }}>
      <ContextMenuTrigger asChild activateOnKeyboardClick>
        <Button ref={trigger} type="button" variant="ghost" size="icon-sm" className="size-10 rounded-full border-0 p-0"
          aria-label={label} aria-haspopup="menu" aria-expanded={open} aria-controls={open ? id : undefined}>
          <Avatar className="size-10" />
        </Button>
      </ContextMenuTrigger>
      <ContextMenuContent id={id} aria-label={label} className="max-w-64" collisionPadding={6}
        onCloseAutoFocus={(event) => { if (movingToComposer.current) event.preventDefault(); }}>
        <ContextMenuItem className="wrap-anywhere" onSelect={() => {
          movingToComposer.current = true;
          onMention();
        }}>@{name}</ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}

interface JobActions {
  onRetry: (id: number) => Promise<boolean>;
  onDismissJob: (id: number) => Promise<boolean>;
}

function JobActivity({ job, name, model, badgeVariant, onRetry, onDismissJob }: JobActions & {
  job: ReplyJob; name: string; model: string; badgeVariant: RoleBadgeVariant;
}) {
  const { busy, run } = usePendingAction();
  const terminal = job.status === "running" || job.status === "failed" && job.error !== "前序任务执行失败，后续任务已停止";
  return (
    <article data-job-status={job.status} className="flex min-w-0 items-start gap-2.5">
      <Avatar className="size-10" />
      <div className={`flex min-w-0 flex-col items-start gap-1.5 ${terminal ? "w-[calc(100%-3.125rem)] max-w-[52rem]" : "max-w-[min(86%,46rem)]"}`}>
        <div className="flex min-h-10 flex-wrap items-center gap-x-2 gap-y-1 text-caption wrap-anywhere text-chat-muted">
          <Badge variant={badgeVariant} className="inline-flex h-6 items-center justify-center px-2.5 py-0 text-body-sm leading-none font-medium tracking-normal text-chat-foreground">{name}</Badge>
          <strong className="inline-flex h-6 items-center text-body-sm leading-none font-semibold text-chat-foreground">{model}</strong>
          {job.status === "failed" && <span className="inline-flex h-6 items-center leading-none">执行失败</span>}
        </div>
        {terminal && <TerminalPanel jobId={job.id} active={job.status === "running"} label={`${name}的终端`} />}
        {job.status === "queued" && <Spinner className="mt-1 mb-2.5 size-5 text-chat-muted" aria-label={`${name}加载中`} />}
        {job.status === "failed" && <div aria-live="polite" className="max-w-full rounded-cards border border-separator bg-card px-4.5 py-3.5 text-body leading-[1.7] whitespace-pre-wrap wrap-anywhere text-chat-foreground">
          <p role="alert" className="text-destructive">{job.error ?? "执行失败"}</p>
        </div>}
        {job.status === "failed" && <div className="flex flex-wrap gap-2">
          {job.error !== "前序任务执行失败，后续任务已停止" && <Button type="button" size="sm" variant="outline" className="h-8 px-2" disabled={busy} aria-label={`重试 ${name} 的回复`} onClick={() => void run(() => onRetry(job.id))}>重试</Button>}
          <Button type="button" size="sm" variant="ghost" className="h-8 px-2" disabled={busy} aria-label={`移除 ${name} 的失败任务`} onClick={() => void run(() => onDismissJob(job.id))}>移除</Button>
        </div>}
      </div>
    </article>
  );
}

function ChatMessage({ message, model, badgeVariant, mentionName, members, agents, onMention }: {
  message: Message; model: string; badgeVariant?: RoleBadgeVariant; mentionName?: string;
  members: AgentId[]; agents: AgentCatalog; onMention: (id: AgentId) => void;
}) {
  const { authorId, authorName, text, at, terminalId } = message;
  const own = authorName === null;
  return (
    <article data-own={own} className="group/message flex min-w-0 items-start gap-2.5 data-[own=true]:flex-row-reverse">
      {authorId && mentionName
        ? <AvatarMenu name={mentionName} onMention={() => onMention(authorId)} />
        : <Avatar own={own} className="size-10" />}
      <div className={`flex min-w-0 flex-col items-start gap-1.5 group-data-[own=true]/message:items-end ${terminalId != null ? "w-[calc(100%-3.125rem)] max-w-[52rem]" : "max-w-[min(86%,46rem)]"}`}>
        <div className="flex min-h-10 flex-wrap items-center gap-x-2 gap-y-1 text-caption wrap-anywhere text-chat-muted group-data-[own=true]/message:flex-row-reverse">
          {own ? (
            <strong className="inline-flex h-6 items-center text-body-sm leading-none font-semibold text-chat-foreground">{SELF_NAME}</strong>
          ) : (
            <>
              <Badge variant={badgeVariant ?? "secondary"} className="inline-flex h-6 items-center justify-center px-2.5 py-0 text-body-sm leading-none font-medium tracking-normal text-chat-foreground">{authorName}</Badge>
              {model && <strong className="inline-flex h-6 items-center text-body-sm leading-none font-semibold text-chat-foreground">{model}</strong>}
            </>
          )}
          <time dateTime={new Date(at).toISOString()} className="inline-flex h-6 items-center leading-none tabular-nums">{timeLabel(at)}</time>
        </div>
        {terminalId != null && <TerminalPanel jobId={terminalId} active={false} label={`${authorName ?? SELF_NAME}的终端`} />}
        {own ? (
          <p className="max-w-full rounded-cards border border-separator bg-secondary px-4.5 py-3.5 text-body leading-[1.7] whitespace-pre-wrap wrap-anywhere text-chat-foreground"><MentionText text={text} members={members} agents={agents} /></p>
        ) : (
          <div className="max-w-full rounded-cards border border-separator bg-card px-4.5 py-3.5 text-body leading-[1.7] text-chat-foreground">
            <MarkdownContent text={text} members={members} agents={agents} />
          </div>
        )}
      </div>
    </article>
  );
}

export function Conversation({ messages, replyProgress, visible = true, onRetry, onDismissJob, ...composer }: ComposerProps & JobActions & {
  messages: Message[];
  replyProgress: Record<number, ReplyActivity>;
  visible?: boolean;
}) {
  const { group, agents, draft, onMention } = composer;
  const logRef = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const roleBadges = buildRoleBadgeMap(agents);
  const entries = conversationEntries(messages, group.jobs);
  const mentionAgents = { ...agents };
  const mentionMembers = new Set(group.members);
  for (const message of messages) {
    if (!message.authorName) continue;
    const id = message.authorId && agents[message.authorId]?.name === message.authorName
      ? message.authorId : `history:${message.authorName}`;
    mentionMembers.add(id);
    if (!mentionAgents[id]) {
      mentionAgents[id] = {
        name: message.authorName,
        role: message.authorRole ?? "",
        cli: message.authorCli ?? "codex",
      };
    }
  }
  const members = [...mentionMembers];
  const previousMessages = new Map(messages.map((message, index) => [message.id, messages[index - 1]]));

  useLayoutEffect(() => {
    const log = logRef.current;
    if (visible && log && follow.current && log.clientHeight > 0) log.scrollTop = log.scrollHeight;
  }, [visible, messages.length, group.jobs, draft, replyProgress]);

  return (
    <section className="col-start-1 row-start-2 flex min-h-0 min-w-0 flex-col" aria-label={`${group.name}的对话`}>
      <ScrollArea className="min-h-0 flex-1" viewportProps={{ ref: logRef, onScroll: (event) => {
        const log = event.currentTarget;
        if (log.clientHeight === 0) return;
        follow.current = log.scrollHeight - log.clientHeight - log.scrollTop < 64;
      } }}>
        <div role="log" aria-label="群聊消息" aria-live="polite" aria-relevant="additions text" className="mx-auto flex w-full max-w-[960px] flex-col gap-5 px-inset py-5">
          {entries.map((entry) => {
            if (entry.kind === "job") {
              const { job } = entry;
              const agent = agents[job.agentId];
              if (!agent) return null;
              const jobModel = agent.model || agent.defaultModel || cliName(agent.cli);
              const jobBadge = resolveRoleBadge(roleBadges, job.agentId, agent.name);
              return <JobActivity key={`job:${job.id}`} job={job} name={agent.name} model={jobModel} badgeVariant={jobBadge}
                onRetry={onRetry} onDismissJob={onDismissJob} />;
            }
            const { message } = entry;
            const previous = previousMessages.get(message.id);
            const newDay = !previous || new Date(previous.at).toDateString() !== new Date(message.at).toDateString();
            const author = message.authorId ? agents[message.authorId] : undefined;
            const messageModel = message.authorModel
              || author?.model
              || author?.defaultModel
              || (message.authorCli ? cliName(message.authorCli) : "");
            const messageBadge = message.authorName === null
              ? undefined
              : resolveRoleBadge(roleBadges, message.authorId, message.authorName);
            return (
              <Fragment key={message.id}>
                {newDay && <div className="flex items-center gap-3 text-caption text-muted-foreground before:h-px before:flex-1 before:bg-separator after:h-px after:flex-1 after:bg-separator">{dayLabel(message.at)}</div>}
                <ChatMessage message={message} model={messageModel} badgeVariant={messageBadge} members={members} agents={mentionAgents}
                  onMention={onMention} mentionName={message.authorId && group.members.includes(message.authorId) ? agents[message.authorId]?.name : undefined} />
              </Fragment>
            );
          })}
          {!messages.length && <Empty className="min-h-40 gap-2"><EmptyMedia><MessageSquare aria-hidden="true" /></EmptyMedia><EmptyDescription>暂无消息</EmptyDescription></Empty>}
        </div>
      </ScrollArea>
      <Composer {...composer} onSend={() => { follow.current = true; return composer.onSend(); }} />
    </section>
  );
}
