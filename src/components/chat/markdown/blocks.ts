import type { Alignment, Block, ListItem } from "./types";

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

export function parseBlocks(source: string): Block[] {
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
