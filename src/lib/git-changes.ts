export type GitFileStatus = "M" | "A" | "D" | "R" | "U";

export type GitChangeScope = "round" | "all";

export interface GitChangedFile {
  path: string;
  displayPath: string;
  absolutePath: string;
  status: GitFileStatus | string;
  additions: number;
  deletions: number;
  binary: boolean;
  staged: boolean;
  unstaged: boolean;
  inRound: boolean;
  committedInRound: boolean;
  oldPath?: string | null;
}

export interface ProjectGitOverview {
  isRepo: boolean;
  branch: string | null;
  detached: boolean;
  headShort: string | null;
  ahead: number;
  behind: number;
  hasRoundTracking: boolean;
  roundFileCount: number;
  totalFileCount: number;
  files: GitChangedFile[];
  error: string | null;
}

export interface GitFileDiff {
  path: string;
  diff: string;
  binary: boolean;
  truncated: boolean;
  additions: number;
  deletions: number;
}

export interface ParsedDiffLine {
  kind: "hunk" | "add" | "del" | "context";
  text: string;
  oldLine: number | null;
  newLine: number | null;
}

export interface GitFileStatusMeta {
  code: string;
  label: string;
  toneClass: string;
}

const DEFAULT_STATUS_META: GitFileStatusMeta = {
  code: "M",
  label: "已修改",
  toneClass: "text-specimen-orange-border",
};

export const GIT_STATUS_META: Record<string, GitFileStatusMeta> = {
  M: { code: "M", label: "已修改", toneClass: "text-specimen-orange-border" },
  A: { code: "A", label: "新增", toneClass: "text-specimen-green-border" },
  D: { code: "D", label: "已删除", toneClass: "text-destructive" },
  R: { code: "R", label: "重命名", toneClass: "text-specimen-blue-border" },
  U: { code: "?", label: "未跟踪", toneClass: "text-specimen-green-border" },
};

export function gitStatusMeta(status: string): GitFileStatusMeta {
  return GIT_STATUS_META[status] ?? DEFAULT_STATUS_META;
}

export function splitGitPath(path: string): { name: string; dir: string } {
  const index = path.lastIndexOf("/");
  if (index < 0) return { name: path, dir: "" };
  return { name: path.slice(index + 1), dir: path.slice(0, index) };
}

export function filterGitFilesByScope(
  files: GitChangedFile[],
  scope: GitChangeScope,
): GitChangedFile[] {
  if (scope === "round") {
    return files.filter((file) => file.inRound);
  }
  return files;
}

export function summarizeGitFiles(files: GitChangedFile[]) {
  let additions = 0;
  let deletions = 0;
  for (const file of files) {
    additions += file.additions;
    deletions += file.deletions;
  }
  return {
    fileCount: files.length,
    additions,
    deletions,
  };
}

const HUNK_HEADER_RE = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/;

export function parseUnifiedDiff(diff: string): ParsedDiffLine[] {
  if (!diff.trim()) return [];
  const lines = diff.replace(/\r\n/g, "\n").split("\n");
  const parsed: ParsedDiffLine[] = [];
  let oldCursor = 0;
  let newCursor = 0;
  let inHunk = false;

  for (const line of lines) {
    const hunk = line.match(HUNK_HEADER_RE);
    if (hunk) {
      oldCursor = Number.parseInt(hunk[1], 10);
      newCursor = Number.parseInt(hunk[2], 10);
      inHunk = true;
      parsed.push({ kind: "hunk", text: line, oldLine: null, newLine: null });
      continue;
    }
    if (!inHunk) {
      // Skip git diff file header boilerplate (diff --git, index, ---, +++).
      continue;
    }
    if (line.startsWith("+")) {
      parsed.push({ kind: "add", text: line.slice(1), oldLine: null, newLine: newCursor });
      newCursor += 1;
      continue;
    }
    if (line.startsWith("-")) {
      parsed.push({ kind: "del", text: line.slice(1), oldLine: oldCursor, newLine: null });
      oldCursor += 1;
      continue;
    }
    if (line.startsWith("\\")) {
      parsed.push({ kind: "context", text: line, oldLine: null, newLine: null });
      continue;
    }
    const content = line.startsWith(" ") ? line.slice(1) : line;
    parsed.push({ kind: "context", text: content, oldLine: oldCursor, newLine: newCursor });
    oldCursor += 1;
    newCursor += 1;
  }

  return parsed;
}
