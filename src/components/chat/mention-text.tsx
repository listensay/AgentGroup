import { createContext, useContext, type ReactNode } from "react";
import { openPath } from "@tauri-apps/plugin-opener";

import {
  fileRefRanges,
  isMentionStart,
  joinProjectPath,
  mentionedAgentAt,
  type AgentCatalog,
  type AgentId,
  type FileRefRange,
} from "@/lib/chat";
import { cn } from "@/lib/utils";

interface MentionMembers {
  members: AgentId[];
  agents: AgentCatalog;
  projectPath?: string;
}

const MentionContext = createContext<MentionMembers>({ members: [], agents: {} });

export function useProjectPath() {
  return useContext(MentionContext).projectPath;
}

export function MentionProvider({
  members,
  agents,
  projectPath,
  children,
}: MentionMembers & { children: ReactNode }) {
  return <MentionContext value={{ members, agents, projectPath }}>{children}</MentionContext>;
}

export interface MentionRange {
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

type InlineToken =
  | { kind: "mention"; start: number; end: number; id: AgentId }
  | { kind: "file"; start: number; end: number; path: string };

function mergeTokens(mentions: MentionRange[], files: FileRefRange[]): InlineToken[] {
  const tokens: InlineToken[] = mentions.map((range) => ({ kind: "mention", ...range }));
  for (const file of files) {
    const overlaps = mentions.some((mention) => file.start < mention.end && file.end > mention.start);
    if (!overlaps) tokens.push({ kind: "file", ...file });
  }
  tokens.sort((left, right) => left.start - right.start);
  return tokens;
}

export function MentionText({
  text,
  members,
  agents,
  ranges,
  fileRefs,
  projectPath,
  own = false,
  editing = false,
}: {
  text: string;
  members?: AgentId[];
  agents?: AgentCatalog;
  ranges?: MentionRange[];
  fileRefs?: FileRefRange[];
  projectPath?: string;
  own?: boolean;
  editing?: boolean;
}) {
  const context = useContext(MentionContext);
  const resolvedProjectPath = projectPath ?? context.projectPath;
  const mentions = ranges ?? mentionRanges(text, members ?? context.members, agents ?? context.agents);
  const files = fileRefs ?? fileRefRanges(text);
  const tokens = mergeTokens(mentions, files);
  const nodes: ReactNode[] = [];
  let cursor = 0;
  for (const token of tokens) {
    if (token.start > cursor) {
      nodes.push(text.slice(cursor, token.start));
    }
    const raw = text.slice(token.start, token.end);
    if (token.kind === "mention") {
      nodes.push(
        <span
          key={`m-${token.start}`}
          data-mention={token.id}
          className={cn(
            "inline rounded-tags px-0.5 py-[3px] text-[14px] box-decoration-clone [line-height:inherit]",
            own
              ? "bg-white text-black"
              : editing
                ? "bg-primary text-white"
                : "bg-mention text-white group-data-[variant=secondary]/bubble:bg-primary",
          )}
        >
          {raw}
        </span>,
      );
    } else if (editing || !resolvedProjectPath) {
      nodes.push(
        <span
          key={`f-${token.start}`}
          data-file-ref={token.path}
          className={own
            ? "inline rounded-tags bg-white/20 px-0.5 py-[3px] text-[14px] text-white box-decoration-clone [line-height:inherit]"
            : "inline rounded-tags bg-specimen-blue px-0.5 py-[3px] text-[14px] text-mention inset-ring inset-ring-specimen-blue-border box-decoration-clone [line-height:inherit]"}
        >
          {raw}
        </span>,
      );
    } else {
      const targetPath = joinProjectPath(resolvedProjectPath, token.path);
      nodes.push(
        <button
          key={`f-${token.start}`}
          type="button"
          data-file-ref={token.path}
          title={targetPath}
          onClick={() => { void openPath(targetPath).catch(() => undefined); }}
          className={own
            ? "inline cursor-pointer rounded-tags bg-white/20 px-1 py-[2px] text-[14px] text-white underline decoration-white/50 underline-offset-2 transition-colors hover:bg-white/30 focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring box-decoration-clone [line-height:inherit]"
            : "inline cursor-pointer rounded-tags bg-specimen-blue px-1 py-[2px] text-[14px] text-mention inset-ring inset-ring-specimen-blue-border underline decoration-mention/40 underline-offset-2 transition-colors hover:bg-blue-100 focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring box-decoration-clone [line-height:inherit]"}
        >
          {raw}
        </button>,
      );
    }
    cursor = token.end;
  }
  if (cursor < text.length) {
    nodes.push(text.slice(cursor));
  }
  return <>{nodes}</>;
}
