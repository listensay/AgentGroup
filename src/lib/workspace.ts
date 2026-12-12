import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { AgentCatalog, AgentProfile, Group, MemberRole, Message, Project, ReplyActivity, ReplyProgress } from "./chat";

interface Workspace {
  agents: AgentCatalog;
  roles: MemberRole[];
  projects: Project[];
  groups: Group[];
  selected: string | null;
  messages: Message[];
  dark: boolean;
  imported: boolean;
}

export type Change =
  | { type: "saveProject"; id?: string; name: string; path: string }
  | { type: "deleteProject" | "deleteGroup" | "deleteAgent" | "selectGroup" | "pinGroup"; id: string }
  | { type: "collapseProject"; id: string; collapsed: boolean }
  | { type: "saveGroup"; id?: string; projectId: string; name: string; topic: string; members: string[] }
  | { type: "addGroupMembers"; id: string; members: string[] }
  | { type: "saveAgent"; id?: string; profile: AgentProfile }
  | { type: "sendMessage"; groupId: string; text: string }
  | { type: "retryJob" | "dismissJob"; id: number }
  | { type: "setTheme"; dark: boolean };

const oldWorkspaceKey = "agentgroup.workspace.v1";

async function importLegacyWorkspace() {
  const raw = localStorage.getItem(oldWorkspaceKey);
  await invoke("import_workspace", { legacy: raw ? JSON.parse(raw) : null });
  if (raw) localStorage.removeItem(oldWorkspaceKey);
  return invoke<Workspace>("get_workspace");
}

export function useWorkspace() {
  const [workspace, setWorkspace] = useState<Workspace | null>(null);
  const [replyProgress, setReplyProgress] = useState<Record<number, ReplyActivity>>({});
  const [error, setError] = useState("");
  const sequence = useRef(Promise.resolve());
  const unsaved = useRef(new Map<string, { text: string }>());
  const attemptedImport = useRef(false);

  // Keep selection, draft writes, sends and backend notifications in commit order.
  const serialize = useCallback(<T,>(operation: () => Promise<T>) => {
    const result = sequence.current.then(operation);
    sequence.current = result.then(() => {}, () => {});
    return result;
  }, []);

  const publish = useCallback((data: Workspace) => {
    for (const group of data.groups) {
      const edit = unsaved.current.get(group.id);
      if (edit) group.draft = edit.text;
    }
    setReplyProgress((current) => {
      const jobs = new Set(data.groups.flatMap((group) => group.jobs.map((job) => job.id)));
      return Object.fromEntries(Object.entries(current).filter(([id]) => jobs.has(Number(id))));
    });
    setWorkspace(data);
  }, []);

  const reload = useCallback(() => serialize(async () => {
    try {
      let data = await invoke<Workspace>("get_workspace");
      if (!data.imported && !attemptedImport.current) {
        attemptedImport.current = true;
        try { data = await importLegacyWorkspace(); }
        catch (cause) { setError(`导入旧工作区失败：${String(cause)}`); }
      }
      publish(data);
    } catch (cause) { setError(`读取工作区失败：${String(cause)}`); }
  }), [serialize, publish]);
  useEffect(() => {
    let disposed = false;
    const subscription = listen("workspace-changed", () => { if (!disposed) void reload(); });
    const progressSubscription = listen<ReplyProgress>("reply-progress", (event) => {
      if (disposed) return;
      const progress = event.payload;
      setReplyProgress((current) => {
        const previous = current[progress.jobId] ?? { steps: [], response: "", output: "" };
        if (progress.kind === "append") {
          return { ...current, [progress.jobId]: { ...previous, response: `${previous.response}${progress.text}`.slice(-8000) } };
        }
        if (progress.kind === "output") {
          return { ...current, [progress.jobId]: { ...previous, response: progress.text.slice(-8000) } };
        }
        if (progress.kind === "log") {
          return { ...current, [progress.jobId]: { ...previous, output: `${previous.output}${progress.text}`.slice(-8000) } };
        }
        const steps = previous.steps.at(-1) === progress.text ? previous.steps : [...previous.steps, progress.text].slice(-4);
        return { ...current, [progress.jobId]: { ...previous, steps } };
      });
    });
    void Promise.all([subscription, progressSubscription]).then(() => { if (!disposed) void reload(); }).catch((cause) => {
      if (!disposed) setError(String(cause));
    });
    return () => {
      disposed = true;
      void subscription.then((unsubscribe) => unsubscribe(), () => {});
      void progressSubscription.then((unsubscribe) => unsubscribe(), () => {});
    };
  }, [reload]);

  function change(action: Change) {
    const sentEdit = action.type === "sendMessage" ? unsaved.current.get(action.groupId) : undefined;
    return serialize(async () => {
      try {
        const data = await invoke<Workspace>("change_workspace", { change: action });
        if (action.type === "sendMessage" && unsaved.current.get(action.groupId) === sentEdit) {
          unsaved.current.delete(action.groupId);
        }
        publish(data);
        if (action.type === "retryJob") {
          setReplyProgress((current) => {
            const next = { ...current };
            delete next[action.id];
            return next;
          });
        }
        return true;
      } catch (cause) {
        setError(String(cause));
        return false;
      }
    });
  }

  function setDraft(groupId: string, text: string) {
    const edit = { text };
    unsaved.current.set(groupId, edit);
    setWorkspace((prev) => prev && ({ ...prev, groups: prev.groups.map((group) => group.id === groupId ? { ...group, draft: text } : group) }));
    void serialize(async () => {
      if (unsaved.current.get(groupId) !== edit) return;
      try {
        await invoke("save_draft", { groupId, text });
        if (unsaved.current.get(groupId) === edit) unsaved.current.delete(groupId);
      } catch (cause) { setError(`保存草稿失败：${String(cause)}`); }
    });
  }

  return { workspace, change, setDraft, reload, replyProgress, error, clearError: () => setError("") };
}
