import type { CliId } from "./cli";

export type AgentId = string;
export const SELF_NAME = "我";

export interface AgentProfile {
  name: string;
  avatar?: number | null;
  role: string;
  cli: CliId;
  model?: string | null;
  defaultModel?: string | null;
  collapsed?: boolean;
  enabled?: boolean;
  position?: number;
  strengths?: string[];
  taboos?: string[];
}
export type AgentCatalog = Record<AgentId, AgentProfile>;
export interface MemberRole {
  id: AgentId;
  name: string;
  boundary: string;
}

const nameOrder = new Intl.Collator("zh-CN", { numeric: true });

export function agentsInOrder(agents: AgentCatalog) {
  return Object.entries(agents).sort(([leftId, left], [rightId, right]) => {
    const leftPos = typeof left.position === "number" ? left.position : Number.MAX_SAFE_INTEGER;
    const rightPos = typeof right.position === "number" ? right.position : Number.MAX_SAFE_INTEGER;
    if (leftPos !== rightPos) return leftPos - rightPos;
    return nameOrder.compare(left.name, right.name) || leftId.localeCompare(rightId);
  });
}

export function agentsByName(agents: AgentCatalog) {
  return agentsInOrder(agents);
}

export function normalizeTags(tags: string[]): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const raw of tags) {
    const value = raw.trim();
    if (!value) continue;
    const key = value.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(value);
  }
  return result;
}

export function splitTagInput(raw: string): string[] {
  return normalizeTags(raw.split(/[,，、\n]/));
}

export interface Project {
  id: string;
  name: string;
  path: string;
  collapsed: boolean;
}

export type WorktreeConfig =
  | { mode: "none" }
  | { mode: "existing"; path: string }
  | { mode: "create"; branch?: string; baseRef?: string };

export interface GitWorktreeEntry {
  path: string;
  branch: string | null;
  head: string | null;
  detached: boolean;
  isMain: boolean;
  locked: boolean;
  prunable: boolean;
  exists: boolean;
}

export interface ProjectWorktreesReport {
  isRepo: boolean;
  repoRoot: string | null;
  worktrees: GitWorktreeEntry[];
  error: string | null;
}

export interface ReplyJob {
  id: number;
  agentId: string;
  messageId: string;
  status: "queued" | "running" | "failed" | "interrupted" | "retrying" | "waiting";
  retryCount?: number;
  retryAt?: number | null;
  hasSession?: boolean;
  canResume?: boolean;
  error: string | null;
  collaborationId?: number | null;
  collaborationTaskId?: number | null;
}

export type CollaborationStatus =
  | "interrupted"
  | "retrying"
  | "planning"
  | "active"
  | "completed"
  | "failed"
  | "cancelled";

export type CollaborationTaskStatus =
  | "interrupted"
  | "retrying"
  | "waiting"
  | "queued"
  | "running"
  | "completed"
  | "failed"
  | "skipped"
  | "cancelled";

export interface CollaborationTask {
  id: number;
  collaborationId: number;
  taskKey: string;
  agentId: string | null;
  agentName: string;
  title: string;
  description: string;
  dependsOn: string[];
  status: CollaborationTaskStatus;
  resultMessageId: string | null;
  resultSummary: string | null;
  error: string | null;
  lastError: string | null;
  attempt: number;
  createdBy: string | null;
  position: number;
}

export interface Collaboration {
  id: number;
  groupId: string;
  requestId: string;
  anchorMessageId: string;
  coordinatorId: string | null;
  participants: AgentId[];
  status: CollaborationStatus;
  reworkCount: number;
  continuationNote: string | null;
  updatedAt: number;
  tasks: CollaborationTask[];
}

export interface ReplyProgress {
  jobId: number;
  agentId: string;
  messageId: string;
  kind: "step" | "append" | "output" | "log";
  text: string;
}

export interface ReplyActivity {
  steps: string[];
  response: string;
  output: string;
}

export interface MessageAttachment {
  id: string;
  name: string;
  mimeType: string;
  path: string;
  byteSize: number;
}

export interface StagedAttachment {
  name: string;
  mimeType: string;
  storageName: string;
  byteSize: number;
}

