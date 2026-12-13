import { parse, type ParsedToken, type TokenType } from "sugar-high/core";
import { lang, languages } from "sugar-high/lang";

import { parseUnifiedDiff, type GitFileDiff } from "@/lib/git-changes";

const tokenColors: Partial<Record<TokenType, string>> = {
  keyword: "text-[#d12432]",
  identifier: "text-[#ac4700]",
  class: "text-[#8034c5]",
  entity: "text-[#8034c5]",
  string: "text-[#177337]",
  comment: "text-[#656d76]",
};

function renderTokens(tokens: readonly ParsedToken[], other?: readonly ParsedToken[]) {
  const content = tokens.map(({ type, value }, index) => {
    const next = tokens[index + 1]?.value;
    const callable = (type === "identifier" || type === "property") && (next === "(" || next === "<");
    const color = callable ? tokenColors.entity : tokenColors[type];
    return color ? <span key={index} className={color}>{value}</span> : value;
  });
  if (!other) return content;

  const limit = Math.min(tokens.length, other.length);
  let start = 0;
  let suffix = 0;
  while (start < limit && tokens[start].value === other[start].value) start++;
  while (suffix < limit - start && tokens.at(-suffix - 1)?.value === other.at(-suffix - 1)?.value) suffix++;
  const end = tokens.length - suffix;
  if (start === end || (start === 0 && suffix === 0)) return content;
  return <>{content.slice(0, start)}<mark>{content.slice(start, end)}</mark>{content.slice(end)}</>;
}

export function highlightDiff(diff: GitFileDiff) {
  const extension = diff.path.split("/").pop()?.split(".").pop()?.toLowerCase() ?? "";
  const language = lang(extension.replace(/^[cm]([jt]s)$/, "$1"));
  const config = languages.find(({ id }) => id === language)?.config;
  const lines = parseUnifiedDiff(diff.diff);
  const tokens = lines.map(({ kind, text }) => {
    if (!config || kind === "hunk" || text.length > 2048) return;
    const parsed = parse(text, config).lines[0]?.tokens;
    if (parsed?.map((token) => token.value).join("") === text) return parsed;
  });

  const pairs = new Map<number, number>();
  for (let index = 0; index < lines.length;) {
    if (lines[index].kind !== "del") {
      index++;
      continue;
    }
    const removed = index;
    while (lines[index]?.kind === "del") index++;
    const added = index;
    while (lines[index]?.kind === "add") index++;
    if (added - removed !== index - added) continue;
    for (let offset = 0; offset < added - removed; offset++) {
      pairs.set(removed + offset, added + offset);
      pairs.set(added + offset, removed + offset);
    }
  }

  return lines.map((line, index) => {
    const current = tokens[index];
    const pair = pairs.get(index);
    return {
      ...line,
      content: current ? renderTokens(current, pair === undefined ? undefined : tokens[pair]) : line.text,
    };
  });
}
