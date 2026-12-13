import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ChangeEvent,
  type ClipboardEvent,
  type DragEvent,
  type KeyboardEvent,
  type RefObject,
} from "react";
import { ArrowUp, FileText, Folder, Hash, ImagePlus, Reply, X } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Command, CommandEmpty, CommandInput, CommandItem, CommandList } from "@/components/ui/command";
import { InputGroup, InputGroupButton, InputGroupTextarea } from "@/components/ui/input-group";
import { Popover, PopoverAnchor, PopoverContent } from "@/components/ui/popover";
import {
  SELF_NAME,
  fileRefRanges,
  formatFileRef,
  isFileRefStart,
  isMentionStart,
  mentionedAgentAt,
  messageExcerpt,
  type AgentCatalog,
  type AgentId,
  type Group,
  type Message,
  type PendingImage,
  type Project,
  type ProjectFileEntry,
} from "@/lib/chat";
import { searchProjectFiles } from "@/lib/workspace";
import { cn } from "@/lib/utils";
import { usePendingAction } from "./dialogs";
import { MemberIdentity } from "./identity";
import { mentionRanges, MentionText } from "./mention-text";

const draftStyles = "px-1 py-1 text-[14px] leading-7 whitespace-pre-wrap wrap-anywhere";
const IMAGE_NAME_RE = /\.(png|jpe?g|gif|webp|bmp|avif|svg)$/i;

export interface ComposerProps {
  group: Group;
  project?: Project;
  agents: AgentCatalog;
  draft: string;
  attachments: PendingImage[];
  replyQuote: Message | null;
  composerRef: RefObject<HTMLTextAreaElement | null>;
  onDraft: (value: string) => void;
  onAddImages: (files: File[]) => string | null;
  onRemoveImage: (id: string) => void;
  onClearQuote: () => void;
  onSend: () => Promise<boolean>;
  onMention: (id: AgentId, range?: { start: number; end: number }) => void;
}

function isImageFile(file: File) {
  return file.type.startsWith("image/") || IMAGE_NAME_RE.test(file.name);
}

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

