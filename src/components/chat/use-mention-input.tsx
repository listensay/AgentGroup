import { useEffect, useLayoutEffect, useRef, useState, type ClipboardEventHandler, type KeyboardEvent, type RefObject } from "react";
import { FileText, Folder } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Command, CommandEmpty, CommandInput, CommandItem, CommandList } from "@/components/ui/command";
import { InputGroupTextarea } from "@/components/ui/input-group";
import { PopoverContent } from "@/components/ui/popover";
import {
  fileRefRanges,
  formatFileRef,
  isFileRefStart,
  isMentionStart,
  mentionedAgentAt,
  type AgentCatalog,
  type AgentId,
  type Project,
  type ProjectFileEntry,
} from "@/lib/chat";
import { searchProjectFiles } from "@/lib/workspace";
import { cn } from "@/lib/utils";
import { MemberIdentity } from "./identity";
import { mentionRanges, MentionText } from "./mention-text";

function mentionQuery(text: string, caret: number | null) {
  if (caret === null || caret === 0) return;
  const start = text.lastIndexOf("@", caret - 1);
  if (start < 0 || !isMentionStart(text, start)) return;
  const query = text.slice(start + 1, caret).toLowerCase();
  if (/[\r\n]|\s$/.test(query)) return;
  return { start, caret, query };
}

function fileRefQuery(text: string, caret: number | null) {
  if (caret === null || caret === 0) return;
  const start = text.lastIndexOf("#", caret - 1);
  if (start < 0 || !isFileRefStart(text, start)) return;
  const wordStart = text.slice(0, start).search(/\S+$/);
  if (wordStart >= 0 && /^(?:https?:\/\/|mailto:)/i.test(text.slice(wordStart, start))) return;
  const query = text.slice(start + 1, caret);
  if (/[\r\n\s]/.test(query)) return;
  return { start, caret, query };
}

function splitFilePath(path: string) {
  const index = path.lastIndexOf("/");
  if (index < 0) return { name: path, dir: "" };
  return { name: path.slice(index + 1), dir: path.slice(0, index) };
}

