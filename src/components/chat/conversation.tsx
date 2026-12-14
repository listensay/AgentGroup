import { Fragment, Suspense, lazy, useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { openPath } from "@tauri-apps/plugin-opener";
import { Check, ChevronRight, Copy, ExternalLink, ImageOff, MessageSquare, Reply, RotateCcw, Trash2 } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Bubble, BubbleContent } from "@/components/ui/bubble";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger } from "@/components/ui/context-menu";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Empty, EmptyDescription, EmptyMedia } from "@/components/ui/empty";
import { Marker, MarkerContent, MarkerIcon } from "@/components/ui/marker";
import { Message as MessageRow, MessageAvatar, MessageContent, MessageFooter } from "@/components/ui/message";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Spinner } from "@/components/ui/spinner";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import {
  SELF_NAME,
  conversationEntries,
  dayLabel,
  messageExcerpt,
  timeLabel,
  type AgentCatalog,
  type AgentId,
  type Message,
  type MessageAttachment,
  type ReplyActivity,
  type ReplyJob,
} from "@/lib/chat";
import type { LocateRequest, LocateTarget } from "@/lib/collaboration";
import { cliName } from "@/lib/cli";
import { cn } from "@/lib/utils";
import { readMessageAttachmentUrl } from "@/lib/workspace";
import { Composer, type ComposerProps } from "./composer";
import { usePendingAction } from "./dialogs";
import { Avatar } from "./identity";
import { MarkdownContent } from "./markdown";
import { MentionText } from "./mention-text";

const ReplyTerminal = lazy(() => import("./reply-terminal").then((module) => ({ default: module.ReplyTerminal })));

function LoadingMarker({ children, label }: { children: string; label?: string }) {
  return <Marker role="status" aria-label={label} className="text-sm">
    <MarkerIcon><Spinner aria-hidden="true" /></MarkerIcon>
    <MarkerContent>{children}</MarkerContent>
  </Marker>;
}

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
  const [actionsContainer, setActionsContainer] = useState<HTMLDivElement | null>(null);
  useEffect(() => { setOpen(active); }, [active]);
  return (
    <Collapsible open={open} onOpenChange={setOpen} className="group/terminal ml-2.5 mt-4 w-full min-w-0">
      <div className="flex flex-wrap items-center gap-2">
        <CollapsibleTrigger asChild>
          <button
            type="button"
            aria-label={label}
            className="inline-flex h-7 cursor-pointer items-center gap-1 rounded-sm leading-none font-medium text-chat-muted transition-colors hover:text-chat-foreground focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-4 focus-visible:outline-ring"
          >
            <span>终端</span>
            <ChevronRight aria-hidden="true" className="size-4 shrink-0 transition-transform duration-150 group-data-[state=open]/terminal:rotate-90" />
          </button>
        </CollapsibleTrigger>
        <div ref={setActionsContainer} className="flex items-center" />
      </div>
      <CollapsibleContent forceMount={active || undefined} className="mt-2.5 data-[state=closed]:hidden">
        <Suspense fallback={<LoadingMarker>加载终端</LoadingMarker>}><ReplyTerminal jobId={jobId} active={active} label={label} actionsContainer={actionsContainer} /></Suspense>
      </CollapsibleContent>
    </Collapsible>
  );
}

