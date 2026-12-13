export type Alignment = "left" | "center" | "right" | null;

export interface ListItem {
  checked: boolean | null;
  blocks: Block[];
}

export type Block =
  | { kind: "heading"; level: number; text: string }
  | { kind: "code"; lang: string; code: string }
  | { kind: "hr" }
  | { kind: "blockquote"; blocks: Block[] }
  | { kind: "list"; ordered: boolean; start: number; items: ListItem[] }
  | { kind: "table"; headers: string[]; alignments: Alignment[]; rows: string[][] }
  | { kind: "paragraph"; lines: string[] };

export interface LinkTarget {
  href: string;
  path?: string;
  relativePath?: string;
}
