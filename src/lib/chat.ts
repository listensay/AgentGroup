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
}
export type AgentCatalog = Record<AgentId, AgentProfile>;
export interface MemberRole {
  id: AgentId;
  name: string;
  boundary: string;
}

const nameOrder = new Intl.Collator("zh-CN", { numeric: true });

export function agentsByName(agents: AgentCatalog) {
  return Object.entries(agents).sort(([leftId, left], [rightId, right]) =>
    nameOrder.compare(left.name, right.name) || leftId.localeCompare(rightId),
  );
}

export interface Project {
  id: string;
  name: string;
  path: string;
  collapsed: boolean;
}

export interface ReplyJob {
  id: number;
  agentId: string;
  messageId: string;
  status: "queued" | "running" | "failed";
  error: string | null;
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

export interface Group {
  id: string;
  projectId: string;
  name: string;
  topic: string;
  draft: string;
  pinnedAt: number | null;
  members: AgentId[];
  jobs: ReplyJob[];
}

export interface Message {
  id: string;
  replyTo: string | null;
  authorId: AgentId | null;
  authorName: string | null;
  authorRole: string | null;
  authorCli: CliId | null;
  authorModel: string | null;
  authorAvatar?: number | null;
  text: string;
  at: number;
  terminalId: number | null;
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
