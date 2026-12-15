import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Pencil, Settings2, Trash2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { DialogClose, DialogFooter } from "@/components/ui/dialog";
import { Empty, EmptyDescription } from "@/components/ui/empty";
import { Field, FieldError, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useCliTools, type CliId } from "@/lib/cli";
import { randomAvatar } from "@/lib/avatars";
import { agentsByName, type AgentCatalog, type AgentId, type AgentProfile, type MemberRole } from "@/lib/chat";
import { cn } from "@/lib/utils";
import { DeleteDialog, FormDialog, useDialogState, usePendingAction } from "./dialogs";
import { CliIdentity, MemberIdentity } from "./identity";
import { MemberWorkbench } from "./member-workbench";
import { AvatarPicker } from "./avatar-picker";

type MemberDialog = { type: "form"; id?: AgentId } | { type: "workbench"; id: AgentId } | { type: "delete"; id: AgentId; name: string };
type CliModel = { id: string; name: string };
type CliModelReport = { models: CliModel[]; defaultModel: string | null };
const CLI_DEFAULT = "__cli_default__";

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
  const [avatar, setAvatar] = useState(() => profile?.avatar ?? randomAvatar());
  const [role, setRole] = useState(profile?.role ?? "");
  const cliTools = useCliTools();
  const [cli, setCli] = useState<CliId>(profile?.cli ?? cliTools[0]?.command ?? "");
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
  const canSave = !!name.trim() && !!role.trim() && !duplicate && cliTools.some((tool) => tool.command === cli);
  const defaultModelLabel = defaultModel ? `CLI 默认（${defaultModel}）` : "CLI 默认";

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!canSave) return;
    void run(() => onSave({
      name: name.trim(),
      avatar,
      role: role.trim(),
      cli,
      model: model || undefined,
    }));
  }

  return (
    <form className="grid min-w-0 gap-4" onSubmit={submit}>
      <AvatarPicker value={avatar} onChange={setAvatar} disabled={busy} />
      <Field data-invalid={duplicate || undefined}>
        <FieldLabel htmlFor={`${formId}-name`}>Bot名称</FieldLabel>
        <Input className="h-10 px-3 py-2 text-body-sm" id={`${formId}-name`} required maxLength={40} value={name} onChange={(event) => setName(event.target.value)}
          aria-invalid={duplicate || undefined} aria-describedby={duplicate ? `${formId}-error` : undefined} />
        {duplicate && <FieldError id={`${formId}-error`}>Bot名称已存在</FieldError>}
      </Field>
      <Field>
        <FieldLabel htmlFor={`${formId}-role`}>{preset ? "专长" : "Bot职责"}</FieldLabel>
        <Input className="h-10 px-3 py-2 text-body-sm" id={`${formId}-role`} required maxLength={60} value={role} onChange={(event) => setRole(event.target.value)} />
      </Field>
      {preset && <div className="grid gap-1 text-body-sm"><strong className="font-medium">{preset.name}职责</strong>
        <p className="leading-relaxed text-muted-foreground">{preset.boundary}</p></div>}
      <FieldSet>
        <FieldLegend id={`${formId}-cli`} variant="label">CLI</FieldLegend>
        <RadioGroup aria-labelledby={`${formId}-cli`} className="gap-2" value={cli}
          onValueChange={(value) => { setCli(value); setModel(""); }}>
          {cliTools.map(({ command, name: toolName }) => (
            <Label key={command} htmlFor={`${formId}-${command}`} className={cn(
              "cursor-pointer justify-start gap-3 rounded-nav border px-3 py-2.5 transition-colors",
              cli === command
                ? "border-primary bg-primary/10 text-primary"
                : "border-transparent hover:bg-interaction-hover",
            )}>
              <RadioGroupItem id={`${formId}-${command}`} value={command} />
              <span className="flex flex-1 items-center justify-between gap-3"><strong className="font-medium">{toolName}</strong><code className={cn("text-caption", cli !== command && "text-muted-foreground")}>{command}</code></span>
            </Label>
          ))}
        </RadioGroup>
      </FieldSet>
      <Field>
        <FieldLabel htmlFor={`${formId}-model`}>模型</FieldLabel>
        <div className="flex min-w-0 items-center gap-2" aria-busy={modelStatus === "loading"}>
          <Select
            value={model || CLI_DEFAULT}
            disabled={modelStatus !== "ready"}
            onValueChange={(value) => setModel(value === CLI_DEFAULT ? "" : value)}
          >
            <SelectTrigger id={`${formId}-model`} className="flex-1">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={CLI_DEFAULT}>
                {modelStatus === "loading" ? "读取中" : modelStatus === "failed" ? "读取失败" : defaultModelLabel}
              </SelectItem>
              {model && !models.some((option) => option.id === model) && <SelectItem value={model}>{model}</SelectItem>}
              {models.map((option) => <SelectItem key={option.id} value={option.id}>{option.name}</SelectItem>)}
            </SelectContent>
          </Select>
          {modelStatus === "failed" && <Button type="button" variant="outline" size="sm"
            onClick={() => setModelRequest((request) => request + 1)}>重试</Button>}
        </div>
      </Field>
      <DialogFooter>
        <DialogClose asChild><Button type="button" variant="cancel" size="sm">取消</Button></DialogClose>
        <Button type="submit" size="sm" disabled={busy || !canSave}>{id ? "保存" : "新增 Bot"}</Button>
      </DialogFooter>
    </form>
  );
}