function AvatarMenu({ name, avatar, onMention }: { name: string; avatar?: number | null; onMention: () => void }) {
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
        <Button ref={trigger} type="button" variant="ghost" size="icon-sm" className="size-[34px] rounded-full border-0 p-0"
          aria-label={label} aria-haspopup="menu" aria-expanded={open} aria-controls={open ? id : undefined}>
          <Avatar avatar={avatar} className="size-[34px]" />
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

function MessageMetadata({ name, model, badgeVariant, own = false, children }: {
  name: string; model: string; badgeVariant?: RoleBadgeVariant; own?: boolean; children?: ReactNode;
}) {
  return <MessageFooter className="min-h-[22px] flex-wrap gap-x-2 gap-y-1 text-sm wrap-anywhere">
    {!own && <>
      <Badge variant={badgeVariant ?? "secondary"} className="min-w-0 max-w-full whitespace-normal px-1.5 py-0.5 text-sm font-medium tracking-normal">{name}</Badge>
      {model && <span className="min-w-0">{model}</span>}
    </>}
    {children}
  </MessageFooter>;
}

function ConversationMessage({
  avatar,
  terminal,
  metadata,
  actions,
  own = false,
  status,
  messageId,
  jobId,
  highlighted = false,
  children,
}: {
  avatar?: ReactNode; terminal?: ReactNode; metadata: ReactNode; actions?: ReactNode;
  own?: boolean; status?: ReplyJob["status"]; messageId?: string; jobId?: number;
  highlighted?: boolean; children: ReactNode;
}) {
  const column = own ? "col-start-1" : "col-start-2";
  const bodyRow = terminal ? "row-start-2" : "row-start-1";
  return <MessageRow role="article" align={own ? "end" : "start"} data-own={own} data-job-status={status}
    data-message-id={messageId} data-job-id={jobId} data-highlighted={highlighted || undefined}
    className={cn(
      "grid gap-x-2 gap-y-2.5 rounded-cards transition-[box-shadow,background-color] duration-300",
      own ? "grid-cols-1" : "grid-cols-[34px_minmax(0,1fr)]",
      highlighted && "bg-primary/[0.04] ring-2 ring-primary/60 ring-offset-4 ring-offset-background",
    )}>
    {!own && <MessageAvatar className={`col-start-1 ${bodyRow} self-end overflow-visible group-has-data-[slot=message-footer]/message:translate-y-0`}>
      {avatar}
    </MessageAvatar>}
    <MessageContent className="contents">
      {terminal && <div className={`${column} row-start-1 min-w-0`}>{terminal}</div>}
      <div data-slot="message-body" className={`${column} ${bodyRow} flex min-w-0 ${own ? "justify-end" : ""}`}>{children}</div>
      <div className={`${column} ${terminal ? "row-start-3" : "row-start-2"} min-w-0`}>{metadata}</div>
      {actions && <div className={`${column} ${terminal ? "row-start-4" : "row-start-3"} min-w-0`}>{actions}</div>}
    </MessageContent>
  </MessageRow>;
}

function JobActivity({ job, name, avatar, model, badgeVariant, highlighted, onRetry, onDismissJob }: JobActions & {
  job: ReplyJob; name: string; avatar?: number | null; model: string; badgeVariant: RoleBadgeVariant; highlighted?: boolean;
}) {
  const { busy, run } = usePendingAction();
  const terminal = job.status === "running" || job.status === "failed" && job.error !== "前序任务执行失败，后续任务已停止";
  return (
    <ConversationMessage status={job.status} jobId={job.id} highlighted={highlighted} avatar={<Avatar avatar={avatar} className="size-[34px]" />}
      terminal={terminal && job.status === "failed" ? <TerminalPanel jobId={job.id} active={false} label={`${name}的终端`} /> : undefined}
      metadata={<MessageMetadata name={name} model={model} badgeVariant={badgeVariant}>
          {job.status === "failed" && <span>执行失败</span>}
        </MessageMetadata>}
      actions={job.status === "failed" && <div className="flex gap-1 px-3">
          {job.error !== "前序任务执行失败，后续任务已停止" && (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button type="button" size="icon-sm" variant="ghost" className="size-8" disabled={busy}
                  aria-label={`重试 ${name} 的回复`} onClick={() => void run(() => onRetry(job.id))}>
                  <RotateCcw className="size-3.5" aria-hidden="true" />
                </Button>
              </TooltipTrigger>
              <TooltipContent>重试</TooltipContent>
            </Tooltip>
          )}
          <Tooltip>
            <TooltipTrigger asChild>
              <Button type="button" size="icon-sm" variant="ghost" className="size-8" disabled={busy}
                aria-label={`移除 ${name} 的失败任务`} onClick={() => void run(() => onDismissJob(job.id))}>
                <Trash2 className="size-3.5" aria-hidden="true" />
              </Button>
            </TooltipTrigger>
            <TooltipContent>移除</TooltipContent>
          </Tooltip>
        </div>}>
      {job.status === "queued" && <LoadingMarker label={`${name}加载中`}>加载中</LoadingMarker>}
      {job.status === "running" && <TerminalPanel jobId={job.id} active label={`${name}的终端`} />}
      {job.status === "failed" && <Bubble variant="secondary">
        <BubbleContent className="border-0"><p role="alert" className="whitespace-pre-wrap wrap-anywhere text-destructive">{job.error ?? "执行失败"}</p></BubbleContent>
      </Bubble>}
    </ConversationMessage>
  );
}

async function copyTextToClipboard(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fallback below for environments without Clipboard API permission.
  }
  try {
    const area = document.createElement("textarea");
    area.value = text;
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    const ok = document.execCommand("copy");
    area.remove();
    return ok;
  } catch {
    return false;
  }
}

