import {
  useEffect,
  useId,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { Ban, Check, GripVertical, Pencil, Trash2, X } from "lucide-react";

import { RefreshIcon } from "@/components/refresh-icon";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { DialogClose, DialogFooter } from "@/components/ui/dialog";
import { Empty, EmptyDescription } from "@/components/ui/empty";
import { Field, FieldError, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useCliEnvironmentContext, useCliTools, type CliId } from "@/lib/cli";
import { randomAvatar } from "@/lib/avatars";
import {
  agentsInOrder,
  normalizeTags,
  splitTagInput,
  type AgentCatalog,
  type AgentId,
  type AgentProfile,
  type MemberRole,
} from "@/lib/chat";
import { cn } from "@/lib/utils";
import { DeleteDialog, FormDialog, useDialogState, usePendingAction } from "./dialogs";
import { CliIdentity, MemberIdentity } from "./identity";
import { AvatarPicker } from "./avatar-picker";

type MemberDialog = { type: "form"; id?: AgentId } | { type: "delete"; id: AgentId; name: string };
type CliModel = { id: string; name: string };
type CliModelReport = { models: CliModel[]; defaultModel: string | null };
type DragState = {
  draggingId: AgentId;
  previewIds: AgentId[];
  initialLeft: number;
  initialTop: number;
  width: number;
  height: number;
  columnWidths: number[];
  deltaY: number;
};

const CLI_DEFAULT = "__cli_default__";
const DRAG_THRESHOLD_PX = 3;

function moveIdToIndex(ids: AgentId[], id: AgentId, targetIndex: number): AgentId[] {
  const currentIndex = ids.indexOf(id);
  if (currentIndex < 0 || targetIndex < 0 || targetIndex >= ids.length || currentIndex === targetIndex) {
    return ids;
  }
  const next = [...ids];
  const [moved] = next.splice(currentIndex, 1);
  next.splice(targetIndex, 0, moved);
  return next;
}

function sameIdOrder(left: AgentId[], right: AgentId[]) {
  return left.length === right.length && left.every((id, index) => id === right[index]);
}

function TraitBadge({
  tone,
  tag,
  onRemove,
  disabled,
}: {
  tone: "strength" | "taboo";
  tag: string;
  onRemove?: () => void;
  disabled?: boolean;
}) {
  const isStrength = tone === "strength";
  return (
    <Badge
      variant={isStrength ? "green" : "outline"}
      className={cn(
        "max-w-full gap-1 py-0.5",
        !isStrength && "border-red-200 bg-red-50 text-red-700",
        onRemove && "pr-1",
      )}
      title={`${isStrength ? "特长" : "禁忌"}：${tag}`}
    >
      {isStrength ? <Check aria-hidden="true" /> : <Ban aria-hidden="true" />}
      <span className="truncate">{tag}</span>
      {onRemove && (
        <button
          type="button"
          disabled={disabled}
          aria-label={`移除${isStrength ? "特长" : "禁忌"} ${tag}`}
          className="inline-flex size-4 shrink-0 cursor-pointer items-center justify-center rounded-full transition-colors hover:bg-black/10 disabled:pointer-events-none disabled:opacity-50"
          onClick={onRemove}
        >
          <X className="size-3" aria-hidden="true" />
        </button>
      )}
    </Badge>
  );
}

function TagField({
  id,
  label,
  placeholder,
  tone,
  tags,
  inputValue,
  disabled,
  onTagsChange,
  onInputChange,
}: {
  id: string;
  label: string;
  placeholder: string;
  tone: "strength" | "taboo";
  tags: string[];
  inputValue: string;
  disabled?: boolean;
  onTagsChange: (next: string[]) => void;
  onInputChange: (next: string) => void;
}) {
  const composingRef = useRef(false);

  function commitRaw(raw: string) {
    const incoming = splitTagInput(raw);
    if (!incoming.length) return;
    onTagsChange(normalizeTags([...tags, ...incoming]));
    onInputChange("");
  }

  function handleChange(nextValue: string) {
    if (!composingRef.current && /[,，、\n]/.test(nextValue)) {
      const parts = nextValue.split(/[,，、\n]/);
      const tail = parts.pop() ?? "";
      const incoming = normalizeTags(parts);
      if (incoming.length) {
        onTagsChange(normalizeTags([...tags, ...incoming]));
      }
      onInputChange(tail);
      return;
    }
    onInputChange(nextValue);
  }

  function handleKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (event.nativeEvent.isComposing || composingRef.current) return;
    if (event.key === "Enter" || event.key === "," || event.key === "，") {
      if (inputValue.trim()) {
        event.preventDefault();
        commitRaw(inputValue);
      } else if (event.key === "," || event.key === "，") {
        event.preventDefault();
      }
      return;
    }
    if (event.key === "Backspace" && !inputValue && tags.length > 0) {
      onTagsChange(tags.slice(0, -1));
    }
  }

  return (
    <Field>
      <FieldLabel htmlFor={id}>{label}</FieldLabel>
      <div className="flex min-w-0 items-center gap-2">
        <Input
          id={id}
          className="h-10 min-w-0 flex-1 px-3 py-2 text-body-sm"
          value={inputValue}
          disabled={disabled}
          placeholder={placeholder}
          maxLength={80}
          onCompositionStart={() => { composingRef.current = true; }}
          onCompositionEnd={(event) => {
            composingRef.current = false;
            handleChange(event.currentTarget.value);
          }}
          onChange={(event) => handleChange(event.target.value)}
          onKeyDown={handleKeyDown}
        />
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="h-10 shrink-0 px-3"
          disabled={disabled || !inputValue.trim()}
          onClick={() => commitRaw(inputValue)}
        >
          添加
        </Button>
      </div>
      {tags.length > 0 && (
        <div className="flex flex-wrap gap-1.5 pt-1" role="list" aria-label={`${label}列表`}>
          {tags.map((tag) => (
            <div key={tag} role="listitem" className="max-w-full">
              <TraitBadge
                tone={tone}
                tag={tag}
                disabled={disabled}
                onRemove={() => onTagsChange(tags.filter((item) => item !== tag))}
              />
            </div>
          ))}
        </div>
      )}
    </Field>
  );
}

