import { createContext, useContext } from "react";

export type CliId = string;

export interface CliTool {
  command: CliId;
  name: string;
  mcpFormat: string;
  supportsReadOnly?: boolean;
  supportsSessionResume?: boolean;
}

export const CliTools = createContext<readonly CliTool[]>([]);

export function useCliTools() {
  return useContext(CliTools);
}

export function useCliName() {
  const tools = useCliTools();
  return (id: CliId) => tools.find((tool) => tool.command === id)?.name ?? id;
}
