import { Fragment, useState, type ReactNode } from "react";
import { openPath, openUrl } from "@tauri-apps/plugin-opener";
import { Check, Copy } from "lucide-react";

import type { AgentCatalog, AgentId } from "@/lib/chat";
import { cn } from "@/lib/utils";
import { MentionProvider, MentionText } from "./mention-text";

type Alignment = "left" | "center" | "right" | null;

type Block =
  | { kind: "heading"; level: number; text: string }
  | { kind: "code"; lang: string; code: string }
  | { kind: "hr" }
  | { kind: "blockquote"; blocks: Block[] }
  | { kind: "list"; ordered: boolean; start: number; items: ListItem[] }
  | { kind: "table"; headers: string[]; alignments: Alignment[]; rows: string[][] }
  | { kind: "paragraph"; lines: string[] };

interface ListItem {
  checked: boolean | null;
  blocks: Block[];
}

const FENCE_OPEN = /^ {0,3}(`{3,}|~{3,})([^\n]*)$/;
const HEADING_RE = /^ {0,3}(#{1,6})[ \t]+(.+?)(?:[ \t]+#+)?[ \t]*$/;
const HR_RE = /^ {0,3}(?:(?:\*[ \t]*){3,}|(?:-[ \t]*){3,}|(?:_[ \t]*){3,})$/;
const BLOCKQUOTE_RE = /^ {0,3}> ?(.*)$/;
const UL_ITEM_RE = /^( *)([-*+])[ \t]+(.*)$/;
const OL_ITEM_RE = /^( *)(\d{1,9})([.)])[ \t]+(.*)$/;
const TASK_RE = /^\[([ xX])\][ \t]+(.*)$/;
const TABLE_SEP_RE = /^\|?[ \t]*:?-{3,}:?[ \t]*(?:\|[ \t]*:?-{3,}:?[ \t]*)*\|?$/;

function splitTableCells(line: string): string[] {
  const trimmed = line.trim();
  const inner = trimmed.replace(/^\|/, "").replace(/\|$/, "");
  const cells: string[] = [];
  let current = "";
  let inCode = false;
  for (let index = 0; index < inner.length; index += 1) {
    const ch = inner[index];
    if (ch === "\\" && inner[index + 1] === "|") {
      current += "|";
      index += 1;
      continue;
    }
    if (ch === "`") {
      inCode = !inCode;
      current += ch;
      continue;
    }
    if (ch === "|" && !inCode) {
      cells.push(current.trim());
      current = "";
      continue;
    }
    current += ch;
  }
  cells.push(current.trim());
  return cells;
}

function parseTableAlignments(line: string): Alignment[] | null {
  const trimmed = line.trim();
  if (!trimmed.includes("-") || !TABLE_SEP_RE.test(trimmed)) return null;
  const cells = splitTableCells(trimmed);
  if (!cells.length) return null;
  const alignments: Alignment[] = [];
  for (const cell of cells) {
    if (!/^:?-{3,}:?$/.test(cell)) return null;
    const left = cell.startsWith(":");
    const right = cell.endsWith(":");
    alignments.push(left && right ? "center" : right ? "right" : left ? "left" : null);
  }
  return alignments;
}

function isTableStart(lines: string[], index: number): boolean {
  if (index + 1 >= lines.length) return false;
  const headerLine = lines[index];
  const sepLine = lines[index + 1];
  if (!headerLine.includes("|")) return false;
  const alignments = parseTableAlignments(sepLine);
  if (!alignments) return false;
  const headers = splitTableCells(headerLine);
  return headers.length === alignments.length && headers.length > 0;
}

function matchListStart(line: string) {
  const ul = line.match(UL_ITEM_RE);
  if (ul) {
    return {
      ordered: false,
      indent: ul[1].length,
      marker: ul[2],
      start: 1,
      contentIndent: ul[1].length + ul[2].length + 1,
      text: ul[3],
    };
  }
  const ol = line.match(OL_ITEM_RE);
  if (ol) {
    return {
      ordered: true,
      indent: ol[1].length,
      marker: ol[3],
      start: Number.parseInt(ol[2], 10),
      contentIndent: ol[1].length + ol[2].length + ol[3].length + 1,
      text: ol[4],
    };
  }
  return null;
}