interface DirectoryProps {
  agents: AgentCatalog;
  roles: MemberRole[];
  navigation: ReactNode;
  onSave: (profile: AgentProfile, id?: AgentId) => Promise<boolean>;
  onDelete: (id: AgentId) => Promise<boolean>;
}

export function MemberDirectory({ agents, roles, navigation, onSave, onDelete }: DirectoryProps) {
  const { dialog, showDialog, closeDialog } = useDialogState<MemberDialog>();
  const opener = useRef<HTMLButtonElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const sortedAgents = agentsByName(agents);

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
      <ScrollArea className="min-h-0 min-w-0" viewportProps={{ role: "region", "aria-label": "Bot列表" }}>
        <header data-tauri-drag-region="deep" className="select-none pt-5 pb-4">
          <div className="mx-auto flex max-w-[1060px] items-center gap-3 px-inset">
            {navigation}
            <Button ref={addButton} type="button" variant="link" size="sm"
              className="ml-auto text-caption text-blue-700 hover:text-blue-800 hover:no-underline"
              onClick={(event) => open({ type: "form" }, event.currentTarget)}>
              新增 Bot
            </Button>
          </div>
        </header>
        <div className="mx-auto max-w-[1060px] px-inset pb-5">
          {sortedAgents.length ? (
            <Table containerClassName="rounded-cards border border-separator"
              className="min-w-[36rem] table-fixed bg-card [&_tr]:border-separator [&_th]:px-4 [&_td]:px-4" aria-label="Bot列表">
              <TableHeader className="bg-background">
                <TableRow>
                  <TableHead scope="col" className="w-[30%]">Bot</TableHead>
                  <TableHead scope="col">CLI / 模型</TableHead>
                  <TableHead scope="col" className="w-36 text-right">操作</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {sortedAgents.map(([id, agent]) => (
                  <TableRow key={id}>
                    <TableHead scope="row" className="whitespace-normal">
                      <div className="flex items-center gap-2.5 py-2"><MemberIdentity name={agent.name} role={agent.role} avatar={agent.avatar} /></div>
                    </TableHead>
                    <TableCell><CliIdentity cli={agent.cli} model={agent.model} /></TableCell>
                    <TableCell>
                      <div className="flex items-center justify-end gap-1">
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <Button type="button" variant="ghost" size="icon-sm" aria-label={`${agent.name}的工作台`}
                              onClick={(event) => open({ type: "workbench", id }, event.currentTarget)}><Settings2 aria-hidden="true" /></Button>
                          </TooltipTrigger>
                          <TooltipContent>Bot工作台</TooltipContent>
                        </Tooltip>
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <Button type="button" variant="ghost" size="icon-sm" aria-label={`编辑 ${agent.name}`}
                              onClick={(event) => open({ type: "form", id }, event.currentTarget)}><Pencil aria-hidden="true" /></Button>
                          </TooltipTrigger>
                          <TooltipContent>编辑 Bot</TooltipContent>
                        </Tooltip>
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <Button type="button" variant="ghost" size="icon-sm" className="text-destructive hover:text-destructive"
                              aria-label={`删除 ${agent.name}`} onClick={(event) => open({ type: "delete", id, name: agent.name }, event.currentTarget)}>
                              <Trash2 aria-hidden="true" />
                            </Button>
                          </TooltipTrigger>
                          <TooltipContent>删除 Bot</TooltipContent>
                        </Tooltip>
                      </div>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          ) : <Empty role="status"><EmptyDescription>暂无 Bot</EmptyDescription></Empty>}
        </div>
      </ScrollArea>
      {dialog?.type === "form" && (
        <FormDialog open={dialog.open} title={dialog.id ? "编辑 Bot" : "新增 Bot"}
          onDismiss={() => closeDialog("form")} onCloseAutoFocus={restoreFocus}>
          <MemberForm key={dialog.id ?? "new-member"} agents={agents} id={dialog.id} preset={roles.find((role) => role.id === dialog.id)} onSave={async (profile) => {
            if (await onSave(profile, dialog.id)) closeDialog("form");
          }} />
        </FormDialog>
      )}
      {dialog?.type === "workbench" && agents[dialog.id] && (
        <FormDialog open={dialog.open} title={`${agents[dialog.id].name}的工作台`} onDismiss={() => closeDialog("workbench")} onCloseAutoFocus={restoreFocus}>
          <MemberWorkbench key={`${dialog.id}-${agents[dialog.id].cli}`} memberId={dialog.id} cli={agents[dialog.id].cli} onSaved={() => closeDialog("workbench")} />
        </FormDialog>
      )}
      {dialog?.type === "delete" && (
        <DeleteDialog open={dialog.open} title="删除 Bot" onDismiss={() => closeDialog("delete")} onCloseAutoFocus={restoreFocus} onConfirm={async () => {
          if (await onDelete(dialog.id)) closeDialog("delete");
        }}>
          从列表和所在群组中删除「{dialog.name}」？
        </DeleteDialog>
      )}
    </>
  );
}
