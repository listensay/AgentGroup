import { Fragment, useState, type ReactNode } from "react";
import { Check, Copy } from "lucide-react";

import type { AgentCatalog, AgentId } from "@/lib/chat";
import { cn } from "@/lib/utils";
import { MentionProvider } from "../mention-text";
import { parseBlocks } from "./blocks";
import { parseInline } from "./inline";
import { legacyAssignmentBlocks } from "./legacy";
import type { Alignment, Block } from "./types";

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

export interface MarkdownContentProps {
  text: string;
  members?: AgentId[];
  agents?: AgentCatalog;
  projectPath?: string;
  className?: string;
}

export function MarkdownContent({ text, members, agents, projectPath, className }: MarkdownContentProps) {
  const parsed = parseBlocks(text);
  const names = members && agents
    ? members.flatMap((id) => agents[id] ? [agents[id].name] : []).sort((left, right) => right.length - left.length)
    : [];
  const blocks = names.length ? legacyAssignmentBlocks(parsed, names) : parsed;
  if (!blocks.length) return null;
  const content = (
    <div className={cn("min-w-0 space-y-2 wrap-anywhere text-body leading-[1.7] text-chat-foreground", className)}>
      {renderBlocks(blocks, "md")}
    </div>
  );
  return (members && agents) || projectPath
    ? <MentionProvider members={members ?? []} agents={agents ?? {}} projectPath={projectPath}>{content}</MentionProvider>
    : content;
}
