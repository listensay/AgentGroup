import { createContext, useContext, type ReactNode } from "react";

import { isMentionStart, mentionedAgentAt, type AgentCatalog, type AgentId } from "@/lib/chat";

interface MentionMembers {
  members: AgentId[];
  agents: AgentCatalog;
}

const MentionContext = createContext<MentionMembers>({ members: [], agents: {} });

export function MentionProvider({ members, agents, children }: MentionMembers & { children: ReactNode }) {
  return <MentionContext value={{ members, agents }}>{children}</MentionContext>;
}

interface MentionRange {
  start: number;
  end: number;
  id: AgentId;
}

export function mentionRanges(text: string, members: AgentId[], agents: AgentCatalog): MentionRange[] {
  const available = members.filter((id) => agents[id]);
  const ranges: MentionRange[] = [];
  for (let index = 0; index < text.length; index += 1) {
    if (!isMentionStart(text, index)) continue;
    // A member name inside a URL remains part of the URL.
    const wordStart = text.slice(0, index).search(/\S+$/);
    if (wordStart >= 0 && /^(?:https?:\/\/|mailto:)/i.test(text.slice(wordStart, index))) continue;
    const id = mentionedAgentAt(text, index, available, agents);
    if (!id) continue;
    const end = index + agents[id].name.length + 1;
    ranges.push({ start: index, end, id });
    index = end - 1;
  }
  return ranges;
}

export function MentionText({ text, members, agents, editing = false }: {
  text: string;
  members?: AgentId[];
  agents?: AgentCatalog;
  editing?: boolean;
}) {
  const context = useContext(MentionContext);
  const ranges = mentionRanges(text, members ?? context.members, agents ?? context.agents);
  const nodes: ReactNode[] = [];
  let cursor = 0;
  for (const range of ranges) {
    nodes.push(text.slice(cursor, range.start));
    nodes.push(
      <span key={range.start} data-mention={range.id}
        className={editing
          ? "rounded-tags bg-secondary text-primary outline outline-1 outline-primary/30 outline-offset-1"
          : "inline rounded-tags border border-primary/30 bg-secondary px-1 py-0.5 text-body-sm leading-normal font-medium text-primary box-decoration-clone"}>
        {text.slice(range.start, range.end)}
      </span>,
    );
    cursor = range.end;
  }
  nodes.push(text.slice(cursor));
  return <>{nodes}</>;
}