export function useMentionInput({
  members, agents, draft, onDraft, composerRef, busy, isTopic, project, groupId, onPaste, onEscape,
}: {
  members: AgentId[];
  agents: AgentCatalog;
  draft: string;
  onDraft: (value: string) => void;
  composerRef: RefObject<HTMLTextAreaElement | null>;
  busy: boolean;
  isTopic?: boolean;
  project?: Project;
  groupId?: string;
  onPaste?: ClipboardEventHandler<HTMLTextAreaElement>;
  onEscape?: () => void;
}) {
  const composing = useRef(false);
  const dismissedCaret = useRef<number | null>(null);
  const highlightRef = useRef<HTMLDivElement>(null);
  const [caret, setCaret] = useState<number | null>(null);
  const [highlighted, setHighlighted] = useState("");
  const [fileMatches, setFileMatches] = useState<ProjectFileEntry[]>([]);
  const [fileLoading, setFileLoading] = useState(false);

  const ranges = mentionRanges(draft, members, agents);
  const fileRanges = isTopic ? [] : fileRefRanges(draft);
  const hasTokens = ranges.length > 0 || fileRanges.length > 0;
  const textStyles = cn(
    "text-[14px] leading-7 whitespace-pre-wrap wrap-anywhere",
    isTopic ? "px-3 py-2" : "px-1 py-1",
    hasTokens && "[word-spacing:4px]",
  );

  const mentionCandidate = mentionQuery(draft, caret);
  const fileCandidate = project ? fileRefQuery(draft, caret) : undefined;
  const triggerMode = mentionCandidate && fileCandidate
    ? (mentionCandidate.start > fileCandidate.start ? "mention" : "file")
    : mentionCandidate
      ? "mention"
      : fileCandidate
        ? "file"
        : null;
  const mention = triggerMode === "mention" ? mentionCandidate : undefined;
  const fileRef = triggerMode === "file" ? fileCandidate : undefined;

  const mentionMatches = mention
    ? members.filter((id) => agents[id]?.name.toLowerCase().includes(mention.query))
    : [];
  const mentionOpen = !!mention && (mentionMatches.length > 0 || !mention.query ||
    (isMentionStart(draft, mention.start) && !/\s/.test(mention.query)));
  const fileOpen = !!fileRef;
  const open = mentionOpen || fileOpen;

  const mentionByKey = new Map(mentionMatches.map((id) => [`mention:${id.toLowerCase()}`, id]));
  const fileByKey = new Map(fileMatches.map((entry) => [`file:${entry.path.toLowerCase()}`, entry.path]));
  const itemValues = mentionOpen
    ? [...mentionByKey.keys()]
    : fileOpen
      ? [...fileByKey.keys()]
      : [];
  const activeValue = itemValues.includes(highlighted) ? highlighted : itemValues[0];

  useEffect(() => {
    if (!fileOpen || !project) {
      setFileLoading(false);
      return;
    }
    let cancelled = false;
    setFileLoading(true);
    void searchProjectFiles(project.id, fileRef.query, 30, groupId)
      .then((results) => {
        if (!cancelled) {
          setFileMatches(results);
          setFileLoading(false);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setFileMatches([]);
          setFileLoading(false);
        }
      });
    return () => { cancelled = true; };
  }, [fileOpen, project, groupId, fileRef?.query]);

  useLayoutEffect(() => {
    const field = composerRef.current;
    if (!field) return;
    // Older desktop WebViews size a textarea using its row count.
    if (!isTopic && !CSS.supports("field-sizing", "content")) {
      field.rows = 1;
      const { paddingTop, paddingBottom, lineHeight } = getComputedStyle(field);
      const contentHeight = field.scrollHeight - parseFloat(paddingTop) - parseFloat(paddingBottom);
      field.rows = Math.max(1, Math.round(contentHeight / parseFloat(lineHeight)));
    }
    syncHighlight(field);
  }, [draft, composerRef, isTopic, hasTokens]);

  useLayoutEffect(() => {
    const field = composerRef.current;
    if (!field) return;
    const observer = new ResizeObserver(() => syncHighlight(field));
    observer.observe(field);
    return () => observer.disconnect();
  }, [composerRef]);

  function syncHighlight(field: HTMLTextAreaElement) {
    const highlight = highlightRef.current;
    if (!highlight) return;
    const scrollbar = field.offsetWidth - field.clientWidth;
    highlight.style.paddingRight = `${parseFloat(getComputedStyle(field).paddingRight) + scrollbar}px`;
    highlight.scrollTop = field.scrollTop;
    highlight.scrollLeft = field.scrollLeft;
  }

  function trackCaret(field: HTMLTextAreaElement) {
    const collapsed = field.selectionStart === field.selectionEnd;
    if (collapsed && field.selectionStart === dismissedCaret.current) return;
    dismissedCaret.current = null;
    if (!open) setHighlighted("");
    setCaret(collapsed && !composing.current && document.activeElement === field ? field.selectionStart : null);
  }

  function insertToken(start: number, end: number, token: string) {
    const field = composerRef.current;
    if (!field || busy) return;
    const after = draft.slice(end).replace(/^ /, "");
    const prefix = `${draft.slice(0, start)}${token} `;
    if (field.maxLength >= 0 && prefix.length + after.length > field.maxLength) return;
    const nextDraft = prefix + after;
    onDraft(nextDraft);
    setCaret(null);
    requestAnimationFrame(() => {
      if (field !== composerRef.current || field.value !== nextDraft) return;
      field.focus();
      field.setSelectionRange(prefix.length, prefix.length);
    });
  }

  function chooseMention(id: AgentId) {
    if (!mention || !mentionMatches.includes(id)) return;
    const existing = mentionedAgentAt(draft, mention.start, members, agents);
    const nameEnd = existing ? mention.start + 1 + agents[existing].name.length : mention.caret;
    insertToken(mention.start, Math.max(mention.caret, nameEnd), `@${agents[id].name}`);
  }

  function chooseFile(path: string) {
    if (fileRef) insertToken(fileRef.start, fileRef.caret, formatFileRef(path));
  }

  function chooseValue(value: string) {
    const normalized = value.toLowerCase();
    const mentionId = mentionByKey.get(normalized);
    if (mentionId) {
      chooseMention(mentionId);
      return;
    }
    const filePath = fileByKey.get(normalized);
    if (filePath) {
      chooseFile(filePath);
    }
  }

  function insertFileTrigger() {
    if (!project || busy) return;
    const field = composerRef.current;
    const start = field ? field.selectionStart : draft.length;
    const end = field ? field.selectionEnd : draft.length;
    const before = draft.slice(0, start);
    const after = draft.slice(end);
    const needsSpace = /[\w#]$/.test(before);
    const prefix = `${before}${needsSpace ? " " : ""}#`;
    onDraft(prefix + after);
    requestAnimationFrame(() => {
      if (!field || field !== composerRef.current) return;
      field.focus();
      field.setSelectionRange(prefix.length, prefix.length);
      setCaret(prefix.length);
    });
  }

  function keyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (composing.current || event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) {
      event.stopPropagation();
      return;
    }
    if (open && event.key === "Escape") {
      event.preventDefault();
      setCaret(null);
      return;
    }
    if (!open && onEscape && !draft && event.key === "Escape") {
      event.preventDefault();
      onEscape();
      return;
    }
    if (open && activeValue && !event.shiftKey) {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") return;
      if (event.key === "Enter" || event.key === "Tab") {
        event.preventDefault();
        if (!event.repeat) chooseValue(activeValue);
        return;
      }
    }
    if (!isTopic && event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      if (!event.repeat) event.currentTarget.form?.requestSubmit();
    } else if (["ArrowUp", "ArrowDown", "Home", "End", "Enter"].includes(event.key)) {
      // Keep multiline editing keys in the textarea when they do not operate the list.
      event.stopPropagation();
    }
  }

  const input = (
    <Command
      label={isTopic ? "群组需求" : "群聊消息内容"}
      shouldFilter={false}
      loop
      vimBindings={false}
      value={open ? (activeValue ?? "") : ""}
      onValueChange={setHighlighted}
      className="h-auto min-w-0 flex-1 overflow-visible rounded-none bg-transparent"
    >
      <div className={cn("relative min-w-0", isTopic && "rounded-buttons border border-input bg-input-surface focus-within:border-ring")}>
        <div
          ref={highlightRef}
          aria-hidden="true"
          className={`${textStyles} pointer-events-none absolute inset-0 overflow-hidden text-foreground forced-colors:hidden [&_[data-file-ref]]:-mx-0.5 [&_[data-mention]]:-mx-0.5`}
        >
          <MentionText text={draft} ranges={ranges} fileRefs={fileRanges} editing />
          <span>{"\u200b"}</span>
        </div>
        <CommandInput asChild value={mention?.query ?? fileRef?.query ?? ""} onValueChange={onDraft}>
          <InputGroupTextarea
            ref={composerRef}
            rows={isTopic ? 3 : 1}
            maxLength={isTopic ? 1000 : undefined}
            required={isTopic}
            value={draft}
            readOnly={busy}
            spellCheck={!hasTokens}
            autoCorrect="on"
            placeholder={isTopic ? "需求描述，@ 提及 Bot" : "发送消息"}
            className={cn(
              textStyles, "relative w-full text-transparent caret-foreground forced-colors:text-foreground",
              isTopic ? "resize-y" : "min-h-9 max-h-[min(150px,25dvh)] field-sizing-content",
            )}
            aria-expanded={open}
            {...(!open && { "aria-controls": undefined })}
            {...(!activeValue && { "aria-activedescendant": undefined })}
            onChange={(event) => { dismissedCaret.current = null; trackCaret(event.currentTarget); }}
            onFocus={(event) => { dismissedCaret.current = null; trackCaret(event.currentTarget); }}
            onSelect={(event) => trackCaret(event.currentTarget)}
            onBlur={() => setCaret(null)}
            onScroll={(event) => syncHighlight(event.currentTarget)}
            onPaste={onPaste}
            onCompositionStart={() => { composing.current = true; setCaret(null); }}
            onCompositionEnd={(event) => { composing.current = false; trackCaret(event.currentTarget); }}
            onKeyDown={keyDown}
          />
        </CommandInput>
      </div>
      <PopoverContent
        role="presentation"
        align="start"
        side={isTopic ? "bottom" : "top"}
        sideOffset={8}
        collisionPadding={8}
        className={cn(
          "border-input p-1",
          fileOpen
            ? "w-[min(420px,var(--radix-popover-trigger-width),var(--radix-popover-content-available-width))]"
            : "w-[min(248px,var(--radix-popover-trigger-width),var(--radix-popover-content-available-width))]",
        )}
        onOpenAutoFocus={(event) => event.preventDefault()}
        onEscapeKeyDown={() => { dismissedCaret.current = caret; }}
        onCloseAutoFocus={(event) => event.preventDefault()}
        onInteractOutside={(event) => { if (event.target === composerRef.current) event.preventDefault(); }}
        onMouseDown={(event) => event.preventDefault()}
      >
        {mentionOpen && (
          <CommandList label="群组 Bot" className="max-h-[min(295px,48dvh,calc(var(--radix-popover-content-available-height)-10px))] overscroll-contain">
            <CommandEmpty className="py-5 text-center text-[14px] text-muted-foreground">{members.length ? "未找到 Bot" : "暂无 Bot"}</CommandEmpty>
            {mentionMatches.map((id) => {
              const disabled = agents[id].enabled === false;
              return (
                <CommandItem
                  key={id}
                  value={`mention:${id.toLowerCase()}`}
                  onSelect={() => chooseMention(id)}
                  className={cn("cursor-pointer gap-2.5 p-2", disabled && "opacity-75")}
                >
                  <MemberIdentity name={agents[id].name} role={agents[id].role} avatar={agents[id].avatar} disabled={disabled} />
                  {disabled && (
                    <Badge
                      variant="secondary"
                      className="ml-auto shrink-0 border-border/80 bg-muted px-1.5 py-0.5 text-[12px] tracking-normal text-muted-foreground"
                    >
                      已停用
                    </Badge>
                  )}
                </CommandItem>
              );
            })}
          </CommandList>
        )}
        {fileOpen && (
          <CommandList label="项目文件" className="max-h-[min(320px,48dvh,calc(var(--radix-popover-content-available-height)-10px))] overscroll-contain">
            <CommandEmpty className="py-5 text-center text-[14px] text-muted-foreground">
              {fileLoading ? "加载中" : "未找到文件"}
            </CommandEmpty>
            {fileMatches.map((entry) => {
              const { name, dir } = splitFilePath(entry.path);
              return (
                <CommandItem
                  key={entry.path}
                  value={`file:${entry.path.toLowerCase()}`}
                  onSelect={() => chooseFile(entry.path)}
                  className="cursor-pointer gap-2.5 px-2.5 py-2"
                >
                  {entry.isDir
                    ? <Folder className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
                    : <FileText className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />}
                  <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                    <span className="truncate text-[14px] font-medium text-foreground">{name}</span>
                    {dir && <span className="truncate text-[12px] text-muted-foreground">{dir}</span>}
                  </span>
                </CommandItem>
              );
            })}
          </CommandList>
        )}
      </PopoverContent>
    </Command>
  );
  function close() {
    setCaret(null);
  }

  const popoverProps = { open, onOpenChange: (next: boolean) => { if (!next) close(); } };
  return { input, composing, insertFileTrigger, close, popoverProps };
}