export function Composer({
  group,
  project,
  agents,
  draft,
  attachments,
  replyQuote,
  composerRef,
  onDraft,
  onAddImages,
  onRemoveImage,
  onClearQuote,
  onSend,
  onMention,
}: ComposerProps) {
  const composing = useRef(false);
  const highlightRef = useRef<HTMLDivElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const { busy, run } = usePendingAction();
  const [caret, setCaret] = useState<number | null>(null);
  const [highlighted, setHighlighted] = useState("");
  const [fileMatches, setFileMatches] = useState<ProjectFileEntry[]>([]);
  const [fileLoading, setFileLoading] = useState(false);
  const [attachmentError, setAttachmentError] = useState("");
  const [dragging, setDragging] = useState(false);

  const ranges = mentionRanges(draft, group.members, agents);
  const fileRanges = fileRefRanges(draft);
  const hasTokens = ranges.length > 0 || fileRanges.length > 0;
  const textStyles = hasTokens ? `${draftStyles} [word-spacing:4px]` : draftStyles;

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
    ? group.members.filter((id) => agents[id]?.name.toLowerCase().includes(mention.query))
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
  const canSend = !busy && (draft.trim().length > 0 || attachments.length > 0);

  useEffect(() => {
    if (!fileOpen || !project) {
      setFileLoading(false);
      return;
    }
    let cancelled = false;
    setFileLoading(true);
    void searchProjectFiles(project.id, fileRef.query, 30)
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
  }, [fileOpen, project, fileRef?.query]);

  useLayoutEffect(() => {
    const field = composerRef.current;
    if (!field) return;
    // Older desktop WebViews size a textarea using its row count.
    if (!CSS.supports("field-sizing", "content")) {
      field.rows = 1;
      const { paddingTop, paddingBottom, lineHeight } = getComputedStyle(field);
      const contentHeight = field.scrollHeight - parseFloat(paddingTop) - parseFloat(paddingBottom);
      field.rows = Math.max(1, Math.round(contentHeight / parseFloat(lineHeight)));
    }
    syncHighlight(field);
  }, [draft, composerRef]);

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
    if (!open) setHighlighted("");
    setCaret(collapsed && !composing.current && document.activeElement === field ? field.selectionStart : null);
  }

  function chooseMention(id: AgentId) {
    if (!mention) return;
    const existing = mentionedAgentAt(draft, mention.start, group.members, agents);
    const nameEnd = existing ? mention.start + 1 + agents[existing].name.length : mention.caret;
    onMention(id, { start: mention.start, end: Math.max(mention.caret, nameEnd) });
    setCaret(null);
  }

  function chooseFile(path: string) {
    if (!fileRef) return;
    const field = composerRef.current;
    const before = draft.slice(0, fileRef.start);
    const after = draft.slice(fileRef.caret);
    const formatted = formatFileRef(path);
    const prefix = `${before}${formatted} `;
    onDraft(prefix + after.replace(/^ /, ""));
    setCaret(null);
    requestAnimationFrame(() => {
      if (!field || field !== composerRef.current) return;
      field.focus();
      field.setSelectionRange(prefix.length, prefix.length);
    });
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

  function handleIncomingFiles(files: File[]) {
    if (!files.length) return;
    const images = files.filter(isImageFile);
    if (!images.length) {
      setAttachmentError("仅支持图片文件");
      return;
    }
    const error = onAddImages(images);
    setAttachmentError(error ?? "");
  }

  function handlePaste(event: ClipboardEvent<HTMLTextAreaElement>) {
    const clipboard = event.clipboardData;
    if (!clipboard) return;
    const files: File[] = [];
    const seen = new Set<string>();
    for (const item of Array.from(clipboard.items)) {
      if (item.kind !== "file") continue;
      const file = item.getAsFile();
      if (!file || !isImageFile(file)) continue;
      const key = `${file.name}:${file.size}:${file.lastModified}:${file.type}`;
      if (seen.has(key)) continue;
      seen.add(key);
      files.push(file);
    }
    for (const file of Array.from(clipboard.files)) {
      if (!isImageFile(file)) continue;
      const key = `${file.name}:${file.size}:${file.lastModified}:${file.type}`;
      if (seen.has(key)) continue;
      seen.add(key);
      files.push(file);
    }
    if (!files.length) return;
    const plain = clipboard.getData("text/plain").trim();
    const plainIsFilename = !plain || files.some((file) => file.name === plain);
    if (plainIsFilename) event.preventDefault();
    const error = onAddImages(files);
    setAttachmentError(error ?? "");
  }

  function handleFileChange(event: ChangeEvent<HTMLInputElement>) {
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    handleIncomingFiles(files);
    composerRef.current?.focus();
  }

  function handleDragOver(event: DragEvent<HTMLDivElement>) {
    if (!event.dataTransfer.types.includes("Files")) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "copy";
    if (!dragging) setDragging(true);
  }

  function handleDragLeave(event: DragEvent<HTMLDivElement>) {
    if (!event.currentTarget.contains(event.relatedTarget as Node | null)) {
      setDragging(false);
    }
  }

  function handleDrop(event: DragEvent<HTMLDivElement>) {
    if (!event.dataTransfer.files.length) return;
    event.preventDefault();
    setDragging(false);
    handleIncomingFiles(Array.from(event.dataTransfer.files));
    composerRef.current?.focus();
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
    if (!open && replyQuote && !draft && event.key === "Escape") {
      event.preventDefault();
      onClearQuote();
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
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      if (!event.repeat) event.currentTarget.form?.requestSubmit();
    } else if (["ArrowUp", "ArrowDown", "Home", "End", "Enter"].includes(event.key)) {
      // Keep multiline editing keys in the textarea when they do not operate the list.
      event.stopPropagation();
    }
  }

  return (
    <form className="mx-auto w-full max-w-[960px] shrink-0 px-inset pt-3 pb-5" onSubmit={(event) => {
      event.preventDefault();
      if ((!draft.trim() && !attachments.length) || composing.current) return;
      setCaret(null);
      setAttachmentError("");
      void run(onSend);
      composerRef.current?.focus();
    }}>
      <input
        ref={fileInputRef}
        type="file"
        accept="image/*"
        multiple
        className="hidden"
        tabIndex={-1}
        aria-hidden="true"
        onChange={handleFileChange}
      />
      <Popover open={open} onOpenChange={(next) => { if (!next) setCaret(null); }}>
        <PopoverAnchor asChild>
          <InputGroup
            className={cn(
              "h-auto flex-col items-stretch gap-2 rounded-cards border-input px-3 py-2.5",
              dragging && "border-primary bg-primary/[0.03]",
            )}
            onDragOver={handleDragOver}
            onDragLeave={handleDragLeave}
            onDrop={handleDrop}
          >
            {replyQuote && (
              <div className="flex min-w-0 items-center justify-between gap-2 rounded-sm border-l-2 border-primary bg-muted/70 px-2.5 py-1.5">
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5 text-[12px] font-medium text-foreground">
                    <Reply className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
                    <span className="truncate">回复 {replyQuote.authorName ?? SELF_NAME}</span>
                  </div>
                  <p className="truncate text-[12px] text-muted-foreground">{messageExcerpt(replyQuote, 140)}</p>
                </div>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  className="size-6 shrink-0"
                  aria-label="取消引用"
                  onClick={onClearQuote}
                >
                  <X className="size-3.5" aria-hidden="true" />
                </Button>
              </div>
            )}
            {attachments.length > 0 && (
              <div className="flex flex-wrap items-center gap-2 pt-0.5" role="list" aria-label="待发送图片">
                {attachments.map((image) => (
                  <div
                    key={image.id}
                    role="listitem"
                    className="group/thumb relative size-16 shrink-0 overflow-hidden rounded-sm border border-separator bg-muted"
                  >
                    <img
                      src={image.previewUrl}
                      alt={image.name}
                      title={image.name}
                      className="size-full object-cover"
                    />
                    <button
                      type="button"
                      disabled={busy}
                      aria-label={`移除图片 ${image.name}`}
                      onClick={() => { setAttachmentError(""); onRemoveImage(image.id); }}
                      className="absolute top-1 right-1 grid size-5 cursor-pointer place-items-center rounded-full bg-black/70 text-white transition-colors hover:bg-black focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-1 focus-visible:outline-ring"
                    >
                      <X className="size-3" aria-hidden="true" />
                    </button>
                  </div>
                ))}
              </div>
            )}
            {attachmentError && (
              <p role="alert" className="text-[12px] text-destructive">{attachmentError}</p>
            )}
            <div className="flex min-w-0 items-end gap-2">
              <div className="flex shrink-0 items-center gap-0.5 pb-0.5">
                <InputGroupButton
                  type="button"
                  size="icon-sm"
                  variant="ghost"
                  disabled={busy}
                  aria-label="添加图片"
                  title="添加图片"
                  className="size-8 rounded-buttons text-muted-foreground hover:text-foreground"
                  onClick={() => fileInputRef.current?.click()}
                >
                  <ImagePlus className="size-[18px]" aria-hidden="true" />
                </InputGroupButton>
                {project && (
                  <InputGroupButton
                    type="button"
                    size="icon-sm"
                    variant="ghost"
                    disabled={busy}
                    aria-label="引用项目文件"
                    title="引用项目文件"
                    className="size-8 rounded-buttons text-muted-foreground hover:text-foreground"
                    onClick={insertFileTrigger}
                  >
                    <Hash className="size-[18px]" aria-hidden="true" />
                  </InputGroupButton>
                )}
              </div>
              <Command
                label="群聊消息内容"
                shouldFilter={false}
                loop
                vimBindings={false}
                value={open ? (activeValue ?? "") : ""}
                onValueChange={setHighlighted}
                className="h-auto min-w-0 flex-1 overflow-visible rounded-none bg-transparent"
              >
                <div className="relative min-w-0">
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
                      rows={1}
                      value={draft}
                      readOnly={busy}
                      spellCheck={!hasTokens}
                      autoCorrect="on"
                      placeholder="发送消息"
                      className={`${textStyles} relative min-h-9 max-h-[min(150px,25dvh)] w-full field-sizing-content text-transparent caret-foreground forced-colors:text-foreground`}
                      aria-expanded={open}
                      {...(!open && { "aria-controls": undefined })}
                      {...(!activeValue && { "aria-activedescendant": undefined })}
                      onChange={(event) => trackCaret(event.currentTarget)}
                      onFocus={(event) => trackCaret(event.currentTarget)}
                      onSelect={(event) => trackCaret(event.currentTarget)}
                      onBlur={() => setCaret(null)}
                      onScroll={(event) => syncHighlight(event.currentTarget)}
                      onPaste={handlePaste}
                      onCompositionStart={() => { composing.current = true; setCaret(null); }}
                      onCompositionEnd={(event) => { composing.current = false; trackCaret(event.currentTarget); }}
                      onKeyDown={keyDown}
                    />
                  </CommandInput>
                </div>
                <PopoverContent
                  role="presentation"
                  align="start"
                  side="top"
                  sideOffset={8}
                  collisionPadding={8}
                  className={cn(
                    "border-input p-1",
                    fileOpen
                      ? "w-[min(420px,var(--radix-popover-trigger-width),var(--radix-popover-content-available-width))]"
                      : "w-[min(248px,var(--radix-popover-trigger-width),var(--radix-popover-content-available-width))]",
                  )}
                  onOpenAutoFocus={(event) => event.preventDefault()}
                  onCloseAutoFocus={(event) => event.preventDefault()}
                  onInteractOutside={(event) => { if (event.target === composerRef.current) event.preventDefault(); }}
                  onMouseDown={(event) => event.preventDefault()}
                >
                  {mentionOpen && (
                    <CommandList label="群组 Bot" className="max-h-[min(295px,48dvh,calc(var(--radix-popover-content-available-height)-10px))] overscroll-contain">
                      <CommandEmpty className="py-5 text-center text-[14px] text-muted-foreground">{group.members.length ? "未找到 Bot" : "暂无 Bot"}</CommandEmpty>
                      {mentionMatches.map((id) => (
                        <CommandItem key={id} value={`mention:${id.toLowerCase()}`} onSelect={() => chooseMention(id)} className="cursor-pointer gap-2.5 p-2">
                          <MemberIdentity name={agents[id].name} role={agents[id].role} avatar={agents[id].avatar} />
                        </CommandItem>
                      ))}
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
              <InputGroupButton
                type="submit"
                size="icon-sm"
                variant="default"
                aria-label="发送"
                className="size-9 shrink-0 rounded-full bg-black text-white transition-none hover:bg-black hover:text-white"
                disabled={!canSend}
              >
                <ArrowUp aria-hidden="true" />
              </InputGroupButton>
            </div>
          </InputGroup>
        </PopoverAnchor>
      </Popover>
    </form>
  );
}