function isBlockStarter(lines: string[], index: number): boolean {
  const line = lines[index];
  if (!line.trim()) return true;
  if (FENCE_OPEN.test(line)) return true;
  if (HEADING_RE.test(line)) return true;
  if (HR_RE.test(line)) return true;
  if (BLOCKQUOTE_RE.test(line)) return true;
  if (matchListStart(line) !== null) return true;
  if (isTableStart(lines, index)) return true;
  return false;
}

function parseBlocks(source: string): Block[] {
  const lines = source.replace(/\r\n?/g, "\n").split("\n");
  const blocks: Block[] = [];
  let index = 0;

  while (index < lines.length) {
    const line = lines[index];

    if (!line.trim()) {
      index += 1;
      continue;
    }

    const fenceMatch = line.match(FENCE_OPEN);
    if (fenceMatch) {
      const marker = fenceMatch[1];
      const fenceChar = marker[0];
      const fenceLen = marker.length;
      const lang = fenceMatch[2].trim().split(/\s+/)[0] ?? "";
      const codeLines: string[] = [];
      index += 1;
      const closeRe = new RegExp(`^ {0,3}${fenceChar}{${fenceLen},}[ \\t]*$`);
      while (index < lines.length && !closeRe.test(lines[index])) {
        codeLines.push(lines[index]);
        index += 1;
      }
      if (index < lines.length) index += 1;
      blocks.push({ kind: "code", lang, code: codeLines.join("\n") });
      continue;
    }

    const headingMatch = line.match(HEADING_RE);
    if (headingMatch) {
      blocks.push({
        kind: "heading",
        level: headingMatch[1].length,
        text: headingMatch[2].trim(),
      });
      index += 1;
      continue;
    }

    if (HR_RE.test(line)) {
      blocks.push({ kind: "hr" });
      index += 1;
      continue;
    }

    if (BLOCKQUOTE_RE.test(line)) {
      const quoteLines: string[] = [];
      while (index < lines.length) {
        const match = lines[index].match(BLOCKQUOTE_RE);
        if (match) {
          quoteLines.push(match[1]);
          index += 1;
        } else if (lines[index].trim() && !isBlockStarter(lines, index)) {
          quoteLines.push(lines[index]);
          index += 1;
        } else {
          break;
        }
      }
      blocks.push({ kind: "blockquote", blocks: parseBlocks(quoteLines.join("\n")) });
      continue;
    }

    if (isTableStart(lines, index)) {
      const headers = splitTableCells(lines[index]);
      const alignments = parseTableAlignments(lines[index + 1]) ?? headers.map(() => null);
      index += 2;
      const rows: string[][] = [];
      while (index < lines.length) {
        const rowLine = lines[index];
        if (!rowLine.trim() || !rowLine.includes("|")) break;
        const cells = splitTableCells(rowLine);
        while (cells.length < headers.length) cells.push("");
        rows.push(cells.slice(0, headers.length));
        index += 1;
      }
      blocks.push({ kind: "table", headers, alignments, rows });
      continue;
    }

    const listStart = matchListStart(line);
    if (listStart) {
      const { ordered, indent: baseIndent, start } = listStart;
      const items: ListItem[] = [];

      while (index < lines.length) {
        const currentMatch = matchListStart(lines[index]);
        if (!currentMatch || currentMatch.ordered !== ordered || currentMatch.indent !== baseIndent) {
          break;
        }

        let firstLine = currentMatch.text;
        let checked: boolean | null = null;
        if (!ordered) {
          const taskMatch = firstLine.match(TASK_RE);
          if (taskMatch) {
            checked = taskMatch[1].toLowerCase() === "x";
            firstLine = taskMatch[2];
          }
        }

        const itemLines = [firstLine];
        const minContIndent = Math.max(currentMatch.contentIndent, baseIndent + 2);
        index += 1;

        while (index < lines.length) {
          const nextLine = lines[index];
          if (!nextLine.trim()) {
            let lookahead = index + 1;
            while (lookahead < lines.length && !lines[lookahead].trim()) lookahead += 1;
            if (lookahead >= lines.length) {
              index = lookahead;
              break;
            }
            const nextNonBlank = lines[lookahead];
            const nextIndent = nextNonBlank.match(/^ */)?.[0].length ?? 0;
            const nextSibling = matchListStart(nextNonBlank);
            if (nextSibling && nextSibling.indent === baseIndent && nextSibling.ordered === ordered) {
              index = lookahead;
              break;
            }
            if (nextIndent >= minContIndent) {
              itemLines.push("");
              index += 1;
              continue;
            }
            break;
          }

          const nextIndent = nextLine.match(/^ */)?.[0].length ?? 0;
          const nextItem = matchListStart(nextLine);
          if (nextItem && nextItem.indent <= baseIndent) break;

          if (nextIndent >= minContIndent) {
            itemLines.push(nextLine.slice(minContIndent));
            index += 1;
            continue;
          }

          if (nextIndent > baseIndent) {
            itemLines.push(nextLine.slice(baseIndent + 1));
            index += 1;
            continue;
          }

          if (!isBlockStarter(lines, index)) {
            itemLines.push(nextLine);
            index += 1;
            continue;
          }

          break;
        }

        items.push({ checked, blocks: parseBlocks(itemLines.join("\n")) });
      }

      blocks.push({ kind: "list", ordered, start, items });
      continue;
    }

    const paragraphLines: string[] = [line];
    index += 1;
    while (index < lines.length && !isBlockStarter(lines, index)) {
      paragraphLines.push(lines[index]);
      index += 1;
    }
    blocks.push({ kind: "paragraph", lines: paragraphLines });
  }

  return blocks;
}

