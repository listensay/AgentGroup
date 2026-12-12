import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Pencil, Plus, Settings2, Trash2 } from "lucide-react";

import { PageHeader } from "@/components/page-header";
import { SearchInput } from "@/components/search-input";
import { Button } from "@/components/ui/button";
import { DialogClose, DialogFooter } from "@/components/ui/dialog";
import { Empty, EmptyDescription } from "@/components/ui/empty";
import { Field, FieldError, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { cliName, cliTools, type CliId } from "@/lib/cli";
import { agentsByName, type AgentCatalog, type AgentId, type AgentProfile, type Group, type MemberRole } from "@/lib/chat";
import { DeleteDialog, FormDialog, useDialogState, usePendingAction } from "./dialogs";
import { CliIdentity, MemberIdentity } from "./identity";
import { MemberWorkbench } from "./member-workbench";

type MemberDialog = { type: "form"; id?: AgentId } | { type: "workbench"; id: AgentId } | { type: "delete"; id: AgentId; name: string };
type CliModel = { id: string; name: string };
type CliModelReport = { models: CliModel[]; defaultModel: string | null };

interface MemberFormProps {
  agents: AgentCatalog;
  id?: AgentId;
  preset?: MemberRole;
  onSave: (profile: AgentProfile) => Promise<void>;
}

function MemberForm({ agents, id, preset, onSave }: MemberFormProps) {
  const profile = id ? agents[id] : undefined;
  const { busy, run } = usePendingAction();
  const [name, setName] = useState(profile?.name ?? "");
  const [role, setRole] = useState(profile?.role ?? "");
  const [cli, setCli] = useState<CliId>(profile?.cli ?? "codex");
  const [model, setModel] = useState(profile?.model ?? "");
  const [models, setModels] = useState<CliModel[]>([]);
  const [defaultModel, setDefaultModel] = useState<string | null>(null);
  const [modelRequest, setModelRequest] = useState(0);
  const [modelStatus, setModelStatus] = useState<"loading" | "ready" | "failed">("loading");
  const formId = useId();

  useEffect(() => {
    let current = true;
    setModels([]);
    setDefaultModel(null);
    setModelStatus("loading");
    void invoke<CliModelReport>("get_cli_models", { cli, memberId: id }).then((report) => {
      if (!current) return;
      setModels(report.models);
      setDefaultModel(report.defaultModel);
      setModelStatus("ready");
    }).catch(() => {
      if (current) setModelStatus("failed");
    });
    return () => { current = false; };
  }, [cli, id, modelRequest]);
  const duplicate = Object.entries(agents).some(([otherId, agent]) =>
    otherId !== id && agent.name.toLowerCase() === name.trim().toLowerCase(),
  );
  const canSave = !!name.trim() && !!role.trim() && !duplicate;

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!canSave) return;
    void run(() => onSave({
      name: name.trim(),
      role: role.trim(),
      cli,
      model: model || undefined,
    }));
  }

  return (
    <form className="grid min-w-0 gap-4" onSubmit={submit}>
      <Field data-invalid={duplicate || undefined}>
        <FieldLabel htmlFor={`${formId}-name`}>成员名称</FieldLabel>
        <Input className="h-10 px-3 py-2 text-body-sm" id={`${formId}-name`} required maxLength={40} value={name} onChange={(event) => setName(event.target.value)}
          aria-invalid={duplicate || undefined} aria-describedby={duplicate ? `${formId}-error` : undefined} />
        {duplicate && <FieldError id={`${formId}-error`}>成员名称已存在</FieldError>}
      </Field>
      <Field>
        <FieldLabel htmlFor={`${formId}-role`}>{preset ? "专长" : "角色职责"}</FieldLabel>
        <Input className="h-10 px-3 py-2 text-body-sm" id={`${formId}-role`} required maxLength={60} value={role} onChange={(event) => setRole(event.target.value)} />
      </Field>
      {preset && <div className="grid gap-1 text-body-sm"><strong className="font-medium">{preset.name}职责</strong>
        <p className="leading-relaxed text-muted-foreground">{preset.boundary}</p></div>}
      <FieldSet>
        <FieldLegend id={`${formId}-cli`} variant="label">CLI</FieldLegend>
        <RadioGroup aria-labelledby={`${formId}-cli`} className="gap-2" value={cli}
          onValueChange={(value) => { setCli(value as CliId); setModel(""); }}>
          {cliTools.map(({ command, name: toolName }) => (
            <Label key={command} htmlFor={`${formId}-${command}`} className="cursor-pointer justify-start gap-3 rounded-nav border border-separator px-3 py-2.5 has-data-[state=checked]:border-primary has-data-[state=checked]:bg-secondary">
              <RadioGroupItem id={`${formId}-${command}`} value={command} />
              <span className="flex flex-1 items-center justify-between gap-3"><strong className="font-medium">{toolName}</strong><code className="text-caption text-muted-foreground">{command}</code></span>
            </Label>
          ))}
        </RadioGroup>
      </FieldSet>
      <Field>
        <FieldLabel htmlFor={`${formId}-model`}>模型</FieldLabel>
        <div className="flex min-w-0 items-center gap-2" aria-busy={modelStatus === "loading"}>
          <select id={`${formId}-model`} className="h-10 min-w-0 flex-1 rounded-nav border border-input bg-input-surface px-3 text-body-sm disabled:opacity-60" value={model}
            disabled={modelStatus !== "ready"}
            onChange={(event) => setModel(event.target.value)}>
            {modelStatus === "loading" && <option value="">读取中</option>}
            {modelStatus === "failed" && <option value="">读取失败</option>}
            {modelStatus === "ready" && <option value="">{defaultModel ? `CLI 默认（${defaultModel}）` : "CLI 默认"}</option>}
            {model && !models.some((option) => option.id === model) && <option value={model}>{model}</option>}
            {models.map((option) => <option key={option.id} value={option.id}>{option.name}</option>)}
          </select>
          {modelStatus === "failed" && <Button type="button" variant="outline" size="sm"
            onClick={() => setModelRequest((request) => request + 1)}>重试</Button>}
        </div>
      </Field>
      <DialogFooter>
        <DialogClose asChild><Button type="button" variant="outline" size="sm">取消</Button></DialogClose>
        <Button type="submit" size="sm" disabled={busy || !canSave}>{id ? "保存" : "新增成员"}</Button>
      </DialogFooter>
    </form>
  );
}

