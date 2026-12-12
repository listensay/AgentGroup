import { useLayoutEffect, useRef, useState, type KeyboardEvent, type RefObject } from "react";
import { ArrowUp } from "lucide-react";

import { Command, CommandEmpty, CommandInput, CommandItem, CommandList } from "@/components/ui/command";
import { InputGroup, InputGroupButton, InputGroupTextarea } from "@/components/ui/input-group";
import { Popover, PopoverAnchor, PopoverContent } from "@/components/ui/popover";
import { isMentionStart, mentionedAgentAt, type AgentCatalog, type AgentId, type Group } from "@/lib/chat";
import { usePendingAction } from "./dialogs";
import { MemberIdentity } from "./identity";
import { MentionText } from "./mention-text";

export interface ComposerProps {
  group: Group;
  agents: AgentCatalog;
  draft: string;
  composerRef: RefObject<HTMLTextAreaElement | null>;
  onDraft: (value: string) => void;
  onSend: () => Promise<boolean>;
  onMention: (id: AgentId, range?: { start: number; end: number }) => void;
}

function mentionQuery(text: string, caret: number | null) {
  if (caret === null || caret === 0) return;
  const start = text.lastIndexOf("@", caret - 1);
  if (start < 0 || !isMentionStart(text, start)) return;
  const query = text.slice(start + 1, caret).toLowerCase();
  if (/[\r\n]|\s$/.test(query)) return;
  return { start, caret, query };
}

export function Composer({ group, agents, draft, composerRef, onDraft, onSend, onMention }: ComposerProps) {
  const composing = useRef(false);
  const highlightRef = useRef<HTMLDivElement>(null);
  const { busy, run } = usePendingAction();
  const [caret, setCaret] = useState<number | null>(null);
  const [highlighted, setHighlighted] = useState("");
  const mention = mentionQuery(draft, caret);
  const matches = mention
    ? group.members.filter((id) => agents[id].name.toLowerCase().includes(mention.query))
    : [];
  const open = !!mention && (matches.length > 0 || !mention.query ||
    (isMentionStart(draft, mention.start) && !/\s/.test(mention.query)));
  const activeId = matches.includes(highlighted) ? highlighted : matches[0];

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

  function choose(id: AgentId) {
    if (!mention) return;
    const existing = mentionedAgentAt(draft, mention.start, group.members, agents);
    const nameEnd = existing ? mention.start + 1 + agents[existing].name.length : mention.caret;
    onMention(id, { start: mention.start, end: Math.max(mention.caret, nameEnd) });
    setCaret(null);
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
    if (open && activeId && !event.shiftKey) {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") return;
      if (event.key === "Enter" || event.key === "Tab") {
        event.preventDefault();
        if (!event.repeat) choose(activeId);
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
      if (!draft.trim() || composing.current) return;
      setCaret(null);
      void run(onSend);
      composerRef.current?.focus();
    }}>
      <Popover open={open} onOpenChange={(next) => { if (!next) setCaret(null); }}>
        <PopoverAnchor asChild>
          <InputGroup className="h-auto items-end gap-3 rounded-cards border-input px-3 py-2.5">
            <Command label="群聊消息内容" shouldFilter={false} loop vimBindings={false}
              value={open ? highlighted : ""} onValueChange={setHighlighted}
              className="h-auto min-w-0 flex-1 overflow-visible rounded-none bg-transparent">
              <div className="relative min-w-0">
                <div ref={highlightRef} aria-hidden="true"
                  className="pointer-events-none absolute inset-0 overflow-hidden px-1 py-1.5 text-sm leading-relaxed whitespace-pre-wrap wrap-anywhere text-foreground forced-colors:hidden">
                  <MentionText text={draft} members={group.members} agents={agents} editing />
                  <span>{"\u200b"}</span>
                </div>
                <CommandInput asChild value={mention?.query ?? ""} onValueChange={onDraft}>
                  <InputGroupTextarea ref={composerRef} rows={1} value={draft} readOnly={busy} spellCheck autoCorrect="on" placeholder="发送消息"
                    className="relative min-h-9 max-h-[min(150px,25dvh)] w-full field-sizing-content px-1 py-1.5 text-sm leading-relaxed text-transparent caret-foreground forced-colors:text-foreground"
                    aria-expanded={open} {...(!open && { "aria-controls": undefined })}
                    {...(!activeId && { "aria-activedescendant": undefined })}
                    onChange={(event) => trackCaret(event.currentTarget)} onFocus={(event) => trackCaret(event.currentTarget)}
                    onSelect={(event) => trackCaret(event.currentTarget)} onBlur={() => setCaret(null)}
                    onScroll={(event) => syncHighlight(event.currentTarget)}
                    onCompositionStart={() => { composing.current = true; setCaret(null); }}
                    onCompositionEnd={(event) => { composing.current = false; trackCaret(event.currentTarget); }}
                    onKeyDown={keyDown} />
                </CommandInput>
              </div>
              <PopoverContent role="presentation" align="start" side="top" sideOffset={8} collisionPadding={8}
                className="w-[min(248px,var(--radix-popover-trigger-width),var(--radix-popover-content-available-width))] border-input p-1"
                onOpenAutoFocus={(event) => event.preventDefault()} onCloseAutoFocus={(event) => event.preventDefault()}
                onInteractOutside={(event) => { if (event.target === composerRef.current) event.preventDefault(); }}
                onMouseDown={(event) => event.preventDefault()}>
                <CommandList label="群组 Bot" className="max-h-[min(295px,48dvh,calc(var(--radix-popover-content-available-height)-10px))] overscroll-contain">
                  <CommandEmpty>{group.members.length ? "未找到 Bot" : "暂无 Bot"}</CommandEmpty>
                  {matches.map((id) => (
                    <CommandItem key={id} value={id} onSelect={choose} className="cursor-pointer gap-2.5 p-2">
                      <MemberIdentity name={agents[id].name} role={agents[id].role} avatar={agents[id].avatar} />
                    </CommandItem>
                  ))}
                </CommandList>
              </PopoverContent>
            </Command>
            <InputGroupButton type="submit" size="icon-sm" variant="default" aria-label="发送"
              className="size-9 rounded-full bg-black text-white transition-none hover:bg-black hover:text-white" disabled={busy || !draft.trim()}>
              <ArrowUp aria-hidden="true" />
            </InputGroupButton>
          </InputGroup>
        </PopoverAnchor>
      </Popover>
    </form>
  );
}