interface MemberFormProps {
  agents: AgentCatalog;
  id?: AgentId;
  preset?: MemberRole;
  onSave: (profile: AgentProfile) => Promise<void>;
}

export function MemberForm({ agents, id, preset, onSave }: MemberFormProps) {
  const profile = id ? agents[id] : undefined;
  const { busy, run } = usePendingAction();
  const [name, setName] = useState(profile?.name ?? "");
  const [avatar, setAvatar] = useState(() => profile?.avatar ?? randomAvatar());
  const [role, setRole] = useState(profile?.role ?? "");
  const [strengths, setStrengths] = useState<string[]>(() => normalizeTags(profile?.strengths ?? []));
  const [taboos, setTaboos] = useState<string[]>(() => normalizeTags(profile?.taboos ?? []));
  const [strengthInput, setStrengthInput] = useState("");
  const [tabooInput, setTabooInput] = useState("");
  const cliTools = useCliTools();
  const cliEnvironment = useCliEnvironmentContext();
  const cliDetection = cliEnvironment && typeof cliEnvironment.detection === "object"
    ? cliEnvironment.detection
    : null;
  const isCliUnavailable = (command: CliId) => cliDetection != null && cliDetection[command] !== "installed";
  const [cli, setCli] = useState<CliId>(profile?.cli ?? cliTools[0]?.command ?? "");
  const [model, setModel] = useState(profile?.model ?? "");
  const [models, setModels] = useState<CliModel[]>([]);
  const [defaultModel, setDefaultModel] = useState<string | null>(null);
  const [modelRequest, setModelRequest] = useState(0);
  const [modelStatus, setModelStatus] = useState<"loading" | "ready" | "failed">("loading");
  const formId = useId();

  useEffect(() => {
    if (id || !cliDetection || cliDetection[cli] === "installed") return;
    const firstInstalled = cliTools.find((tool) => cliDetection[tool.command] === "installed");
    if (firstInstalled) {
      setCli(firstInstalled.command);
      setModel("");
    }
  }, [id, cli, cliDetection, cliTools]);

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
  const canSave = !!name.trim() && !!role.trim() && !duplicate
    && cliTools.some((tool) => tool.command === cli)
    && !isCliUnavailable(cli);
  const defaultModelLabel = defaultModel ? `CLI 默认（${defaultModel}）` : "CLI 默认";

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!canSave) return;
    const finalStrengths = normalizeTags([...strengths, ...splitTagInput(strengthInput)]);
    const finalTaboos = normalizeTags([...taboos, ...splitTagInput(tabooInput)]);
    setStrengths(finalStrengths);
    setTaboos(finalTaboos);
    setStrengthInput("");
    setTabooInput("");
    void run(() => onSave({
      name: name.trim(),
      avatar,
      role: role.trim(),
      cli,
      model: model || undefined,
      strengths: finalStrengths,
      taboos: finalTaboos,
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
      <TagField
        id={`${formId}-strengths`}
        label="特长"
        placeholder="如：写代码"
        tone="strength"
        tags={strengths}
        inputValue={strengthInput}
        disabled={busy}
        onTagsChange={setStrengths}
        onInputChange={setStrengthInput}
      />
      <TagField
        id={`${formId}-taboos`}
        label="禁忌"
        placeholder="如：生成图片、识别图片"
        tone="taboo"
        tags={taboos}
        inputValue={tabooInput}
        disabled={busy}
        onTagsChange={setTaboos}
        onInputChange={setTabooInput}
      />
      <FieldSet>
        <div className="flex items-center justify-between gap-2">
          <FieldLegend id={`${formId}-cli`} variant="label" className="mb-0">CLI</FieldLegend>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            className="size-7"
            disabled={modelStatus === "loading"}
            aria-label="刷新 CLI 与模型"
            title="刷新 CLI 与模型"
            onClick={() => {
              cliEnvironment?.refresh();
              setModelRequest((request) => request + 1);
            }}
          >
            <RefreshIcon spinning={modelStatus === "loading"} />
          </Button>
        </div>
        <RadioGroup aria-labelledby={`${formId}-cli`} className="gap-2" value={cli}
          onValueChange={(value) => { setCli(value); setModel(""); }}>
          {cliTools.map(({ command, name: toolName }) => {
            const unavailable = isCliUnavailable(command);
            const status = cliDetection?.[command];
            return (
              <Label key={command} htmlFor={`${formId}-${command}`} className={cn(
                "justify-start gap-3 rounded-nav border px-3 py-2.5 transition-colors",
                unavailable
                  ? "cursor-not-allowed border-transparent opacity-50"
                  : cli === command
                    ? "cursor-pointer border-primary bg-primary/10 text-primary"
                    : "cursor-pointer border-transparent hover:bg-interaction-hover",
              )}>
                <RadioGroupItem id={`${formId}-${command}`} value={command} disabled={unavailable} />
                <span className="flex flex-1 items-center justify-between gap-3">
                  <strong className="font-medium">{toolName}</strong>
                  <span className="text-caption tabular-nums text-muted-foreground">
                    {unavailable
                      ? (status === "missing" ? "未安装" : "不可用")
                      : (cliEnvironment?.versions[command] ?? "—")}
                  </span>
                </span>
              </Label>
            );
          })}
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
  onReorder: (ids: AgentId[]) => Promise<boolean>;
  onToggleEnabled: (id: AgentId, enabled: boolean) => Promise<boolean>;
  onDelete: (id: AgentId) => Promise<boolean>;
}

export function MemberDirectory({
  agents,
  roles,
  navigation,
  onSave,
  onReorder,
  onToggleEnabled,
  onDelete,
}: DirectoryProps) {
  const { dialog, showDialog, closeDialog } = useDialogState<MemberDialog>();
  const opener = useRef<HTMLButtonElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const rowRefs = useRef(new Map<AgentId, HTMLTableRowElement>());
  const [pendingOrder, setPendingOrder] = useState<AgentId[] | null>(null);
  const [dragState, setDragState] = useState<DragState | null>(null);
  const dragStateRef = useRef<DragState | null>(null);
  const sortedEntries = agentsInOrder(agents);
  const baseIds = sortedEntries.map(([id]) => id);
  const activeOrder = dragState?.previewIds ?? pendingOrder;
  const displayEntries = activeOrder
    ? [
        ...activeOrder
          .filter((id) => agents[id])
          .map((id) => [id, agents[id]] as [AgentId, AgentProfile]),
        ...sortedEntries.filter(([id]) => !activeOrder.includes(id)),
      ]
    : sortedEntries;
  const displayIds = displayEntries.map(([id]) => id);
  const draggedAgent = dragState ? agents[dragState.draggingId] : undefined;

  useEffect(() => {
    if (pendingOrder && sameIdOrder(pendingOrder, baseIds)) {
      setPendingOrder(null);
    }
  }, [pendingOrder, baseIds]);

  function open(next: MemberDialog, trigger: HTMLButtonElement) {
    opener.current = trigger;
    showDialog(next);
  }

  function restoreFocus(event: Event) {
    event.preventDefault();
    const target = opener.current?.isConnected ? opener.current : addButton.current;
    target?.focus({ preventScroll: true });
  }

  function commitOrder(nextIds: AgentId[]) {
    if (sameIdOrder(nextIds, displayIds)) return;
    setPendingOrder(nextIds);
    void onReorder(nextIds).then((ok) => {
      if (!ok) setPendingOrder(null);
    });
  }

  function moveByStep(id: AgentId, delta: -1 | 1) {
    const index = displayIds.indexOf(id);
    const targetIndex = index + delta;
    if (index < 0 || targetIndex < 0 || targetIndex >= displayIds.length) return;
    const nextIds = [...displayIds];
    const [moved] = nextIds.splice(index, 1);
    nextIds.splice(targetIndex, 0, moved);
    commitOrder(nextIds);
  }

  function resolveLiveTargetIndex(clientY: number, currentIds: AgentId[], draggingId: AgentId): number {
    const currentIndex = currentIds.indexOf(draggingId);
    if (currentIndex < 0) return -1;
    for (let i = 0; i < currentIndex; i += 1) {
      const rect = rowRefs.current.get(currentIds[i])?.getBoundingClientRect();
      if (rect && clientY < rect.top + rect.height / 2) {
        return i;
      }
    }
    for (let i = currentIds.length - 1; i > currentIndex; i -= 1) {
      const rect = rowRefs.current.get(currentIds[i])?.getBoundingClientRect();
      if (rect && clientY > rect.top + rect.height / 2) {
        return i;
      }
    }
    return currentIndex;
  }

  function startRowDrag(id: AgentId, event: ReactPointerEvent<HTMLButtonElement>) {
    if (event.button !== 0 || displayIds.length < 2) return;
    event.preventDefault();
    const pointerId = event.pointerId;
    const startY = event.clientY;
    const snapshotIds = [...displayIds];
    const rowElement = rowRefs.current.get(id);
    if (!rowElement) return;
    const rowRect = rowElement.getBoundingClientRect();
    const columnWidths = Array.from(rowElement.children).map((cell) => cell.getBoundingClientRect().width);
    let active = false;
    const previousUserSelect = document.body.style.userSelect;
    const previousCursor = document.body.style.cursor;

    function cleanup() {
      window.removeEventListener("pointermove", onPointerMove);
      window.removeEventListener("pointerup", onPointerUp);
      window.removeEventListener("pointercancel", onPointerCancel);
      window.removeEventListener("keydown", onKeyDown);
      document.body.style.userSelect = previousUserSelect;
      document.body.style.cursor = previousCursor;
      dragStateRef.current = null;
      setDragState(null);
    }

    function onKeyDown(keyEvent: globalThis.KeyboardEvent) {
      if (keyEvent.key === "Escape") {
        keyEvent.preventDefault();
        cleanup();
      }
    }

    function onPointerMove(moveEvent: PointerEvent) {
      if (moveEvent.pointerId !== pointerId) return;
      const deltaY = moveEvent.clientY - startY;
      if (!active) {
        if (Math.abs(deltaY) < DRAG_THRESHOLD_PX) return;
        active = true;
        document.body.style.userSelect = "none";
        document.body.style.cursor = "grabbing";
      }
      const currentIds = dragStateRef.current?.previewIds ?? snapshotIds;
      const targetIndex = resolveLiveTargetIndex(moveEvent.clientY, currentIds, id);
      const nextPreviewIds = targetIndex >= 0
        ? moveIdToIndex(currentIds, id, targetIndex)
        : currentIds;
      const nextState: DragState = {
        draggingId: id,
        previewIds: nextPreviewIds,
        initialLeft: rowRect.left,
        initialTop: rowRect.top,
        width: rowRect.width,
        height: rowRect.height,
        columnWidths,
        deltaY,
      };
      dragStateRef.current = nextState;
      setDragState(nextState);
    }

    function onPointerUp(upEvent: PointerEvent) {
      if (upEvent.pointerId !== pointerId) return;
      const current = dragStateRef.current;
      cleanup();
      if (!active || !current) return;
      if (!sameIdOrder(current.previewIds, snapshotIds)) {
        commitOrder(current.previewIds);
      }
    }

    function onPointerCancel(cancelEvent: PointerEvent) {
      if (cancelEvent.pointerId !== pointerId) return;
      cleanup();
    }

    window.addEventListener("pointermove", onPointerMove);
    window.addEventListener("pointerup", onPointerUp);
    window.addEventListener("pointercancel", onPointerCancel);
    window.addEventListener("keydown", onKeyDown);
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
          {displayEntries.length ? (
            <Table containerClassName="rounded-cards border border-separator"
              className="min-w-[44rem] table-fixed bg-card [&_tr]:border-separator [&_th]:px-4 [&_td]:px-4" aria-label="Bot列表">
              <TableHeader className="bg-background">
                <TableRow>
                  <TableHead scope="col" className="w-11 px-2 text-center">
                    <span className="sr-only">排序</span>
                  </TableHead>
                  <TableHead scope="col" className="w-[26%]">Bot</TableHead>
                  <TableHead scope="col" className="w-[30%]">特长 / 禁忌</TableHead>
                  <TableHead scope="col" className="w-[22%]">CLI / 模型</TableHead>
                  <TableHead scope="col" className="w-20">状态</TableHead>
                  <TableHead scope="col" className="w-24 text-right">操作</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody className={dragState ? "pointer-events-none" : undefined}>
                {displayEntries.map(([id, agent], index) => {
                  const enabled = agent.enabled !== false;
                  const strengths = agent.strengths ?? [];
                  const taboos = agent.taboos ?? [];
                  const isDragging = dragState?.draggingId === id;
                  return (
                  <TableRow
                    key={id}
                    ref={(node) => {
                      if (node) rowRefs.current.set(id, node);
                      else rowRefs.current.delete(id);
                    }}
                    data-agent-id={id}
                    data-dragging={isDragging || undefined}
                    className={cn(
                      !enabled && !isDragging && "opacity-65",
                      isDragging && "bg-zinc-100/90 hover:bg-zinc-100/90 [&>*]:border-y [&>*]:border-dashed [&>*]:border-zinc-300 [&>*>*]:invisible",
                    )}
                  >
                    <TableCell className="w-11 px-2 text-center">
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-sm"
                        disabled={displayEntries.length < 2}
                        aria-label={`拖动排序 ${agent.name}`}
                        title="上下拖动排序"
                        className="size-8 cursor-grab touch-none text-muted-foreground hover:text-foreground active:cursor-grabbing"
                        onPointerDown={(event) => startRowDrag(id, event)}
                        onKeyDown={(event) => {
                          if (event.key === "ArrowUp" && index > 0) {
                            event.preventDefault();
                            moveByStep(id, -1);
                          } else if (event.key === "ArrowDown" && index < displayEntries.length - 1) {
                            event.preventDefault();
                            moveByStep(id, 1);
                          }
                        }}
                      >
                        <GripVertical aria-hidden="true" />
                      </Button>
                    </TableCell>
                    <TableHead scope="row" className="whitespace-normal">
                      <div className="flex items-center gap-2.5 py-2"><MemberIdentity name={agent.name} role={agent.role} avatar={agent.avatar} /></div>
                    </TableHead>
                    <TableCell className="whitespace-normal">
                      {strengths.length > 0 || taboos.length > 0 ? (
                        <div className="flex flex-wrap gap-1.5 py-1.5">
                          {strengths.map((tag) => (
                            <TraitBadge key={`s:${tag}`} tone="strength" tag={tag} />
                          ))}
                          {taboos.map((tag) => (
                            <TraitBadge key={`t:${tag}`} tone="taboo" tag={tag} />
                          ))}
                        </div>
                      ) : (
                        <span className="text-caption text-muted-foreground">—</span>
                      )}
                    </TableCell>
                    <TableCell><CliIdentity cli={agent.cli} model={agent.model} /></TableCell>
                    <TableCell>
                      <Switch
                        checked={enabled}
                        aria-label={`${enabled ? "停用" : "激活"} ${agent.name}`}
                        onCheckedChange={(checked) => { void onToggleEnabled(id, checked); }}
                      />
                    </TableCell>
                    <TableCell>
                      <div className="flex items-center justify-end gap-1">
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
                  );
                })}
              </TableBody>
            </Table>
          ) : <Empty role="status"><EmptyDescription>暂无 Bot</EmptyDescription></Empty>}
        </div>
      </ScrollArea>
      {dragState && draggedAgent && createPortal(
        <div
          aria-hidden="true"
          inert
          data-drag-overlay="true"
          className="pointer-events-none fixed z-50 overflow-hidden rounded-cards border border-zinc-300 bg-card text-sm text-foreground will-change-transform"
          style={{
            left: dragState.initialLeft,
            top: dragState.initialTop,
            width: dragState.width,
            minHeight: dragState.height,
            transform: `translate3d(0, ${dragState.deltaY}px, 0) scale(1.015)`,
            boxShadow: "0 16px 32px -8px rgba(0, 0, 0, 0.14), 0 4px 12px -2px rgba(0, 0, 0, 0.08)",
          }}
        >
          <div
            className="grid items-center"
            style={{
              minHeight: dragState.height,
              gridTemplateColumns: dragState.columnWidths.length === 6
                ? dragState.columnWidths.map((width) => `${width}px`).join(" ")
                : "2.75rem 26% 30% 22% 5rem 6rem",
            }}
          >
            <div className="flex items-center justify-center px-2 py-2 text-muted-foreground">
              <GripVertical className="size-4" />
            </div>
            <div className="min-w-0 px-4 py-2">
              <div className="flex items-center gap-2.5">
                <MemberIdentity name={draggedAgent.name} role={draggedAgent.role} avatar={draggedAgent.avatar} />
              </div>
            </div>
            <div className="min-w-0 px-4 py-2">
              {(draggedAgent.strengths?.length || draggedAgent.taboos?.length) ? (
                <div className="flex flex-wrap gap-1.5 py-1.5">
                  {(draggedAgent.strengths ?? []).map((tag) => (
                    <TraitBadge key={`s:${tag}`} tone="strength" tag={tag} />
                  ))}
                  {(draggedAgent.taboos ?? []).map((tag) => (
                    <TraitBadge key={`t:${tag}`} tone="taboo" tag={tag} />
                  ))}
                </div>
              ) : (
                <span className="text-caption text-muted-foreground">—</span>
              )}
            </div>
            <div className="min-w-0 px-4 py-2">
              <CliIdentity cli={draggedAgent.cli} model={draggedAgent.model} />
            </div>
            <div className="px-4 py-2">
              <Switch checked={draggedAgent.enabled !== false} onCheckedChange={() => {}} />
            </div>
            <div className="flex items-center justify-end gap-1 px-4 py-2 text-muted-foreground">
              <span className="inline-flex size-8 items-center justify-center"><Pencil className="size-4" /></span>
              <span className="inline-flex size-8 items-center justify-center text-destructive"><Trash2 className="size-4" /></span>
            </div>
          </div>
        </div>,
        document.body,
      )}
      {dialog?.type === "form" && (
        <FormDialog open={dialog.open} title={dialog.id ? "编辑 Bot" : "新增 Bot"}
          onDismiss={() => closeDialog("form")} onCloseAutoFocus={restoreFocus}>
          <MemberForm key={dialog.id ?? "new-member"} agents={agents} id={dialog.id} preset={roles.find((role) => role.id === dialog.id)} onSave={async (profile) => {
            if (await onSave(profile, dialog.id)) closeDialog("form");
          }} />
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
