import { useEffect, useId, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FolderOpen } from "lucide-react";

import { Button } from "@/components/ui/button";
import { DialogClose, DialogFooter } from "@/components/ui/dialog";
import { Field, FieldLabel } from "@/components/ui/field";
import { Textarea } from "@/components/ui/textarea";
import { useCliTools, type CliId } from "@/lib/cli";
import { usePendingAction } from "./dialogs";

interface WorkbenchSettings {
  mcp: string;
  loginCommand: string;
}

export function MemberWorkbench({ memberId, cli, onSaved }: { memberId: string; cli: CliId; onSaved: () => void }) {
  const editorId = useId();
  const tool = useCliTools().find((entry) => entry.command === cli);
  const [settings, setSettings] = useState<WorkbenchSettings | null>(null);
  const [config, setConfig] = useState("");
  const [error, setError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const { busy, run } = usePendingAction();

  useEffect(() => {
    let current = true;
    setError("");
    setSettings(null);
    void invoke<WorkbenchSettings>("get_member_workbench", { memberId, cli }).then((value) => {
      if (current) { setSettings(value); setConfig(value.mcp); }
    }).catch((cause) => { if (current) setError(String(cause)); });
    return () => { current = false; };
  }, [memberId, cli, attempt]);

  async function save() {
    try {
      await invoke("save_member_mcp", { memberId, cli, config });
      onSaved();
    } catch (cause) { setError(String(cause)); }
  }

  return (
    <form className="grid min-w-0 gap-4" onSubmit={(event) => { event.preventDefault(); if (settings) void run(save); }}>
      <div className="flex flex-wrap items-center justify-between gap-3 text-body-sm">
        <strong className="font-medium">{tool?.name ?? cli}</strong>
        <Button type="button" variant="outline" size="sm" onClick={() => {
          void invoke("open_member_skills", { memberId, cli }).catch((cause) => setError(String(cause)));
        }}><FolderOpen aria-hidden="true" />打开 Skill 目录</Button>
      </div>
      {settings ? <>
        <Field>
          <FieldLabel htmlFor={editorId}>MCP 配置{tool && `（${tool.mcpFormat}）`}</FieldLabel>
          <Textarea id={editorId} className="min-h-40 px-3 py-2 font-mono text-body-sm leading-relaxed" spellCheck={false} autoCapitalize="off"
            value={config} onChange={(event) => { setConfig(event.target.value); setError(""); }} />
        </Field>
        <details className="min-w-0 text-body-sm">
          <summary className="cursor-pointer">工作台登录命令</summary>
          <pre className="mt-2 select-all rounded-nav bg-secondary p-3 whitespace-pre-wrap wrap-anywhere">{settings.loginCommand}</pre>
        </details>
      </> : !error && <p role="status" className="text-body-sm text-muted-foreground">读取中</p>}
      {error && <p role="alert" className="text-body-sm wrap-anywhere text-destructive">{error}</p>}
      <DialogFooter>
        <DialogClose asChild><Button type="button" variant="cancel" size="sm">取消</Button></DialogClose>
        {!settings && error ? <Button type="button" size="sm" onClick={() => setAttempt((n) => n + 1)}>重试</Button>
          : <Button type="submit" size="sm" disabled={busy || !settings || config === settings.mcp}>保存</Button>}
      </DialogFooter>
    </form>
  );
}