interface DirectoryProps {
  agents: AgentCatalog;
  roles: MemberRole[];
  groups: Group[];
  navigation: ReactNode;
  onSave: (profile: AgentProfile, id?: AgentId) => Promise<boolean>;
  onDelete: (id: AgentId) => Promise<boolean>;
}

export function MemberDirectory({ agents, roles, groups, navigation, onSave, onDelete }: DirectoryProps) {
  const [query, setQuery] = useState("");
  const { dialog, showDialog, closeDialog } = useDialogState<MemberDialog>();
  const opener = useRef<HTMLButtonElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const search = query.trim().toLowerCase();
  const matches = agentsByName(agents).filter(([, agent]) =>
    agent.name.toLowerCase().includes(search) || agent.role.toLowerCase().includes(search) ||
    cliName(agent.cli).toLowerCase().includes(search) || agent.model?.toLowerCase().includes(search),
  );

  function open(next: MemberDialog, trigger: HTMLButtonElement) {
    opener.current = trigger;
    showDialog(next);
  }

  function restoreFocus(event: Event) {
    event.preventDefault();
    const target = opener.current?.isConnected ? opener.current : addButton.current;
    target?.focus({ preventScroll: true });
  }

  return (
    <>
      <PageHeader title="AI 成员" navigation={navigation}>
        <Button ref={addButton} type="button" size="sm" className="ml-auto"
          onClick={(event) => open({ type: "form" }, event.currentTarget)}>
          <Plus aria-hidden="true" /> 新增成员
        </Button>
      </PageHeader>
      <ScrollArea className="min-h-0" viewportProps={{ role: "region", "aria-label": "成员列表" }}>
        <div className="mx-auto max-w-[1060px] px-inset py-7">
          <SearchInput className="mb-5 max-w-xs" label="搜索成员、角色、CLI 或模型" value={query} onChange={setQuery} />
          {matches.length ? (
            <Table className="min-w-[36rem] table-fixed bg-card [&_tr]:border-separator [&_th]:px-4 [&_td]:px-4" aria-label="AI 成员">
              <TableHeader className="bg-secondary">
                <TableRow>
                  <TableHead scope="col" className="w-[30%]">成员</TableHead>
                  <TableHead scope="col">CLI / 模型</TableHead>
                  <TableHead scope="col">所在群组</TableHead>
                  <TableHead scope="col" className="w-36 text-right">操作</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {matches.map(([id, agent]) => (
                  <TableRow key={id}>
                    <TableHead scope="row" className="whitespace-normal">
                      <div className="flex items-center gap-2.5 py-2"><MemberIdentity name={agent.name} role={agent.role} /></div>
                    </TableHead>
                    <TableCell><div className="grid gap-1 whitespace-normal wrap-anywhere"><CliIdentity cli={agent.cli} /><small className="text-caption text-muted-foreground">{agent.model ?? "CLI 默认"}</small></div></TableCell>
                    <TableCell className="whitespace-normal wrap-anywhere">
                      {groups.filter((group) => group.members.includes(id)).map((room) => room.name).join("、") || "暂无群组"}
                    </TableCell>
                    <TableCell>
                      <div className="flex items-center justify-end gap-1">
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <Button type="button" variant="ghost" size="icon-sm" aria-label={`${agent.name}的工作台`}
                              onClick={(event) => open({ type: "workbench", id }, event.currentTarget)}><Settings2 aria-hidden="true" /></Button>
                          </TooltipTrigger>
                          <TooltipContent>成员工作台</TooltipContent>
                        </Tooltip>
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <Button type="button" variant="ghost" size="icon-sm" aria-label={`编辑 ${agent.name}`}
                              onClick={(event) => open({ type: "form", id }, event.currentTarget)}><Pencil aria-hidden="true" /></Button>
                          </TooltipTrigger>
                          <TooltipContent>编辑成员</TooltipContent>
                        </Tooltip>
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <Button type="button" variant="ghost" size="icon-sm" className="text-destructive hover:text-destructive"
                              aria-label={`删除 ${agent.name}`} onClick={(event) => open({ type: "delete", id, name: agent.name }, event.currentTarget)}>
                              <Trash2 aria-hidden="true" />
                            </Button>
                          </TooltipTrigger>
                          <TooltipContent>删除成员</TooltipContent>
                        </Tooltip>
                      </div>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          ) : <Empty role="status"><EmptyDescription>{search ? "未找到成员" : "暂无 AI 成员"}</EmptyDescription></Empty>}
        </div>
      </ScrollArea>
      {dialog?.type === "form" && (
        <FormDialog open={dialog.open} title={dialog.id ? "编辑成员" : "新增成员"}
          onDismiss={() => closeDialog("form")} onCloseAutoFocus={restoreFocus}>
          <MemberForm key={dialog.id ?? "new-member"} agents={agents} id={dialog.id} preset={roles.find((role) => role.id === dialog.id)} onSave={async (profile) => {
            if (!await onSave(profile, dialog.id)) return;
            if (!dialog.id) setQuery("");
            closeDialog("form");
          }} />
        </FormDialog>
      )}
      {dialog?.type === "workbench" && agents[dialog.id] && (
        <FormDialog open={dialog.open} title={`${agents[dialog.id].name}的工作台`} onDismiss={() => closeDialog("workbench")} onCloseAutoFocus={restoreFocus}>
          <MemberWorkbench key={`${dialog.id}-${agents[dialog.id].cli}`} memberId={dialog.id} cli={agents[dialog.id].cli} onSaved={() => closeDialog("workbench")} />
        </FormDialog>
      )}
      {dialog?.type === "delete" && (
        <DeleteDialog open={dialog.open} title="删除成员" onDismiss={() => closeDialog("delete")} onCloseAutoFocus={restoreFocus} onConfirm={async () => {
          if (await onDelete(dialog.id)) closeDialog("delete");
        }}>
          从成员列表和所在群组中删除「{dialog.name}」？
        </DeleteDialog>
      )}
    </>
  );
}
