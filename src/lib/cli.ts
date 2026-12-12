export const cliTools = [
  { command: "codex", name: "Codex CLI" },
  { command: "claude", name: "Claude Code CLI" },
  { command: "agy", name: "Agy CLI" },
] as const;

export type CliId = (typeof cliTools)[number]["command"];

export function cliName(id: CliId) {
  return cliTools.find((tool) => tool.command === id)?.name ?? id;
}