export interface PendingImage {
  id: string;
  file: File;
  name: string;
  mimeType: string;
  size: number;
  previewUrl: string;
}

export interface ProjectFileEntry {
  path: string;
  isDir: boolean;
}

export interface MessageSearchHit {
  id: string;
  groupId: string;
  groupName: string;
  projectId: string | null;
  projectName: string | null;
  botId: string | null;
  botName: string | null;
  authorName: string | null;
  text: string;
  at: number;
}

export const JOB_STATUS_LABEL = {
  queued: "启动中",
  running: "执行中",
  failed: "执行失败",
  interrupted: "已中断",
  retrying: "等待重试",
  waiting: "等待依赖",
} satisfies Record<ReplyJob["status"], string>;

export type JobAction = "retryJob" | "restartJob" | "cancelRetry";
export type RunJobAction = (id: number, type?: JobAction) => Promise<boolean>;

export function canRetryJob(job: ReplyJob) {
  return job.status === "failed" || job.status === "interrupted" || job.status === "retrying";
}

export type GroupJobStatus = ReplyJob["status"] | null;

export function groupJobStatus(jobs: ReplyJob[]): GroupJobStatus {
  if (jobs.some((job) => job.status === "running")) return "running";
  if (jobs.some((job) => job.status === "queued")) return "queued";
  if (jobs.some((job) => job.status === "retrying")) return "retrying";
  if (jobs.some((job) => job.status === "interrupted")) return "interrupted";
  if (jobs.some((job) => job.status === "failed")) return "failed";
  if (jobs.some((job) => job.status === "waiting")) return "waiting";
  return null;
}

export interface Group {
  id: string;
  projectId: string | null;
  botId: string | null;
  name: string;
  topic: string;
  draft: string;
  pinnedAt: number | null;
  worktreePath?: string | null;
  worktreeBranch?: string | null;
  worktreeManaged?: boolean;
  members: AgentId[];
  jobs: ReplyJob[];
}

export function groupWorktreeLabel(group: Pick<Group, "worktreePath" | "worktreeBranch">): string | null {
  const branch = group.worktreeBranch?.trim();
  if (branch) return branch;
  const rawPath = group.worktreePath?.trim();
  if (!rawPath) return null;
  const normalized = rawPath.replace(/[\\/]+$/, "");
  return normalized.split(/[\\/]/).at(-1) || normalized;
}

export interface Message {
  id: string;
  replyTo: string | null;
  quoteId?: string | null;
  authorId: AgentId | null;
  authorName: string | null;
  authorRole: string | null;
  authorCli: CliId | null;
  authorModel: string | null;
  authorAvatar?: number | null;
  text: string;
  at: number;
  terminalId: number | null;
  attachments?: MessageAttachment[];
}

export type ConversationEntry =
  | { kind: "message"; message: Message }
  | { kind: "job"; job: ReplyJob };

// A dispatch can point at an earlier reply. Keep its pending work after the
// latest completed reply to the same request, preserving stored message order.
export function conversationEntries(messages: Message[], jobs: ReplyJob[]): ConversationEntry[] {
  const requests = new Map<string, string>();
  const lastReply = new Map<string, number>();
  messages.forEach((message, index) => {
    const request = message.replyTo ?? message.id;
    requests.set(message.id, request);
    lastReply.set(request, index);
  });
  const pending = new Map<number, ReplyJob[]>();
  const detached: ReplyJob[] = [];
  for (const job of [...jobs].sort((left, right) => left.id - right.id)) {
    const request = requests.get(job.messageId);
    const index = request === undefined ? undefined : lastReply.get(request);
    if (index === undefined) {
      detached.push(job);
      continue;
    }
    const entries = pending.get(index) ?? [];
    entries.push(job);
    pending.set(index, entries);
  }
  const entries: ConversationEntry[] = [];
  messages.forEach((message, index) => {
    entries.push({ kind: "message", message });
    for (const job of pending.get(index) ?? []) entries.push({ kind: "job", job });
  });
  for (const job of detached) entries.push({ kind: "job", job });
  return entries;
}

export function isMentionStart(text: string, index: number) {
  return text[index] === "@" && !/[\w@]/.test(text.charAt(index - 1));
}

