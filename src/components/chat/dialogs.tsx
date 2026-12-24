import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";
import { FolderOpen, X } from "lucide-react";
import { open } from "@tauri-apps/plugin-dialog";

import { SearchInput } from "@/components/search-input";
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogClose, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Empty, EmptyDescription } from "@/components/ui/empty";
import { Field, FieldGroup, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import {
  agentsInOrder,
  groupWorktreeLabel,
  type AgentCatalog,
  type AgentId,
  type Group,
  type MemberRole,
  type Project,
  type ProjectWorktreesReport,
  type WorktreeConfig,
} from "@/lib/chat";
import { listProjectWorktrees } from "@/lib/workspace";
import { cn } from "@/lib/utils";
import { MemberIdentity } from "./identity";

export function usePendingAction() {
  const lock = useRef(false);
  const [busy, setBusy] = useState(false);
  async function run(action: () => Promise<unknown>) {
    if (lock.current) return;
    lock.current = true;
    setBusy(true);
    try { await action(); } finally { lock.current = false; setBusy(false); }
  }
  return { busy, run };
}

export function useDialogState<T extends { type: string }>() {
  const [dialog, setDialog] = useState<(T & { open: boolean }) | null>(null);

  function showDialog(next: T) {
    setDialog({ ...next, open: true });
  }

  // Keep the target and form mounted until Radix finishes the exit animation.
  function closeDialog(type?: T["type"]) {
    setDialog((current) => current === dialog && current?.open && (type === undefined || current.type === type)
      ? { ...current, open: false }
      : current);
  }

  return { dialog, showDialog, closeDialog };
}

interface DialogProps {
  open: boolean;
  title: string;
  onDismiss: () => void;
  onCloseAutoFocus: (event: Event) => void;
  children: ReactNode;
}

export function FormDialog({ open, title, onDismiss, onCloseAutoFocus, children }: DialogProps) {
  return (
    <Dialog open={open} onOpenChange={(next) => { if (!next) onDismiss(); }}>
      <DialogContent inert={!open} aria-describedby={undefined} onCloseAutoFocus={onCloseAutoFocus}>
        <DialogHeader><DialogTitle className="text-heading-sm">{title}</DialogTitle></DialogHeader>
        {children}
      </DialogContent>
    </Dialog>
  );
}

export function DeleteDialog({ open, title, children, onConfirm, onDismiss, onCloseAutoFocus }: DialogProps & {
  onConfirm: () => Promise<void>;
}) {
  const { busy, run } = usePendingAction();
  return (
    <AlertDialog open={open} onOpenChange={(next) => { if (!next) onDismiss(); }}>
      <AlertDialogContent inert={!open} onCloseAutoFocus={onCloseAutoFocus} onBackdropClick={onDismiss}>
        <DialogHeader><AlertDialogTitle className="text-heading-sm">{title}</AlertDialogTitle></DialogHeader>
        <AlertDialogDescription className="wrap-anywhere">{children}</AlertDialogDescription>
        <Button type="button" variant="ghost" size="icon-sm" className="absolute right-3 top-4" aria-label="关闭" onClick={onDismiss}>
          <X aria-hidden="true" />
        </Button>
        <DialogFooter>
          <AlertDialogCancel size="sm">取消</AlertDialogCancel>
          <AlertDialogAction size="sm" variant="destructive" disabled={busy} onClick={(event) => { event.preventDefault(); void run(onConfirm); }}>删除</AlertDialogAction>
        </DialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

export type ProjectFields = Pick<Project, "name" | "path">;

export function ProjectForm({ project, onSave }: {
  project?: Project;
  onSave: (fields: ProjectFields) => Promise<void>;
}) {
  const formId = useId();
  const [path, setPath] = useState(project?.path ?? "");
  const { busy, run } = usePendingAction();
  const [error, setError] = useState("");
  const projectName = directoryName(path);
  const canSave = projectName.length > 0;

  async function chooseDirectory() {
    try {
      const selected = await open({ directory: true, multiple: false, title: "选择项目目录" });
      if (typeof selected === "string") { setPath(selected); setError(""); }
    } catch (cause) { setError(String(cause)); }
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (canSave) void run(() => onSave({ name: projectName, path: path.trim() }));
  }

  return (
    <form className="grid min-w-0 gap-4" onSubmit={submit}>
      <Field>
        <FieldLabel htmlFor={`${formId}-path`}>项目目录</FieldLabel>
        <div className="flex min-w-0 items-center gap-2">
          <Input className="h-10 px-3 py-2 text-body-sm" id={`${formId}-path`} value={path} onChange={(event) => setPath(event.target.value)} placeholder="项目目录路径" required />
          <Button type="button" variant="outline" size="sm" onClick={() => void chooseDirectory()}><FolderOpen aria-hidden="true" />选择目录</Button>
        </div>
        {error && <p role="alert" className="text-body-sm text-destructive">{error}</p>}
      </Field>
      <DialogFooter>
        <DialogClose asChild><Button type="button" variant="cancel" size="sm">取消</Button></DialogClose>
        <Button type="submit" size="sm" disabled={busy || !canSave}>{project ? "保存" : "创建项目"}</Button>
      </DialogFooter>
    </form>
  );
}

function directoryName(path: string) {
  const value = path.trim();
  if (!value) return "";
  const normalized = value.replace(/[\\/]+$/, "");
  if (!normalized) return value.startsWith("\\") ? "\\" : "/";
  return normalized.split(/[\\/]/).at(-1) ?? "";
}

export type GroupFields = Pick<Group, "name" | "topic" | "members"> & {
  worktree?: WorktreeConfig;
};

type WorktreeSelectionMode = "keep" | "main" | "create" | "existing";

export function AddGroupMembersForm({ group, agents, onAdd, onOpenMembers }: {
  group: Group;
  agents: AgentCatalog;
  onAdd: (members: AgentId[]) => Promise<void>;
  onOpenMembers: () => void;
}) {
  const formId = useId();
  const { busy, run } = usePendingAction();
  const [query, setQuery] = useState("");
  const [members, setMembers] = useState<AgentId[]>([]);
  const available = agentsInOrder(agents).filter(([id, agent]) => id !== "assistant" && agent.enabled !== false && !group.members.includes(id));
  const search = query.trim().toLowerCase();
  const matches = available.filter(([, agent]) => agent.name.toLowerCase().includes(search) || agent.role.toLowerCase().includes(search));
  const selected = available.filter(([id]) => members.includes(id)).map(([id]) => id);

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (selected.length) void run(() => onAdd(selected));
  }

  return (
    <form className="grid min-w-0 gap-4" onSubmit={submit}>
      {available.length > 0 && <SearchInput label="搜索 Bot" value={query} onChange={setQuery} />}
      <FieldGroup className="max-h-[min(20rem,calc(100dvh-18rem))] gap-1 overflow-y-auto p-0.5" role="group" aria-label="Bot">
        {matches.map(([id, agent]) => (
          <FieldLabel key={id} htmlFor={`${formId}-${id}`} className="flex w-full cursor-pointer items-center gap-3 rounded-nav border border-transparent px-3 py-2 transition-colors hover:bg-interaction-hover/20">
            <MemberIdentity name={agent.name} role={agent.role} avatar={agent.avatar} />
            <Checkbox id={`${formId}-${id}`} checked={members.includes(id)} disabled={busy} className="ml-auto"
              onCheckedChange={(checked) => setMembers((previous) =>
                checked === true ? [...previous, id] : previous.filter((member) => member !== id),
              )} />
          </FieldLabel>
        ))}
        {!matches.length && (
          <Empty className="gap-3" role="status">
            <EmptyDescription>{available.length ? "未找到 Bot" : "暂无可添加的 Bot"}</EmptyDescription>
            {!available.length && <Button type="button" variant="outline" size="sm" onClick={onOpenMembers}>Bot管理</Button>}
          </Empty>
        )}
      </FieldGroup>
      <DialogFooter>
        <DialogClose asChild><Button type="button" variant="cancel" size="sm">取消</Button></DialogClose>
        <Button type="submit" size="sm" disabled={busy || !selected.length}>添加</Button>
      </DialogFooter>
    </form>
  );
}

export function GroupForm({ group, projectId, agents, roles, onSave, onOpenMembers }: {
  group?: Group;
  projectId?: string | null;
  agents: AgentCatalog;
  roles: MemberRole[];
  onSave: (fields: GroupFields) => Promise<void>;
  onOpenMembers: () => void;
}) {
  const isBotChat = group?.botId != null;
  const formId = useId();
  const available = agentsInOrder(agents).filter(
    ([id, agent]) => id !== "assistant" && (agent.enabled !== false || (group != null && group.members.includes(id))),
  );
  const { busy, run } = usePendingAction();
  const [name, setName] = useState(group?.name ?? "");
  const [topic, setTopic] = useState(group?.topic ?? "");
  const [members, setMembers] = useState<AgentId[]>(() => {
    if (group) return group.members.filter((id) => id !== "assistant");
    const defaults = roles.map(({ id }) => id).filter((id) => id !== "assistant" && agents[id] && agents[id].enabled !== false);
    return [...new Set([...defaults, ...available.map(([id]) => id)])];
  });
  const hasCurrentWorktree = Boolean(group?.worktreePath);
  const currentWorktreeLabel = group ? groupWorktreeLabel(group) : null;
  const hasRunningJob = group?.jobs.some((job) => job.status === "running") ?? false;
  const [worktreeReport, setWorktreeReport] = useState<ProjectWorktreesReport | null>(null);
  const [worktreeMode, setWorktreeMode] = useState<WorktreeSelectionMode>(
    hasCurrentWorktree ? "keep" : "main",
  );
  const [worktreeBranch, setWorktreeBranch] = useState("");
  const [selectedWorktreePath, setSelectedWorktreePath] = useState("");

  useEffect(() => {
    if (!projectId) {
      setWorktreeReport(null);
      return;
    }
    let cancelled = false;
    void listProjectWorktrees(projectId)
      .then((report) => {
        if (!cancelled) setWorktreeReport(report);
      })
      .catch(() => {
        if (!cancelled) setWorktreeReport(null);
      });
    return () => { cancelled = true; };
  }, [projectId]);

  const linkedWorktrees = (worktreeReport?.worktrees ?? []).filter(
    (entry) => !entry.isMain && !entry.prunable && entry.exists,
  );
  const showWorktreeSection = !isBotChat && Boolean(worktreeReport?.isRepo || hasCurrentWorktree);
  const effectiveExistingPath = selectedWorktreePath || linkedWorktrees[0]?.path || "";
  const worktreeValid = worktreeMode !== "existing" || effectiveExistingPath.trim().length > 0;
  const canSave = (group ? name.trim().length > 0 : members.length > 0) && worktreeValid;

  function buildWorktreeConfig(): WorktreeConfig | undefined {
    if (worktreeMode === "keep") return undefined;
    if (worktreeMode === "main") return hasCurrentWorktree ? { mode: "none" } : undefined;
    if (worktreeMode === "create") {
      const branch = worktreeBranch.trim();
      return branch ? { mode: "create", branch } : { mode: "create" };
    }
    return { mode: "existing", path: effectiveExistingPath };
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!canSave) return;
    const worktree = showWorktreeSection ? buildWorktreeConfig() : undefined;
    void run(() => onSave({
      name: group ? name.trim() : "",
      topic: group ? topic.trim() : "",
      members,
      ...(worktree ? { worktree } : {}),
    }));
  }

  return (
    <form className="grid min-w-0 gap-4" onSubmit={submit}>
      {group && (
        <Field>
          <FieldLabel htmlFor={`${formId}-name`}>{isBotChat ? "会话名称" : "群组名称"}</FieldLabel>
          <Input className="h-10 px-3 py-2 text-body-sm" id={`${formId}-name`} value={name} onChange={(event) => setName(event.target.value)} placeholder={isBotChat ? "会话名称" : "群组名称"} maxLength={40} required />
        </Field>
      )}
      {group && (
        <Field>
          <FieldLabel htmlFor={`${formId}-topic`}>{isBotChat ? "会话需求" : "群组需求"}</FieldLabel>
          <Textarea className="px-3 py-2 text-body-sm" id={`${formId}-topic`} rows={3} value={topic} onChange={(event) => setTopic(event.target.value)} placeholder="需求描述" maxLength={1000} />
        </Field>
      )}
      {showWorktreeSection && (
        <Field>
          <FieldLabel htmlFor={`${formId}-worktree`}>工作目录</FieldLabel>
          <Select
            value={worktreeMode}
            disabled={busy || hasRunningJob}
            onValueChange={(value) => setWorktreeMode(value as WorktreeSelectionMode)}
          >
            <SelectTrigger id={`${formId}-worktree`} aria-label="工作目录">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {hasCurrentWorktree && (
                <SelectItem value="keep">
                  当前 · {currentWorktreeLabel ?? "Worktree"}
                </SelectItem>
              )}
              <SelectItem value="main">主目录</SelectItem>
              {worktreeReport?.isRepo && (
                <SelectItem value="create">新建 Worktree</SelectItem>
              )}
              {linkedWorktrees.length > 0 && (
                <SelectItem value="existing">已有 Worktree</SelectItem>
              )}
            </SelectContent>
          </Select>
          {worktreeMode === "create" && (
            <Input
              className="h-10 px-3 py-2 text-body-sm"
              id={`${formId}-worktree-branch`}
              value={worktreeBranch}
              disabled={busy || hasRunningJob}
              onChange={(event) => setWorktreeBranch(event.target.value)}
              placeholder="分支名（可选）"
              maxLength={120}
            />
          )}
          {worktreeMode === "existing" && linkedWorktrees.length > 0 && (
            <Select
              value={effectiveExistingPath}
              disabled={busy || hasRunningJob}
              onValueChange={setSelectedWorktreePath}
            >
              <SelectTrigger id={`${formId}-worktree-path`} aria-label="选择 Worktree">
                <SelectValue placeholder="选择 Worktree" />
              </SelectTrigger>
              <SelectContent>
                {linkedWorktrees.map((entry) => (
                  <SelectItem key={entry.path} value={entry.path}>
                    {entry.branch ?? directoryName(entry.path)} · {entry.path}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          )}
        </Field>
      )}
      {!isBotChat && (
      <FieldSet className="min-w-0">
        <FieldLegend variant="label">Bot</FieldLegend>
        <FieldGroup className="max-h-[min(20rem,calc(100dvh-24rem))] gap-1 overflow-y-auto p-0.5">
          {available.map(([id, agent]) => {
            const disabled = agent.enabled === false;
            return (
              <FieldLabel
                key={id}
                htmlFor={`${formId}-${id}`}
                className={cn(
                  "flex w-full cursor-pointer items-center gap-3 rounded-nav border border-transparent px-3 py-2 transition-colors hover:bg-interaction-hover/20",
                  disabled && "bg-muted/45 opacity-75",
                )}
              >
                <MemberIdentity name={agent.name} role={agent.role} avatar={agent.avatar} disabled={disabled} />
                {disabled && (
                  <Badge
                    variant="secondary"
                    className="shrink-0 border-border/80 bg-muted px-1.5 py-0.5 text-[12px] tracking-normal text-muted-foreground"
                  >
                    已停用
                  </Badge>
                )}
                <Checkbox id={`${formId}-${id}`} checked={members.includes(id)} disabled={busy} className="ml-auto"
                  onCheckedChange={(checked) => setMembers((previous) =>
                    checked === true ? [...previous, id] : previous.filter((member) => member !== id),
                  )} />
              </FieldLabel>
            );
          })}
          {!available.length && (
            <Empty className="flex-row justify-between p-0 md:p-0">
              <EmptyDescription>暂无 Bot</EmptyDescription>
              <Button type="button" variant="outline" size="sm" onClick={onOpenMembers}>Bot管理</Button>
            </Empty>
          )}
        </FieldGroup>
      </FieldSet>
      )}
      <DialogFooter>
        <DialogClose asChild><Button type="button" variant="cancel" size="sm">取消</Button></DialogClose>
        <Button type="submit" size="sm" disabled={busy || !canSave}>{group ? "保存" : "创建群组"}</Button>
      </DialogFooter>
    </form>
  );
}
