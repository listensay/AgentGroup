import type { Block } from "./types";

export function legacyAssignmentBlocks(blocks: Block[], names: string[]): Block[] {
  return blocks.map((block) => {
    if (block.kind === "paragraph") {
      return {
        ...block,
        lines: block.lines.map((line) => {
          const content = line.trimStart();
          for (const name of names) {
            const prefix = `派给${name}`;
            if (content.startsWith(prefix) && /[:：]/.test(content.charAt(prefix.length))) {
              return `${line.slice(0, line.length - content.length)}@${name}${content.slice(prefix.length)}`;
            }
          }
          return line;
        }),
      };
    }
    if (block.kind === "list") {
      return {
        ...block,
        items: block.items.map((item) => ({ ...item, blocks: legacyAssignmentBlocks(item.blocks, names) })),
      };
    }
    if (block.kind === "blockquote") {
      return { ...block, blocks: legacyAssignmentBlocks(block.blocks, names) };
    }
    return block;
  });
}
