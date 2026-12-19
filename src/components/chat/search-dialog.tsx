import { Fragment, useEffect, useMemo, useState, type ReactNode } from "react";
import { Folder, MessageSquareText, Search, X } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Command, CommandDialog, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from "@/components/ui/command";
import { DialogClose } from "@/components/ui/dialog";
import {
  SELF_NAME,
  dayLabel,
  messageExcerpt,
  timeLabel,
  type Group,
  type Message,
  type MessageSearchHit,
  type Project,
} from "@/lib/chat";
import { cn } from "@/lib/utils";
import { searchWorkspaceMessages } from "@/lib/workspace";
import { GroupMark } from "./identity";

type SearchScope = "all" | "current";

export interface SearchDialogProps {
  open: boolean;
  projects: Project[];
  groups: Group[];
  currentGroup?: Group;
  currentMessages: Message[];
  onDismiss: () => void;
  onCloseAutoFocus: (event: Event) => void;
  onSelectGroup: (group: Group) => void;
  onSelectProject: (project: Project) => void;
  onSelectMessage: (hit: MessageSearchHit) => void;
}

function splitTerms(query: string): string[] {
  return query.trim().toLowerCase().split(/\s+/).filter(Boolean).slice(0, 6);
}

function matchesTerms(text: string, terms: string[]): boolean {
  if (!terms.length) return true;
  const lower = text.toLowerCase();
  return terms.every((term) => lower.includes(term));
}

function escapeRegExp(value: string) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function renderHighlightedSnippet(text: string, terms: string[]): ReactNode {
  const compact = text.replace(/\s+/g, " ").trim();
  const maxLength = 96;
  if (!terms.length) {
    return compact.length > maxLength ? `${compact.slice(0, maxLength).trimEnd()}…` : compact;
  }
  const lower = compact.toLowerCase();
  let firstMatch = -1;
  for (const term of terms) {
    const index = lower.indexOf(term);
    if (index >= 0 && (firstMatch < 0 || index < firstMatch)) firstMatch = index;
  }
  let snippet = compact;
  if (compact.length > maxLength) {
    const start = firstMatch > 24 ? Math.max(0, firstMatch - 24) : 0;
    const end = Math.min(compact.length, start + maxLength);
    snippet = `${start > 0 ? "…" : ""}${compact.slice(start, end).trim()}${end < compact.length ? "…" : ""}`;
  }
  const uniqueTerms = [...new Set(terms)].sort((left, right) => right.length - left.length);
  const pattern = new RegExp(`(${uniqueTerms.map(escapeRegExp).join("|")})`, "gi");
  const parts = snippet.split(pattern);
  return parts.map((part, index) => (
    index % 2 === 1
      ? <mark key={index} className="rounded-[3px] bg-specimen-blue px-0.5 text-mention inset-ring inset-ring-specimen-blue-border">{part}</mark>
      : <Fragment key={index}>{part}</Fragment>
  ));
}

function messageTimeText(at: number) {
  return `${dayLabel(at)} ${timeLabel(at)}`;
}

