import {
  useRef,
  useState,
  type ChangeEvent,
  type ClipboardEvent,
  type DragEvent,
  type RefObject,
} from "react";
import { ArrowUp, Eye, Hash, ImagePlus, Reply, X } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupButton } from "@/components/ui/input-group";
import { Popover, PopoverAnchor } from "@/components/ui/popover";
import {
  SELF_NAME,
  messageExcerpt,
  type AccessMode,
  type AgentCatalog,
  type Group,
  type Message,
  type PendingImage,
  type Project,
} from "@/lib/chat";
import { useCliTools } from "@/lib/cli";
import { cn } from "@/lib/utils";
import { usePendingAction } from "./dialogs";
import { useMentionInput } from "./use-mention-input";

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
  onSend: (accessMode?: AccessMode) => Promise<boolean>;
}

function isImageFile(file: File) {
  return file.type.startsWith("image/") || IMAGE_NAME_RE.test(file.name);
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
}: ComposerProps) {
  const fileInputRef = useRef<HTMLInputElement>(null);
  const { busy, run } = usePendingAction();
  const [attachmentError, setAttachmentError] = useState("");
  const [dragging, setDragging] = useState(false);
  const [readOnly, setReadOnly] = useState(false);
  const cliTools = useCliTools();
  const supportsReadOnly = group.members.some((id) => {
    const cli = agents[id]?.cli;
    return cli ? cliTools.some((tool) => tool.command === cli && tool.supportsReadOnly) : false;
  });

  const { input, composing, insertFileTrigger, close, popoverProps } = useMentionInput({
    members: group.members, agents, draft, onDraft, composerRef, busy, project, groupId: group.id,
    onPaste: handlePaste, onEscape: replyQuote ? onClearQuote : undefined,
  });
  const canSend = !busy && (draft.trim().length > 0 || attachments.length > 0);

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

  return (
    <form className="mx-auto w-full max-w-[960px] shrink-0 px-inset pt-3 pb-5" onSubmit={(event) => {
      event.preventDefault();
      if ((!draft.trim() && !attachments.length) || composing.current) return;
      close();
      setAttachmentError("");
      void run(() => onSend(readOnly && supportsReadOnly ? "read_only" : undefined));
      composerRef.current?.focus();
    }}>
      <Input
        ref={fileInputRef}
        type="file"
        accept="image/*"
        multiple
        className="hidden"
        tabIndex={-1}
        aria-hidden="true"
        onChange={handleFileChange}
      />
      <Popover {...popoverProps}>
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
              <div className="flex min-w-0 items-center justify-between gap-2 rounded-sm bg-muted/70 px-2.5 py-1.5">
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
                    <Button
                      type="button"
                      variant="ghost"
                      size="icon-sm"
                      disabled={busy}
                      aria-label={`移除图片 ${image.name}`}
                      onClick={() => { setAttachmentError(""); onRemoveImage(image.id); }}
                      className="absolute top-1 right-1 size-5 cursor-pointer rounded-full border-0 bg-black/70 text-white hover:bg-black hover:text-white focus-visible:outline-offset-1"
                    >
                      <X className="size-3" aria-hidden="true" />
                    </Button>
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
                {supportsReadOnly && (
                  <InputGroupButton
                    type="button"
                    size={readOnly ? "sm" : "icon-sm"}
                    variant="ghost"
                    disabled={busy}
                    aria-pressed={readOnly}
                    aria-label="只读模式"
                    title={readOnly ? "只读模式" : "切换为只读模式"}
                    className={cn(
                      "h-8 rounded-buttons",
                      readOnly
                        ? "gap-1 bg-secondary px-2 text-caption font-medium text-foreground hover:bg-secondary/80"
                        : "size-8 text-muted-foreground hover:text-foreground",
                    )}
                    onClick={() => setReadOnly((current) => !current)}
                  >
                    <Eye className="size-[17px]" aria-hidden="true" />
                    {readOnly && <span>只读</span>}
                  </InputGroupButton>
                )}
              </div>
              {input}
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