function AttachmentThumbnail({
  attachment,
  single,
  own,
  onPreview,
}: {
  attachment: MessageAttachment;
  single: boolean;
  own: boolean;
  onPreview: (attachment: MessageAttachment, url: string) => void;
}) {
  const [url, setUrl] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let cancelled = false;
    setFailed(false);
    void readMessageAttachmentUrl(attachment)
      .then((resolved) => {
        if (!cancelled) setUrl(resolved);
      })
      .catch(() => {
        if (!cancelled) setFailed(true);
      });
    return () => { cancelled = true; };
  }, [attachment.id, attachment.mimeType]);

  if (failed) {
    return (
      <div className={cn(
        "flex items-center gap-2 rounded-sm border px-3 py-2 text-[12px]",
        own ? "border-white/30 bg-white/10 text-white/90" : "border-separator bg-background text-chat-muted",
      )}>
        <ImageOff className="size-4 shrink-0" aria-hidden="true" />
        <span className="truncate">{attachment.name}</span>
      </div>
    );
  }

  if (!url) {
    return (
      <div
        aria-label={`加载图片 ${attachment.name}`}
        className={cn(
          "grid place-items-center rounded-sm",
          single ? "h-40 w-56" : "h-36 w-full",
          own ? "bg-white/15" : "bg-black/[0.05]",
        )}
      >
        <Spinner className="size-4" aria-hidden="true" />
      </div>
    );
  }

  return (
    <button
      type="button"
      onClick={() => onPreview(attachment, url)}
      aria-label={`查看图片 ${attachment.name}`}
      title={attachment.name}
      className={cn(
        "block cursor-pointer overflow-hidden rounded-sm border transition-opacity hover:opacity-95 focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring",
        single ? "w-fit max-w-full" : "w-full",
        own ? "border-white/25 bg-black/15" : "border-separator bg-background",
      )}
    >
      <img
        src={url}
        alt={attachment.name}
        className={single ? "max-h-72 max-w-full object-contain" : "h-36 w-full object-cover"}
      />
    </button>
  );
}

