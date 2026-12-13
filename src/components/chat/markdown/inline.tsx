import type { ReactNode } from "react";

import { MentionText } from "../mention-text";
import { ExternalLink, safeLinkTarget, trimTrailingUrlPunctuation } from "./links";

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

export function parseInline(text: string, keyPrefix: string): ReactNode[] {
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