interface LinkTarget {
  href: string;
  path?: string;
}

function safeLinkTarget(raw: string): LinkTarget | null {
  const cleaned = raw.trim().replace(/^<(.+)>$/, "$1");
  if (!cleaned || /[\u0000-\u001f\u007f]/.test(cleaned)) return null;
  try {
    const windowsPath = /^[A-Za-z]:[\\/]/.test(cleaned);
    if (windowsPath || /^\/(?!\/)/.test(cleaned)) {
      const normalized = windowsPath ? `/${cleaned.replaceAll("\\", "/")}` : cleaned;
      const encoded = normalized.split("/").map(encodeURIComponent).join("/").replace(/^\/([A-Za-z])%3A\//, "/$1:/");
      return { href: `file://${encoded}`, path: cleaned };
    }
    const parsed = new URL(cleaned);
    if (parsed.protocol === "http:" || parsed.protocol === "https:" || parsed.protocol === "mailto:") {
      return { href: parsed.href };
    }
    if (parsed.protocol === "file:" && (!parsed.hostname || parsed.hostname === "localhost")) {
      const path = decodeURIComponent(parsed.pathname).replace(/^\/([A-Za-z]:\/)/, "$1");
      if (path && !/[\u0000-\u001f\u007f]/.test(path)) return { href: parsed.href, path };
    }
  } catch {
    return null;
  }
  return null;
}

function isWordChar(ch: string | undefined): boolean {
  return Boolean(ch && /[A-Za-z0-9_]/.test(ch));
}

function findMatchingBracket(text: string, openIndex: number): number {
  let depth = 0;
  for (let index = openIndex; index < text.length; index += 1) {
    const ch = text[index];
    if (ch === "\\") {
      index += 1;
      continue;
    }
    if (ch === "`") {
      let tickLen = 1;
      while (text[index + tickLen] === "`") tickLen += 1;
      const closeTick = text.indexOf("`".repeat(tickLen), index + tickLen);
      if (closeTick !== -1) {
        index = closeTick + tickLen - 1;
        continue;
      }
    }
    if (ch === "[") depth += 1;
    else if (ch === "]") {
      depth -= 1;
      if (depth === 0) return index;
    }
  }
  return -1;
}

function findLinkDestinationEnd(text: string, openParen: number): { url: string; endIndex: number } | null {
  let index = openParen + 1;
  while (index < text.length && text[index] === " ") index += 1;
  if (index >= text.length) return null;

  if (text[index] === "<") {
    const closeAngle = text.indexOf(">", index + 1);
    if (closeAngle === -1) return null;
    const url = text.slice(index + 1, closeAngle);
    let end = closeAngle + 1;
    while (end < text.length && text[end] !== ")") end += 1;
    if (end >= text.length) return null;
    return { url, endIndex: end };
  }

  let depth = 0;
  let urlEnd = index;
  while (urlEnd < text.length) {
    const ch = text[urlEnd];
    if (ch === "\\") {
      urlEnd += 2;
      continue;
    }
    if (ch === "(") {
      depth += 1;
    } else if (ch === ")") {
      if (depth === 0) break;
      depth -= 1;
    } else if (/\s/.test(ch) && depth === 0) {
      break;
    }
    urlEnd += 1;
  }

  const url = text.slice(index, urlEnd);
  let end = urlEnd;
  while (end < text.length && text[end] !== ")") end += 1;
  if (end >= text.length || !url) return null;
  return { url, endIndex: end };
}

function trimTrailingUrlPunctuation(raw: string): string {
  let url = raw;
  while (url.length > 0) {
    const last = url[url.length - 1];
    if (/[.,;:!?'"，。；：！？】」》]/.test(last)) {
      url = url.slice(0, -1);
      continue;
    }
    if (last === ")") {
      const opens = (url.match(/\(/g) ?? []).length;
      const closes = (url.match(/\)/g) ?? []).length;
      if (closes > opens) {
        url = url.slice(0, -1);
        continue;
      }
    }
    if (last === "]") {
      const opens = (url.match(/\[/g) ?? []).length;
      const closes = (url.match(/\]/g) ?? []).length;
      if (closes > opens) {
        url = url.slice(0, -1);
        continue;
      }
    }
    break;
  }
  return url;
}

function findDelimitedClose(text: string, start: number, marker: string, checkWordBoundary: boolean): number {
  for (let index = start; index <= text.length - marker.length; index += 1) {
    if (text[index] === "\\") {
      index += 1;
      continue;
    }
    if (text[index] === "`") {
      let tickLen = 1;
      while (text[index + tickLen] === "`") tickLen += 1;
      const closeTick = text.indexOf("`".repeat(tickLen), index + tickLen);
      if (closeTick !== -1) {
        index = closeTick + tickLen - 1;
        continue;
      }
    }
    if (text.startsWith(marker, index)) {
      if (index === start) continue;
      if (/\s/.test(text[index - 1])) continue;
      if (checkWordBoundary && isWordChar(text[index + marker.length])) continue;
      return index;
    }
  }
  return -1;
}

function ExternalLink({ href, path, children }: LinkTarget & { children: ReactNode }) {
  const [error, setError] = useState(false);
  return (
    <>
      <a
        href={href}
        title={path}
        rel="noreferrer noopener"
        className="font-medium text-chat-link underline decoration-chat-link/50 underline-offset-4 transition-colors hover:decoration-chat-link focus-visible:rounded-xs focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring"
        onClick={(event) => {
          event.preventDefault();
          setError(false);
          if (path !== undefined) {
            void openPath(path).catch(() => setError(true));
            return;
          }
          void openUrl(href).catch(() => {
            window.open(href, "_blank", "noopener,noreferrer");
          });
        }}
      >
        {children}
      </a>
      {error && <span role="alert" className="ml-2 text-destructive">无法打开文件</span>}
    </>
  );
}

function parseInline(text: string, keyPrefix: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  let buffer = "";
  let index = 0;
  let tokenKey = 0;

  const flushBuffer = () => {
    if (buffer) {
      nodes.push(<MentionText key={`${keyPrefix}-text-${tokenKey++}`} text={buffer} />);
      buffer = "";
    }
  };

  while (index < text.length) {
    const ch = text[index];

    if (ch === "\\" && index + 1 < text.length && /[\\`*_{}[\]()#+\-.!~|<>]/.test(text[index + 1])) {
      buffer += text[index + 1];
      index += 2;
      continue;
    }

    if (ch === "`") {
      let tickLen = 1;
      while (text[index + tickLen] === "`") tickLen += 1;
      const fence = "`".repeat(tickLen);
      const closeIndex = text.indexOf(fence, index + tickLen);
      if (closeIndex !== -1) {
        flushBuffer();
        let code = text.slice(index + tickLen, closeIndex);
        if (code.length >= 2 && code.startsWith(" ") && code.endsWith(" ") && code.trim().length > 0) {
          code = code.slice(1, -1);
        }
        nodes.push(
          <code
            key={`${keyPrefix}-c-${tokenKey++}`}
            className="rounded-sm border border-separator/80 bg-chat-code-bg px-1.5 py-0.5 font-mono text-[0.875em] text-chat-foreground"
          >
            {code}
          </code>,
        );
        index = closeIndex + tickLen;
        continue;
      }
    }

    if (ch === "[") {
      const closeBracket = findMatchingBracket(text, index);
      if (closeBracket !== -1 && text[closeBracket + 1] === "(") {
        const dest = findLinkDestinationEnd(text, closeBracket + 1);
        if (dest) {
          const target = safeLinkTarget(dest.url);
          if (target) {
            flushBuffer();
            const label = text.slice(index + 1, closeBracket);
            const key = `${keyPrefix}-a-${tokenKey++}`;
            nodes.push(
              <ExternalLink key={key} {...target}>
                {parseInline(label, key)}
              </ExternalLink>,
            );
            index = dest.endIndex + 1;
            continue;
          }
        }
      }
    }

    if (ch === "<") {
      const closeAngle = text.indexOf(">", index + 1);
      if (closeAngle !== -1) {
        const candidate = text.slice(index + 1, closeAngle);
        if (!/\s/.test(candidate)) {
          const target = safeLinkTarget(candidate);
          if (target) {
            flushBuffer();
            nodes.push(
              <ExternalLink key={`${keyPrefix}-auto-${tokenKey++}`} {...target}>
                {candidate}
              </ExternalLink>,
            );
            index = closeAngle + 1;
            continue;
          }
        }
      }
    }

    if ((ch === "h" || ch === "H") && (text.startsWith("https://", index) || text.startsWith("http://", index))) {
      const rest = text.slice(index);
      const match = rest.match(/^https?:\/\/[^\s<>]+/);
      if (match) {
        const trimmedUrl = trimTrailingUrlPunctuation(match[0]);
        const target = safeLinkTarget(trimmedUrl);
        if (target) {
          flushBuffer();
          nodes.push(
            <ExternalLink key={`${keyPrefix}-url-${tokenKey++}`} {...target}>
              {trimmedUrl}
            </ExternalLink>,
          );
          index += trimmedUrl.length;
          continue;
        }
      }
    }

    if (text.startsWith("***", index) || text.startsWith("___", index)) {
      const marker = text.slice(index, index + 3);
      const isUnderscore = marker[0] === "_";
      if (!isUnderscore || !isWordChar(text[index - 1])) {
        if (!/\s/.test(text[index + 3] ?? "")) {
          const closeIndex = findDelimitedClose(text, index + 3, marker, isUnderscore);
          if (closeIndex !== -1) {
            flushBuffer();
            const key = `${keyPrefix}-bi-${tokenKey++}`;
            nodes.push(
              <strong key={key} className="font-semibold">
                <em className="italic">{parseInline(text.slice(index + 3, closeIndex), key)}</em>
              </strong>,
            );
            index = closeIndex + 3;
            continue;
          }
        }
      }
    }

    if (text.startsWith("**", index) || text.startsWith("__", index)) {
      const marker = text.slice(index, index + 2);
      const isUnderscore = marker[0] === "_";
      if (!isUnderscore || !isWordChar(text[index - 1])) {
        if (!/\s/.test(text[index + 2] ?? "")) {
          const closeIndex = findDelimitedClose(text, index + 2, marker, isUnderscore);
          if (closeIndex !== -1) {
            flushBuffer();
            const key = `${keyPrefix}-b-${tokenKey++}`;
            nodes.push(
              <strong key={key} className="font-semibold">
                {parseInline(text.slice(index + 2, closeIndex), key)}
              </strong>,
            );
            index = closeIndex + 2;
            continue;
          }
        }
      }
    }

    if (text.startsWith("~~", index) && !/\s/.test(text[index + 2] ?? "")) {
      const closeIndex = findDelimitedClose(text, index + 2, "~~", false);
      if (closeIndex !== -1) {
        flushBuffer();
        const key = `${keyPrefix}-s-${tokenKey++}`;
        nodes.push(
          <del key={key} className="text-chat-muted line-through">
            {parseInline(text.slice(index + 2, closeIndex), key)}
          </del>,
        );
        index = closeIndex + 2;
        continue;
      }
    }

    if ((ch === "*" || ch === "_") && text[index + 1] !== ch) {
      const isUnderscore = ch === "_";
      if (!isUnderscore || !isWordChar(text[index - 1])) {
        if (!/\s/.test(text[index + 1] ?? "")) {
          const closeIndex = findDelimitedClose(text, index + 1, ch, isUnderscore);
          if (closeIndex !== -1) {
            flushBuffer();
            const key = `${keyPrefix}-i-${tokenKey++}`;
            nodes.push(
              <em key={key} className="italic">
                {parseInline(text.slice(index + 1, closeIndex), key)}
              </em>,
            );
            index = closeIndex + 1;
            continue;
          }
        }
      }
    }

    buffer += ch;
    index += 1;
  }

  flushBuffer();
  return nodes;
}

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);

  const handleCopy = () => {
    void navigator.clipboard?.writeText(code).then(() => {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    }).catch(() => undefined);
  };

  return (
    <div className="my-2.5 overflow-hidden rounded-nav border border-separator bg-chat-code-bg first:mt-0 last:mb-0">
      <div className="flex items-center justify-between gap-2 border-b border-separator/80 px-3 py-1.5 text-caption text-chat-muted">
        <span className="font-mono font-medium">{lang || "代码"}</span>
        <button
          type="button"
          onClick={handleCopy}
          aria-label="复制代码"
          className="inline-flex cursor-pointer items-center gap-1 rounded-xs px-1.5 py-0.5 text-caption text-chat-muted transition-colors hover:bg-interaction-hover hover:text-chat-foreground focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring"
        >
          {copied ? <Check className="size-3.5" aria-hidden="true" /> : <Copy className="size-3.5" aria-hidden="true" />}
          <span>{copied ? "已复制" : "复制"}</span>
        </button>
      </div>
      <pre className="m-0 overflow-x-auto px-3.5 py-3 font-mono text-[0.875rem] leading-6 text-chat-foreground">
        <code>{code}</code>
      </pre>
    </div>
  );
}

function renderHeading(level: number, text: string, key: string): ReactNode {
  const content = parseInline(text, key);
  switch (level) {
    case 1:
      return (
        <h1 key={key} className="mt-4 mb-2 font-sans text-[1.25rem] leading-snug font-semibold tracking-normal text-chat-foreground first:mt-0">
          {content}
        </h1>
      );
    case 2:
      return (
        <h2 key={key} className="mt-3.5 mb-1.5 font-sans text-[1.125rem] leading-snug font-semibold tracking-normal text-chat-foreground first:mt-0">
          {content}
        </h2>
      );
    case 3:
      return (
        <h3 key={key} className="mt-3 mb-1.5 font-sans text-[1.0625rem] leading-snug font-semibold tracking-normal text-chat-foreground first:mt-0">
          {content}
        </h3>
      );
    default:
      return (
        <h4 key={key} className="mt-2.5 mb-1 font-sans text-body leading-snug font-semibold tracking-normal text-chat-foreground first:mt-0">
          {content}
        </h4>
      );
  }
}

function alignClass(alignment: Alignment) {
  if (alignment === "center") return "text-center";
  if (alignment === "right") return "text-right";
  return "text-left";
}

function legacyAssignmentBlocks(blocks: Block[], names: string[]): Block[] {
  return blocks.map((block) => {
    if (block.kind === "paragraph") {
      return { ...block, lines: block.lines.map((line) => {
        const content = line.trimStart();
        for (const name of names) {
          const prefix = `派给${name}`;
          if (content.startsWith(prefix) && /[:：]/.test(content.charAt(prefix.length))) {
            return `${line.slice(0, line.length - content.length)}@${name}${content.slice(prefix.length)}`;
          }
        }
        return line;
      }) };
    }
    if (block.kind === "list") {
      return { ...block, items: block.items.map((item) => ({ ...item, blocks: legacyAssignmentBlocks(item.blocks, names) })) };
    }
    if (block.kind === "blockquote") {
      return { ...block, blocks: legacyAssignmentBlocks(block.blocks, names) };
    }
    return block;
  });
}

function renderBlocks(blocks: Block[], keyPrefix: string): ReactNode[] {
  return blocks.map((block, index) => {
    const key = `${keyPrefix}-${index}`;
    switch (block.kind) {
      case "heading":
        return renderHeading(block.level, block.text, key);
      case "code":
        return <CodeBlock key={key} lang={block.lang} code={block.code} />;
      case "hr":
        return <hr key={key} className="my-3 border-0 border-t border-separator" />;
      case "blockquote":
        return (
          <blockquote key={key} className="my-2.5 space-y-2 border-l-[3px] border-primary/55 pl-3.5 text-chat-muted first:mt-0 last:mb-0">
            {renderBlocks(block.blocks, key)}
          </blockquote>
        );
      case "list": {
        const ListTag = block.ordered ? "ol" : "ul";
        return (
          <ListTag
            key={key}
            start={block.ordered && block.start !== 1 ? block.start : undefined}
            className={
              block.ordered
                ? "my-2 list-decimal space-y-1.5 pl-5 marker:text-chat-muted first:mt-0 last:mb-0"
                : "my-2 list-disc space-y-1.5 pl-5 marker:text-chat-muted first:mt-0 last:mb-0"
            }
          >
            {block.items.map((item, itemIndex) => {
              const itemKey = `${key}-i-${itemIndex}`;
              if (item.checked !== null) {
                return (
                  <li key={itemKey} className="-ml-5 flex list-none items-start gap-2">
                    <span
                      aria-hidden="true"
                      className={`mt-1 inline-flex size-4 shrink-0 items-center justify-center rounded-sm border text-[11px] leading-none ${
                        item.checked
                          ? "border-primary bg-primary text-primary-foreground"
                          : "border-separator bg-background"
                      }`}
                    >
                      {item.checked && <Check className="size-3" />}
                    </span>
                    <div className="min-w-0 flex-1 space-y-1.5">{renderBlocks(item.blocks, itemKey)}</div>
                  </li>
                );
              }
              return (
                <li key={itemKey} className="space-y-1.5 pl-0.5">
                  {renderBlocks(item.blocks, itemKey)}
                </li>
              );
            })}
          </ListTag>
        );
      }
      case "table":
        return (
          <div key={key} className="my-2.5 overflow-x-auto rounded-nav border border-separator first:mt-0 last:mb-0">
            <table className="w-full border-collapse text-[0.9375rem] leading-6">
              <thead>
                <tr className="bg-chat-code-bg/85">
                  {block.headers.map((header, cellIndex) => (
                    <th
                      key={`${key}-th-${cellIndex}`}
                      className={`border-b border-separator px-3 py-2 font-semibold text-chat-foreground ${alignClass(block.alignments[cellIndex] ?? null)}`}
                    >
                      {parseInline(header, `${key}-th-${cellIndex}`)}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {block.rows.map((row, rowIndex) => (
                  <tr key={`${key}-tr-${rowIndex}`} className="border-b border-separator/70 last:border-b-0">
                    {row.map((cell, cellIndex) => (
                      <td
                        key={`${key}-td-${rowIndex}-${cellIndex}`}
                        className={`px-3 py-2 align-top text-chat-foreground ${alignClass(block.alignments[cellIndex] ?? null)}`}
                      >
                        {parseInline(cell, `${key}-td-${rowIndex}-${cellIndex}`)}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        );
      case "paragraph":
        return (
          <p key={key} className="my-2 leading-[1.7] first:mt-0 last:mb-0">
            {block.lines.map((line, lineIndex) => (
              <Fragment key={`${key}-l-${lineIndex}`}>
                {lineIndex > 0 && <br />}
                {parseInline(line, `${key}-l-${lineIndex}`)}
              </Fragment>
            ))}
          </p>
        );
    }
  });
}

export function MarkdownContent({ text, members, agents, className }: {
  text: string;
  members?: AgentId[];
  agents?: AgentCatalog;
  className?: string;
}) {
  const parsed = parseBlocks(text);
  const names = members && agents
    ? members.flatMap((id) => agents[id] ? [agents[id].name] : []).sort((left, right) => right.length - left.length)
    : [];
  const blocks = names.length ? legacyAssignmentBlocks(parsed, names) : parsed;
  if (!blocks.length) return null;
  const content = <div className={cn("min-w-0 space-y-2 wrap-anywhere text-body leading-[1.7] text-chat-foreground", className)}>{renderBlocks(blocks, "md")}</div>;
  return members && agents ? <MentionProvider members={members} agents={agents}>{content}</MentionProvider> : content;
}