function ChatMessage({
  message,
  quotedMessage,
  model,
  badgeVariant,
  mentionName,
  highlighted,
  members,
  agents,
  projectPath,
  onMention,
  onQuote,
  onLocateMessage,
  onPreviewImage,
}: {
  message: Message;
  quotedMessage?: Message;
  model: string;
  badgeVariant?: RoleBadgeVariant;
  mentionName?: string;
  highlighted?: boolean;
  members: AgentId[];
  agents: AgentCatalog;
  projectPath?: string;
  onMention: (id: AgentId) => void;
  onQuote: (message: Message) => void;
  onLocateMessage: (id: string) => void;
  onPreviewImage: (attachment: MessageAttachment, url: string) => void;
}) {
  const { authorId, authorName, text, at, terminalId } = message;
  const attachments = message.attachments ?? [];
  const own = authorName === null;
  const avatar = (authorId ? agents[authorId]?.avatar : undefined) ?? message.authorAvatar;
  const [copied, setCopied] = useState(false);
  const copyTimer = useRef<number | null>(null);
  const hidePlaceholderText = attachments.length > 0 && text.trim() === "[图片]";

  useEffect(() => () => {
    if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
  }, []);

  function handleCopy() {
    const payload = hidePlaceholderText
      ? attachments.map((item) => item.path || item.name).join("\n")
      : text;
    void copyTextToClipboard(payload).then((ok) => {
      if (!ok) return;
      setCopied(true);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => {
        setCopied(false);
        copyTimer.current = null;
      }, 1800);
    });
  }

  const actionControls = (
    <span className={cn(
      "inline-flex items-center gap-0.5 transition-opacity",
      copied
        ? "opacity-100"
        : "opacity-0 group-hover/message:opacity-100 group-focus-within/message:opacity-100 pointer-coarse:opacity-100",
    )}>
      <button
        type="button"
        onClick={handleCopy}
        aria-label={copied ? "已复制消息" : "复制消息"}
        title={copied ? "已复制" : "复制"}
        className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-xs px-1.5 text-caption text-chat-muted transition-colors hover:bg-interaction-hover hover:text-chat-foreground focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring"
      >
        {copied ? <Check className="size-3.5" aria-hidden="true" /> : <Copy className="size-3.5" aria-hidden="true" />}
        <span>{copied ? "已复制" : "复制"}</span>
      </button>
      <button
        type="button"
        onClick={() => onQuote(message)}
        aria-label="引用回复"
        title="引用回复"
        className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-xs px-1.5 text-caption text-chat-muted transition-colors hover:bg-interaction-hover hover:text-chat-foreground focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring"
      >
        <Reply className="size-3.5" aria-hidden="true" />
        <span>引用</span>
      </button>
    </span>
  );

  return (
    <ConversationMessage own={own} messageId={message.id} highlighted={highlighted}
      avatar={own ? undefined : authorId && mentionName
          ? <AvatarMenu name={mentionName} avatar={avatar} onMention={() => onMention(authorId)} />
          : <Avatar avatar={avatar} className="size-[34px]" />}
      terminal={terminalId != null ? <TerminalPanel jobId={terminalId} active={false} label={`${authorName ?? SELF_NAME}的终端`} /> : undefined}
      metadata={<MessageMetadata name={authorName ?? SELF_NAME} model={model} badgeVariant={badgeVariant} own={own}>
          {own && actionControls}
          <time dateTime={new Date(at).toISOString()} className="shrink-0 tabular-nums">{timeLabel(at)}</time>
          {!own && actionControls}
        </MessageMetadata>}>
        <Bubble variant={own ? "default" : "secondary"} align={own ? "end" : "start"}>
          <BubbleContent className="border-0">
            {quotedMessage && (
              <button
                type="button"
                onClick={() => onLocateMessage(quotedMessage.id)}
                aria-label={`定位到${quotedMessage.authorName ?? SELF_NAME}的消息`}
                className={cn(
                  "mb-2 block w-full cursor-pointer rounded-sm px-2.5 py-1.5 my-2 text-left transition-colors focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring",
                  own
                    ? "bg-white/20 text-primary-foreground hover:bg-white/20"
                    : "bg-black/[0.04] text-chat-foreground hover:bg-black/[0.07]",
                )}
              >
                <span className={cn("block truncate text-[12px] font-medium", own ? "text-white/95" : "text-chat-foreground")}>
                  {quotedMessage.authorName ?? SELF_NAME}
                </span>
                <span className={cn("line-clamp-2 block text-[12px] leading-5", own ? "text-white/80" : "text-chat-muted")}>
                  {messageExcerpt(quotedMessage, 160)}
                </span>
              </button>
            )}
            {attachments.length > 0 && (
              <div className={cn(
                attachments.length === 1 ? "flex flex-col items-start" : "grid grid-cols-2 gap-2",
                !hidePlaceholderText && "mb-2",
              )}>
                {attachments.map((attachment) => (
                  <AttachmentThumbnail
                    key={attachment.id}
                    attachment={attachment}
                    single={attachments.length === 1}
                    own={own}
                    onPreview={onPreviewImage}
                  />
                ))}
              </div>
            )}
            {!hidePlaceholderText && (
              own
                ? <p className="whitespace-pre-wrap wrap-anywhere"><MentionText text={text} members={members} agents={agents} projectPath={projectPath} own /></p>
                : <MarkdownContent text={text} members={members} agents={agents} projectPath={projectPath} className="text-[14px] leading-7 [&_*]:text-[14px] [&_p]:leading-7" />
            )}
          </BubbleContent>
        </Bubble>
    </ConversationMessage>
  );
}