export function SearchDialog({
  open,
  projects,
  groups,
  currentGroup,
  currentMessages,
  onDismiss,
  onCloseAutoFocus,
  onSelectGroup,
  onSelectProject,
  onSelectMessage,
}: SearchDialogProps) {
  const [query, setQuery] = useState("");
  const [scope, setScope] = useState<SearchScope>("all");
  const [remoteHits, setRemoteHits] = useState<MessageSearchHit[]>([]);
  const [loadingRemote, setLoadingRemote] = useState(false);

  const projectNames = useMemo(
    () => new Map(projects.map((project) => [project.id, project.name])),
    [projects],
  );
  const terms = useMemo(() => splitTerms(query), [query]);
  const effectiveScope: SearchScope = currentGroup ? scope : "all";

  useEffect(() => {
    if (!open) {
      setQuery("");
      setScope("all");
      setRemoteHits([]);
      setLoadingRemote(false);
    }
  }, [open]);

  useEffect(() => {
    if (!open || effectiveScope === "current" || !terms.length) {
      setRemoteHits([]);
      setLoadingRemote(false);
      return;
    }
    let cancelled = false;
    setLoadingRemote(true);
    const timer = window.setTimeout(() => {
      void searchWorkspaceMessages(query.trim(), { groupId: currentGroup?.id, onlyGroup: false, limit: 30 })
        .then((results) => {
          if (!cancelled) {
            setRemoteHits(results);
            setLoadingRemote(false);
          }
        })
        .catch(() => {
          if (!cancelled) {
            setRemoteHits([]);
            setLoadingRemote(false);
          }
        });
    }, 120);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [open, effectiveScope, query, terms.length, currentGroup?.id]);

  const currentGroupHits = useMemo<MessageSearchHit[]>(() => {
    if (!currentGroup) return [];
    if (effectiveScope === "all" && !terms.length) return [];
    const projectName = currentGroup.projectId ? (projectNames.get(currentGroup.projectId) ?? "") : "";
    const hits: MessageSearchHit[] = [];
    for (let index = currentMessages.length - 1; index >= 0; index -= 1) {
      const message = currentMessages[index];
      const searchable = `${message.authorName ?? SELF_NAME} ${messageExcerpt(message, 4000)}`;
      if (!matchesTerms(searchable, terms)) continue;
      hits.push({
        id: message.id,
        groupId: currentGroup.id,
        groupName: currentGroup.name,
        projectId: currentGroup.projectId,
        projectName: projectName || null,
        botId: currentGroup.botId,
        botName: null,
        authorName: message.authorName,
        text: messageExcerpt(message, 4000),
        at: message.at,
      });
      if (hits.length >= 25) break;
    }
    return hits;
  }, [currentGroup, currentMessages, effectiveScope, projectNames, terms]);

  const otherGroupHits = useMemo(() => {
    if (effectiveScope === "current" || !terms.length) return [];
    const localIds = new Set(currentGroupHits.map((hit) => hit.id));
    return remoteHits.filter((hit) => !localIds.has(hit.id));
  }, [effectiveScope, terms.length, currentGroupHits, remoteHits]);

  const matchedProjects = useMemo(() => {
    if (effectiveScope === "current") return [];
    return projects.filter((project) => matchesTerms(project.name, terms));
  }, [effectiveScope, projects, terms]);

  const matchedGroups = useMemo(() => {
    if (effectiveScope === "current") return [];
    return groups.filter((group) => matchesTerms(`${group.name} ${group.projectId ? (projectNames.get(group.projectId) ?? "") : ""}`, terms));
  }, [effectiveScope, groups, projectNames, terms]);

  const hasAnyResults = currentGroupHits.length > 0
    || otherGroupHits.length > 0
    || matchedProjects.length > 0
    || matchedGroups.length > 0;

  return (
    <CommandDialog
      open={open}
      title="搜索项目、群组或消息"
      showCloseButton={false}
      onOpenChange={(next) => { if (!next) onDismiss(); }}
      onCloseAutoFocus={onCloseAutoFocus}
    >
      <Command label="搜索项目、群组或消息" shouldFilter={false} loop>
        <div className="flex min-h-14 shrink-0 items-center gap-3 border-b border-separator pr-2.5 pl-5 text-muted-foreground [&>svg]:size-[18px]">
          <Search aria-hidden="true" />
          <CommandInput
            value={query}
            onValueChange={setQuery}
            className="h-12 w-full min-w-0 bg-transparent text-body-sm text-foreground outline-none"
            aria-label="搜索项目、群组或消息"
            placeholder={effectiveScope === "current" ? `在「${currentGroup?.name ?? "当前群"}」中搜索消息` : "搜索项目、群组或消息"}
          />
          <DialogClose asChild>
            <Button type="button" variant="ghost" size="icon-sm" aria-label="关闭">
              <X aria-hidden="true" />
            </Button>
          </DialogClose>
        </div>
        {currentGroup && (
          <div className="flex shrink-0 items-center gap-1.5 border-b border-separator px-4 py-2" role="tablist" aria-label="搜索范围">
            <button
              type="button"
              role="tab"
              aria-selected={effectiveScope === "all"}
              onClick={() => setScope("all")}
              className={cn(
                "cursor-pointer rounded-sm px-2.5 py-1 font-medium transition-colors focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring",
                effectiveScope === "all"
                  ? "bg-accent text-foreground"
                  : "text-muted-foreground hover:bg-interaction-hover hover:text-foreground",
              )}
            >
              全部
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={effectiveScope === "current"}
              onClick={() => setScope("current")}
              className={cn(
                "cursor-pointer rounded-sm px-2.5 py-1 font-medium transition-colors focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring",
                effectiveScope === "current"
                  ? "bg-accent text-foreground"
                  : "text-muted-foreground hover:bg-interaction-hover hover:text-foreground",
              )}
            >
              当前群消息
            </button>
          </div>
        )}
        <CommandList label="搜索结果" className="min-h-0 max-h-[min(400px,calc(100dvh-146px))] overscroll-contain p-1.5">
          {!hasAnyResults && (
            <CommandEmpty className="py-6 text-center text-body-sm text-muted-foreground">
              {loadingRemote ? "搜索中" : "未找到结果"}
            </CommandEmpty>
          )}
          {currentGroupHits.length > 0 && (
            <CommandGroup heading="当前群消息">
              {currentGroupHits.map((hit) => (
                <CommandItem
                  key={hit.id}
                  value={`msg:${hit.id.toLowerCase()}`}
                  onSelect={() => onSelectMessage(hit)}
                  className="min-h-12 cursor-pointer items-start gap-3 px-2.5 py-2"
                >
                  <span className="mt-0.5 grid size-7 shrink-0 place-items-center rounded-sm bg-muted text-muted-foreground">
                    <MessageSquareText className="size-4" aria-hidden="true" />
                  </span>
                  <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                    <span className="flex items-center justify-between gap-2 text-caption text-muted-foreground">
                      <span className="truncate font-medium text-foreground">{hit.authorName ?? SELF_NAME}</span>
                      <span className="shrink-0 tabular-nums">{messageTimeText(hit.at)}</span>
                    </span>
                    <span className="line-clamp-2 text-body-sm text-foreground">
                      {renderHighlightedSnippet(hit.text, terms)}
                    </span>
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          )}
          {otherGroupHits.length > 0 && (
            <CommandGroup heading="群聊消息">
              {otherGroupHits.map((hit) => (
                <CommandItem
                  key={hit.id}
                  value={`msg:${hit.id.toLowerCase()}`}
                  onSelect={() => onSelectMessage(hit)}
                  className="min-h-12 cursor-pointer items-start gap-3 px-2.5 py-2"
                >
                  <span className="mt-0.5 grid size-7 shrink-0 place-items-center rounded-sm bg-muted text-muted-foreground">
                    <MessageSquareText className="size-4" aria-hidden="true" />
                  </span>
                  <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                    <span className="flex items-center justify-between gap-2 text-caption text-muted-foreground">
                      <span className="truncate">
                        <strong className="font-medium text-foreground">{hit.authorName ?? SELF_NAME}</strong>
                        {" · "}
                        {hit.groupName}
                        {hit.projectName || hit.botName ? ` (${hit.projectName ?? hit.botName})` : ""}
                      </span>
                      <span className="shrink-0 tabular-nums">{messageTimeText(hit.at)}</span>
                    </span>
                    <span className="line-clamp-2 text-body-sm text-foreground">
                      {renderHighlightedSnippet(hit.text, terms)}
                    </span>
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          )}
          {matchedGroups.length > 0 && (
            <CommandGroup heading="群组">
              {matchedGroups.map((group) => (
                <CommandItem
                  className="min-h-11 cursor-pointer gap-3 px-2.5 py-2"
                  key={group.id}
                  value={`group:${group.id.toLowerCase()}`}
                  onSelect={() => onSelectGroup(group)}
                >
                  <GroupMark />
                  <span className="flex min-w-0 flex-col gap-0.5 [&>strong]:truncate [&>strong]:text-body-sm [&>strong]:font-medium">
                    <strong>{group.name}</strong>
                    <small className="truncate text-caption text-muted-foreground">{group.projectId ? projectNames.get(group.projectId) : "Bot"}</small>
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          )}
          {matchedProjects.length > 0 && (
            <CommandGroup heading="项目">
              {matchedProjects.map((project) => (
                <CommandItem
                  className="min-h-11 cursor-pointer gap-3 px-2.5 py-2"
                  key={project.id}
                  value={`project:${project.id.toLowerCase()}`}
                  onSelect={() => onSelectProject(project)}
                >
                  <span className="grid size-8 shrink-0 place-items-center"><Folder aria-hidden="true" /></span>
                  <span className="flex min-w-0 flex-col gap-0.5 [&>strong]:truncate [&>strong]:text-body-sm [&>strong]:font-medium">
                    <strong>{project.name}</strong>
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          )}
        </CommandList>
      </Command>
    </CommandDialog>
  );
}