export interface FileRefRange {
  start: number;
  end: number;
  path: string;
}

export function isFileRefStart(text: string, index: number) {
  return text[index] === "#" && !/[\w#]/.test(text.charAt(index - 1));
}

export function formatFileRef(path: string) {
  return /\s/.test(path) ? `#"${path}"` : `#${path}`;
}

function looksLikeFilePath(candidate: string) {
  if (!candidate || candidate.startsWith("#")) return false;
  if (candidate.includes("/")) return candidate.length > 1 && /[A-Za-z0-9_\u4e00-\u9fff]/.test(candidate);
  return /^[^/\\:*?"<>|]+\.[A-Za-z][A-Za-z0-9]{0,9}$/.test(candidate);
}

function trimTrailingRefPunctuation(raw: string) {
  let value = raw;
  while (value.length > 0 && /[.,;:!?，。；：！？】」》)]$/.test(value)) {
    value = value.slice(0, -1);
  }
  return value;
}

export function fileRefRanges(text: string): FileRefRange[] {
  const ranges: FileRefRange[] = [];
  for (let index = 0; index < text.length; index += 1) {
    if (!isFileRefStart(text, index)) continue;
    const wordStart = text.slice(0, index).search(/\S+$/);
    if (wordStart >= 0 && /^(?:https?:\/\/|mailto:)/i.test(text.slice(wordStart, index))) continue;
    if (text[index + 1] === "\"") {
      const close = text.indexOf("\"", index + 2);
      if (close > index + 2) {
        const candidate = text.slice(index + 2, close);
        if (!/[\r\n]/.test(candidate) && looksLikeFilePath(candidate)) {
          ranges.push({ start: index, end: close + 1, path: candidate });
          index = close;
          continue;
        }
      }
    }
    const rest = text.slice(index + 1);
    const match = rest.match(/^[^\s"'`<>()[\]{}，。；：！？、】【「」『』《》（）]+/);
    if (!match) continue;
    const candidate = trimTrailingRefPunctuation(match[0]);
    if (!looksLikeFilePath(candidate)) continue;
    const end = index + 1 + candidate.length;
    ranges.push({ start: index, end, path: candidate });
    index = end - 1;
  }
  return ranges;
}

export function joinProjectPath(root: string, relative: string) {
  const sep = root.includes("\\") && !root.includes("/") ? "\\" : "/";
  const cleanRoot = root.replace(/[\\/]+$/, "");
  const cleanRel = relative.replace(/^[\\/]+/, "").replace(/[\\/]+/g, sep);
  return `${cleanRoot}${sep}${cleanRel}`;
}

export function messageExcerpt(message: Pick<Message, "text" | "attachments">, maxChars = 120) {
  const raw = message.text.trim();
  const attachments = message.attachments ?? [];
  const base = raw === "[图片]" && attachments.length > 0
    ? `[图片] ${attachments.map((item) => item.name).join("、")}`
    : raw;
  const compact = base.replace(/\s+/g, " ");
  return compact.length > maxChars ? `${compact.slice(0, maxChars).trimEnd()}…` : compact;
}

// Prefer the longest full name when members share a prefix, including names with spaces.
export function mentionedAgentAt(
  text: string, start: number, members: AgentId[], agents: AgentCatalog,
) {
  let match: AgentId | undefined;
  for (const id of members) {
    const { name } = agents[id];
    const end = start + 1 + name.length;
    if (
      (!match || name.length > agents[match].name.length) &&
      text.slice(start + 1, end).toLowerCase() === name.toLowerCase() &&
      !/\w/.test(text.charAt(end))
    ) {
      match = id;
    }
  }
  return match;
}

const clock = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});
const calendar = new Intl.DateTimeFormat("zh-CN", { month: "long", day: "numeric" });

export function timeLabel(at: number) {
  return clock.format(at);
}

export function dayLabel(at: number) {
  const day = new Date(at).toDateString();
  const today = new Date();
  if (day === today.toDateString()) return "今天";
  today.setDate(today.getDate() - 1);
  return day === today.toDateString() ? "昨天" : calendar.format(at);
}