export function Conversation({
  messages,
  replyProgress,
  locateTarget = null,
  visible = true,
  onRetry,
  onDismissJob,
  onQuote,
  onMention,
  onLocateMessage,
  ...composer
}: ComposerProps & JobActions & {
  messages: Message[];
  replyProgress: Record<number, ReplyActivity>;
  locateTarget?: LocateRequest | null;
  visible?: boolean;
  onQuote: (message: Message) => void;
  onMention: (id: AgentId) => void;
  onLocateMessage: (id: string) => void;
}) {
  const { group, project, agents, draft } = composer;
  const logRef = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const handledLocateNonce = useRef<number | null>(null);
  const highlightTimer = useRef<number | null>(null);
  const [highlightedTarget, setHighlightedTarget] = useState<LocateTarget | null>(null);
  const [imagePreview, setImagePreview] = useState<{ attachment: MessageAttachment; url: string } | null>(null);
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
  const messagesById = new Map(messages.map((message) => [message.id, message]));
  const previousMessages = new Map(messages.map((message, index) => [message.id, messages[index - 1]]));

  useLayoutEffect(() => {
    const log = logRef.current;
    if (visible && log && follow.current && log.clientHeight > 0) log.scrollTop = log.scrollHeight;
  }, [visible, messages.length, group.jobs, draft, composer.attachments.length, composer.replyQuote?.id, replyProgress]);

  useEffect(() => () => {
    if (highlightTimer.current !== null) window.clearTimeout(highlightTimer.current);
  }, []);

  useEffect(() => {
    if (!visible || !locateTarget || handledLocateNonce.current === locateTarget.nonce) return;
    const log = logRef.current;
    if (!log) return;
    const escapedId = locateTarget.kind === "message"
      ? (typeof CSS !== "undefined" && typeof CSS.escape === "function"
        ? CSS.escape(locateTarget.id)
        : locateTarget.id.replace(/["\\]/g, "\\$&"))
      : "";
    const selector = locateTarget.kind === "message"
      ? `[data-message-id="${escapedId}"]`
      : `[data-job-id="${locateTarget.id}"]`;
    const target = log.querySelector<HTMLElement>(selector);
    if (!target) return;
    handledLocateNonce.current = locateTarget.nonce;
    follow.current = false;
    target.scrollIntoView({ behavior: "smooth", block: "center" });
    setHighlightedTarget({ kind: locateTarget.kind, id: locateTarget.id } as LocateTarget);
    if (highlightTimer.current !== null) window.clearTimeout(highlightTimer.current);
    highlightTimer.current = window.setTimeout(() => {
      highlightTimer.current = null;
      setHighlightedTarget((current) => {
        if (!current) return null;
        return current.kind === locateTarget.kind && current.id === locateTarget.id ? null : current;
      });
    }, 1800);
  }, [locateTarget, visible, messages.length, group.jobs.length]);

  return (
    <section className="chat-conversation col-start-1 row-start-2 flex min-h-0 min-w-0 flex-col bg-background text-foreground" aria-label={`${group.name}的对话`}>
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
              const isHighlighted = highlightedTarget?.kind === "job" && highlightedTarget.id === job.id;
              return <JobActivity key={`job:${job.id}`} job={job} name={agent.name} avatar={agent.avatar} model={jobModel} badgeVariant={jobBadge}
                highlighted={isHighlighted}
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
            const isHighlighted = highlightedTarget?.kind === "message" && highlightedTarget.id === message.id;
            return (
              <Fragment key={message.id}>
                {newDay && <Marker variant="separator"><MarkerContent>{dayLabel(message.at)}</MarkerContent></Marker>}
                <ChatMessage
                  message={message}
                  quotedMessage={message.quoteId ? messagesById.get(message.quoteId) : undefined}
                  model={messageModel}
                  badgeVariant={messageBadge}
                  highlighted={isHighlighted}
                  members={members}
                  agents={mentionAgents}
                  projectPath={project?.path}
                  onMention={onMention}
                  onQuote={onQuote}
                  onLocateMessage={onLocateMessage}
                  onPreviewImage={(attachment, url) => setImagePreview({ attachment, url })}
                  mentionName={message.authorId && group.members.includes(message.authorId) ? agents[message.authorId]?.name : undefined}
                />
              </Fragment>
            );
          })}
          {!messages.length && <Empty className="min-h-40 gap-2"><EmptyMedia><MessageSquare aria-hidden="true" /></EmptyMedia><EmptyDescription>暂无消息</EmptyDescription></Empty>}
        </div>
      </ScrollArea>
      <Composer {...composer} onSend={() => { follow.current = true; return composer.onSend(); }} />
      <Dialog open={!!imagePreview} onOpenChange={(next) => { if (!next) setImagePreview(null); }}>
        <DialogContent className="max-w-4xl" aria-describedby={undefined}>
          {imagePreview && (
            <>
              <DialogHeader>
                <DialogTitle className="truncate text-body font-medium">{imagePreview.attachment.name}</DialogTitle>
              </DialogHeader>
              <div className="flex max-h-[75dvh] items-center justify-center overflow-auto rounded-sm bg-muted/50 p-2">
                <img
                  src={imagePreview.url}
                  alt={imagePreview.attachment.name}
                  className="max-h-[70dvh] max-w-full object-contain"
                />
              </div>
              {imagePreview.attachment.path && (
                <div className="flex justify-end">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => { void openPath(imagePreview.attachment.path).catch(() => undefined); }}
                  >
                    <ExternalLink className="size-3.5" aria-hidden="true" />
                    外部打开
                  </Button>
                </div>
              )}
            </>
          )}
        </DialogContent>
      </Dialog>
    </section>
  );
}
