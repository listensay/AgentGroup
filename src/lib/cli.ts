import { createContext, useCallback, useContext, useEffect, useRef, useState } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";

export type CliId = string;

export interface CliTool {
  command: CliId;
  name: string;
  supportsSessionResume?: boolean;
}

export type CliInstallStatus = "installed" | "missing" | "unknown";
export type CliReport = Record<CliId, CliInstallStatus>;
export type CliVersions = Record<CliId, string | null>;
export type CliDetectionState = CliReport | "checking" | "failed";

export interface CliEnvironmentStore {
  detection: CliDetectionState;
  versions: CliVersions;
  refresh: () => void;
}

export const CliEnvironment = createContext<CliEnvironmentStore | null>(null);

export function useCliEnvironmentContext() {
  return useContext(CliEnvironment);
}

export function useCliEnvironment(): CliEnvironmentStore {
  const [detection, setDetection] = useState<CliDetectionState>("checking");
  const [versions, setVersions] = useState<CliVersions>({});
  const requestId = useRef(0);

  const refresh = useCallback(() => {
    if (!isTauri()) return;
    const current = ++requestId.current;
    setDetection("checking");
    void invoke<CliReport>("detect_cli_environment").then(
      (report) => { if (requestId.current === current) setDetection(report); },
      () => { if (requestId.current === current) setDetection("failed"); },
    );
    void invoke<CliVersions>("detect_cli_versions").then(
      (next) => { if (requestId.current === current) setVersions(next); },
      () => { if (requestId.current === current) setVersions({}); },
    );
  }, []);

  useEffect(() => {
    refresh();
    return () => { requestId.current += 1; };
  }, [refresh]);

  return { detection, versions, refresh };
}

export const CliTools = createContext<readonly CliTool[]>([]);

export function useCliTools() {
  return useContext(CliTools);
}

export function useCliName() {
  const tools = useCliTools();
  return (id: CliId) => tools.find((tool) => tool.command === id)?.name ?? id;
}
