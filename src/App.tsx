import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { GitBranch, Menu, MessagesSquare, X } from "lucide-react";

import { Conversation } from "@/components/chat/conversation";
import { AddGroupMembersForm, DeleteDialog, FormDialog, GroupForm, ProjectForm, useDialogState, type GroupFields, type ProjectFields } from "@/components/chat/dialogs";
import { GroupDetails } from "@/components/chat/group-details";
import { MemberDirectory, MemberForm } from "@/components/chat/member-directory";
import { SearchDialog } from "@/components/chat/search-dialog";
import { Sidebar, type Page } from "@/components/chat/sidebar";
import { PageHeader } from "@/components/page-header";
import { Spinner } from "@/components/ui/spinner";
import { SettingsPage } from "@/components/settings-page";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Empty, EmptyDescription, EmptyMedia } from "@/components/ui/empty";
import { Sheet, SheetContent, SheetTitle, SheetTrigger } from "@/components/ui/sheet";
import { formatFileRef, groupWorktreeLabel, type AgentId, type AgentProfile, type Message, type MessageSearchHit, type PendingImage, type StagedAttachment } from "@/lib/chat";
import type { LocateRequest, LocateTarget } from "@/lib/collaboration";
import { CliEnvironment, CliTools, useCliEnvironment } from "@/lib/cli";
import { removeStagedAttachment, saveImageAttachment, useWorkspace } from "@/lib/workspace";
import { useUpdates } from "@/lib/updates";

type GroupDialog =
  | { type: "group-form"; id?: string; projectId?: string | null; botId?: string | null }
  | { type: "add-group-members"; id: string }
  | { type: "delete-group"; id: string; name: string; botId?: string | null };
type ProjectDialog =
  | { type: "project-form"; id?: string }
  | { type: "delete-project"; id: string; name: string };
type OpenDialog = GroupDialog | ProjectDialog | { type: "bot-form"; id?: AgentId } | { type: "groups" } | { type: "search" };

const MAX_IMAGE_BYTES = 20 * 1024 * 1024;
const MAX_ATTACHMENTS_PER_MESSAGE = 8;

function defaultImageName(file: File) {
  if (file.name && file.name.trim()) return file.name.trim();
  const ext = file.type.split("/")[1]?.replace("+xml", "") || "png";
  return `截图.${ext === "jpeg" ? "jpg" : ext}`;
}

function App() {
  const store = useWorkspace();
  const updates = useUpdates();
  const cliEnvironment = useCliEnvironment();
  const { workspace, change, replyProgress } = store;
  const projects = workspace?.projects ?? [];
  const groups = workspace?.groups ?? [];
  const agents = workspace?.agents ?? {};
  const selected = workspace?.selected ?? undefined;
  const { dialog, showDialog, closeDialog } = useDialogState<OpenDialog>();
  const [page, setPage] = useState<Page>("chat");
  const [locateTarget, setLocateTarget] = useState<LocateRequest | null>(null);
  const [pendingImages, setPendingImages] = useState<Record<string, PendingImage[]>>({});
  const [replyQuotes, setReplyQuotes] = useState<Record<string, Message>>({});
  const composerRef = useRef<HTMLTextAreaElement>(null);
  const mainRef = useRef<HTMLElement>(null);
  const navigationRef = useRef<HTMLButtonElement>(null);
  const dialogOpener = useRef<HTMLButtonElement | null>(null);
  const movingFromSheet = useRef(false);
  const searchProjectTarget = useRef<string | null>(null);
  const pendingGroupLocate = useRef<{ groupId: string; target: LocateTarget } | null>(null);
  const pendingImagesRef = useRef(pendingImages);
  const locateNonce = useRef(0);
  const group = groups.find((entry) => entry.id === selected);
  const currentProject = group?.projectId ? projects.find((entry) => entry.id === group.projectId) : undefined;
  const draft = group?.draft ?? "";
  const currentAttachments = group ? (pendingImages[group.id] ?? []) : [];
  const currentQuote = group ? (replyQuotes[group.id] ?? null) : null;
  const targetGroup = (dialog?.type === "group-form" || dialog?.type === "add-group-members") && dialog.id ? groups.find((entry) => entry.id === dialog.id) : undefined;
  const targetProject = dialog?.type === "project-form" && dialog.id ? projects.find((entry) => entry.id === dialog.id) : undefined;
  const navigationOpen = dialog?.type === "groups" && dialog.open;
  useLayoutEffect(() => {
    const root = document.documentElement;
    function onPointerDown() {
      root.toggleAttribute("data-pointer-input", true);
    }
    function onKeyDown(event: KeyboardEvent) {
      if (!["Alt", "Control", "Meta", "Shift"].includes(event.key)) {
        root.removeAttribute("data-pointer-input");
      }
    }
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown, true);
      root.removeAttribute("data-pointer-input");
    };
  }, []);

  useEffect(() => {
    pendingImagesRef.current = pendingImages;
  }, [pendingImages]);

  useEffect(() => () => {
    for (const list of Object.values(pendingImagesRef.current)) {
      for (const item of list) URL.revokeObjectURL(item.previewUrl);
    }
  }, []);

  useEffect(() => {
    if (group && pendingGroupLocate.current?.groupId === group.id) {
      const { target } = pendingGroupLocate.current;
      pendingGroupLocate.current = null;
      locateConversationTarget(target);
      return;
    }
    setLocateTarget(null);
  }, [group?.id]);

  useEffect(() => {
    function onGlobalKeyDown(event: KeyboardEvent) {
      if (!(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey) return;
      if (event.key.toLowerCase() !== "k") return;
      if (dialog?.open && dialog.type !== "search" && dialog.type !== "groups") return;
      event.preventDefault();
      if (dialog?.type === "search" && dialog.open) {
        closeDialog("search");
        return;
      }
      movingFromSheet.current = navigationOpen;
      const active = document.activeElement;
      dialogOpener.current = movingFromSheet.current
        ? navigationRef.current
        : active instanceof HTMLButtonElement
          ? active
          : null;
      showDialog({ type: "search" });
    }
    window.addEventListener("keydown", onGlobalKeyDown);
    return () => window.removeEventListener("keydown", onGlobalKeyDown);
  }, [dialog, navigationOpen, showDialog, closeDialog]);

  function navigate(next: Page) {
    setPage(next);
    closeDialog();
  }

  async function selectGroup(id: string) {
    if (!await change({ type: "selectGroup", id })) return false;
    navigate("chat");
    return true;
  }

  async function saveGroup(fields: GroupFields, projectId: string | null | undefined, id?: string) {
    if (!await change({ type: "saveGroup", ...fields, projectId: projectId ?? null, id })) return;
    if (!id) {
      dialogOpener.current = null;
      setPage("chat");
      requestAnimationFrame(() => {
        composerRef.current?.focus();
      });
    }
    closeDialog("group-form");
  }

  async function createBotChat(agentId: string) {
    if (!await change({ type: "createBotGroup", agentId })) return;
    navigate("chat");
    requestAnimationFrame(() => {
      composerRef.current?.focus();
    });
  }

  async function saveProject(fields: ProjectFields, id?: string) {
    if (await change({ type: "saveProject", ...fields, id })) closeDialog("project-form");
  }

  async function addGroupMembers(id: string, members: AgentId[]) {
    if (await change({ type: "addGroupMembers", id, members })) closeDialog("add-group-members");
  }

  function clearGroupExtras(groupIds: string[]) {
    if (!groupIds.length) return;
    setPendingImages((current) => {
      let changed = false;
      const next = { ...current };
      for (const id of groupIds) {
        const list = next[id];
        if (!list) continue;
        for (const item of list) URL.revokeObjectURL(item.previewUrl);
        delete next[id];
        changed = true;
      }
      return changed ? next : current;
    });
    setReplyQuotes((current) => {
      let changed = false;
      const next = { ...current };
      for (const id of groupIds) {
        if (next[id]) {
          delete next[id];
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }

  async function deleteRecord(type: "deleteGroup" | "deleteProject", id: string) {
    const affectedGroups = type === "deleteGroup"
      ? [id]
      : groups.filter((entry) => entry.projectId === id).map((entry) => entry.id);
    if (await change({ type, id })) {
      clearGroupExtras(affectedGroups);
      closeDialog(type === "deleteGroup" ? "delete-group" : "delete-project");
    }
  }

  function toggleProject(id: string, collapsed: boolean) {
    return change({ type: "collapseProject", id, collapsed });
  }

  function toggleAgent(id: string, collapsed: boolean) {
    return change({ type: "collapseAgent", id, collapsed });
  }

  function saveAgent(profile: AgentProfile, id?: AgentId) {
    return change({ type: "saveAgent", id, profile });
  }

  function setDraft(value: string) {
    if (group) store.setDraft(group.id, value);
  }

  function locateConversationTarget(target: LocateTarget) {
    locateNonce.current += 1;
    setLocateTarget({ ...target, nonce: locateNonce.current });
  }

  function addImages(groupId: string, files: File[]): string | null {
    const existing = pendingImagesRef.current[groupId] ?? [];
    const remaining = MAX_ATTACHMENTS_PER_MESSAGE - existing.length;
    if (remaining <= 0) return `单条消息最多添加 ${MAX_ATTACHMENTS_PER_MESSAGE} 张图片`;
    let error: string | null = null;
    const accepted: PendingImage[] = [];
    for (const file of files) {
      if (accepted.length >= remaining) {
        error = `单条消息最多添加 ${MAX_ATTACHMENTS_PER_MESSAGE} 张图片`;
        break;
      }
      if (file.size === 0) {
        error = "图片内容为空";
        continue;
      }
      if (file.size > MAX_IMAGE_BYTES) {
        error = "图片大小不能超过 20 MB";
        continue;
      }
      accepted.push({
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 10)}`,
        file,
        name: defaultImageName(file),
        mimeType: file.type || "image/png",
        size: file.size,
        previewUrl: URL.createObjectURL(file),
      });
    }
    if (accepted.length) {
      setPendingImages((current) => ({
        ...current,
        [groupId]: [...(current[groupId] ?? []), ...accepted],
      }));
    }
    return error;
  }

  function removeImage(groupId: string, imageId: string) {
    setPendingImages((current) => {
      const list = current[groupId];
      if (!list) return current;
      const target = list.find((item) => item.id === imageId);
      if (target) URL.revokeObjectURL(target.previewUrl);
      const nextList = list.filter((item) => item.id !== imageId);
      const next = { ...current };
      if (nextList.length) next[groupId] = nextList;
      else delete next[groupId];
      return next;
    });
  }

  function quoteMessage(groupId: string, message: Message) {
    setReplyQuotes((current) => ({ ...current, [groupId]: message }));
    requestAnimationFrame(() => {
      composerRef.current?.focus();
    });
  }

  function clearQuote(groupId: string) {
    setReplyQuotes((current) => {
      if (!current[groupId]) return current;
      const next = { ...current };
      delete next[groupId];
      return next;
    });
  }

  async function sendGroupMessage(groupId: string): Promise<boolean> {
    const images = pendingImagesRef.current[groupId] ?? [];
    const quote = replyQuotes[groupId] ?? null;
    const staged: StagedAttachment[] = [];
    try {
      for (const image of images) {
        const saved = await saveImageAttachment(image.file);
        staged.push(saved);
      }
    } catch (cause) {
      for (const item of staged) {
        void removeStagedAttachment(item.storageName).catch(() => undefined);
      }
      store.reportError(`保存图片失败：${String(cause)}`);
      return false;
    }
    const ok = await change({
      type: "sendMessage",
      groupId,
      text: draft,
      attachments: staged.length ? staged : undefined,
      quoteId: quote?.id ?? null,
    });
    if (ok) {
      clearGroupExtras([groupId]);
    } else {
      for (const item of staged) {
        void removeStagedAttachment(item.storageName).catch(() => undefined);
      }
    }
    return ok;
  }

  async function selectSearchMessage(hit: MessageSearchHit) {
    dialogOpener.current = null;
    if (group?.id === hit.groupId) {
      navigate("chat");
      locateConversationTarget({ kind: "message", id: hit.id });
      return;
    }
    if (hit.projectId) void toggleProject(hit.projectId, false);
    if (hit.botId) void toggleAgent(hit.botId, false);
    pendingGroupLocate.current = { groupId: hit.groupId, target: { kind: "message", id: hit.id } };
    if (!await selectGroup(hit.groupId)) {
      pendingGroupLocate.current = null;
    }
  }

  function mention(id: AgentId) {
    const field = composerRef.current;
    if (!field || !group?.members.includes(id)) return;
    const before = draft.slice(0, field.selectionStart);
    const after = draft.slice(field.selectionEnd);
    const needsSpace = /\S$/.test(before);
    const prefix = `${before}${needsSpace ? " " : ""}@${agents[id].name} `;
    setDraft(prefix + after.replace(/^ /, ""));
    requestAnimationFrame(() => {
      if (field !== composerRef.current) return;
      field.focus();
      field.setSelectionRange(prefix.length, prefix.length);
    });
  }

  function referenceFile(relativePath: string) {
    const field = composerRef.current;
    if (!group) return;
    const start = field ? field.selectionStart : draft.length;
    const end = field ? field.selectionEnd : draft.length;
    const before = draft.slice(0, start);
    const after = draft.slice(end);
    const needsSpace = /\S$/.test(before);
    const prefix = `${before}${needsSpace ? " " : ""}${formatFileRef(relativePath)} `;
    setDraft(prefix + after.replace(/^ /, ""));
    requestAnimationFrame(() => {
      if (!field || field !== composerRef.current) return;
      field.focus();
      field.setSelectionRange(prefix.length, prefix.length);
    });
  }

  function openGroupDialog(next: GroupDialog, trigger: HTMLButtonElement) {
    movingFromSheet.current = navigationOpen;
    dialogOpener.current = movingFromSheet.current ? navigationRef.current : trigger;
    showDialog(next);
  }

  function restoreDialogFocus(event: Event) {
    event.preventDefault();
    if (searchProjectTarget.current) {
      requestAnimationFrame(focusSearchProject);
      return;
    }
    const opener = dialogOpener.current;
    const fallback = composerRef.current?.getClientRects().length ? composerRef.current : mainRef.current;
    const target = opener?.getClientRects().length ? opener : fallback;
    target?.focus({ preventScroll: true });
  }

  function focusSearchProject() {
    const sidebarSelector = window.matchMedia("(max-width: 760px)").matches ? '[data-navigation=sheet]' : '[data-navigation=rail]';
    const target = document.querySelector<HTMLButtonElement>(`${sidebarSelector} [data-project-id="${CSS.escape(searchProjectTarget.current ?? "")}"]`);
    if (target) {
      target.scrollIntoView({ block: "nearest" });
      target.focus({ preventScroll: true });
      searchProjectTarget.current = null;
    }
  }

  function changeSheet(type: "groups", open: boolean) {
    if (open) showDialog({ type });
    else closeDialog(type);
  }

  function restoreSheetFocus(event: Event) {
    if (movingFromSheet.current) {
      event.preventDefault();
      movingFromSheet.current = false;
    }
  }

  const newProject = (trigger: HTMLButtonElement) => {
    movingFromSheet.current = navigationOpen;
    dialogOpener.current = movingFromSheet.current ? navigationRef.current : trigger;
    showDialog({ type: "project-form" });
  };
  const newBot = (trigger: HTMLButtonElement) => {
    movingFromSheet.current = navigationOpen;
    dialogOpener.current = movingFromSheet.current ? navigationRef.current : trigger;
    showDialog({ type: "bot-form" });
  };
  const newGroup = (projectId: string, trigger: HTMLButtonElement) => openGroupDialog({ type: "group-form", projectId }, trigger);
  const sidebar = (
    <Sidebar
      projects={projects}
      groups={groups}
      selected={selected}
      page={page}
      updateAvailable={updates.report?.available}
      updateVersion={updates.report?.latest?.tag}
      updateBusy={updates.progress != null}
      onInstallUpdate={() => {
        if (updates.report?.asset) {
          void updates.install();
        } else {
          navigate("settings");
        }
      }}
      onSelect={selectGroup}
      agents={agents}
      onLocateJob={async (source, id) => {
        const target: LocateTarget = { kind: "job", id };
        if (source.id === selected) {
          navigate("chat");
          locateConversationTarget(target);
          return;
        }
        if (source.projectId) void toggleProject(source.projectId, false);
        if (source.botId) void toggleAgent(source.botId, false);
        pendingGroupLocate.current = { groupId: source.id, target };
        if (!await selectGroup(source.id)) pendingGroupLocate.current = null;
      }}
      onSearch={(trigger) => {
        movingFromSheet.current = navigationOpen;
        dialogOpener.current = movingFromSheet.current ? navigationRef.current : trigger;
        showDialog({ type: "search" });
      }}
      onCreateProject={newProject}
      onCreateBot={newBot}
      onEditBot={(id, trigger) => {
        movingFromSheet.current = navigationOpen;
        dialogOpener.current = movingFromSheet.current ? navigationRef.current : trigger;
        showDialog({ type: "bot-form", id });
      }}
      onAddGroup={newGroup}
      onCollapseProject={toggleProject}
      onCollapseAgent={toggleAgent}
      onCreateBotChat={(agentId) => { void createBotChat(agentId); }}
      onEditProject={(project, trigger) => {
        movingFromSheet.current = navigationOpen;
        dialogOpener.current = movingFromSheet.current ? navigationRef.current : trigger;
        showDialog({ type: "project-form", id: project.id });
      }}
      onDeleteProject={(project, trigger) => {
        movingFromSheet.current = navigationOpen;
        dialogOpener.current = movingFromSheet.current ? navigationRef.current : trigger;
        showDialog({ type: "delete-project", id: project.id, name: project.name });
      }}
      onPin={(id) => void change({ type: "pinGroup", id })}
      onEdit={({ id, projectId, botId }, trigger) => openGroupDialog({ type: "group-form", id, projectId, botId }, trigger)}
      onDelete={({ id, name, botId }, trigger) => openGroupDialog({ type: "delete-group", id, name, botId }, trigger)}
      onNavigate={navigate}
    />
  );
  const details = group && (
    <GroupDetails
      group={group}
      project={currentProject}
      agents={agents}
      messages={workspace?.messages ?? []}
      collaborations={workspace?.collaborations ?? []}
      onMention={mention}
      onReferenceFile={referenceFile}
      onAddMembers={(trigger) => openGroupDialog({ type: "add-group-members", id: group.id }, trigger)}
      onLocate={locateConversationTarget}
      onCancelCollaboration={(id) => change({ type: "cancelCollaboration", id })}
      onRetryJob={(id, type = "retryJob") => change({ type, id })}
    />
  );
  const navigation = (
    <SheetTrigger asChild>
      <Button type="button" ref={navigationRef} variant="ghost" size="icon-sm" className="hidden max-[760px]:inline-flex" aria-label="打开导航">
        <Menu aria-hidden="true" />
      </Button>
    </SheetTrigger>
  );

  if (!workspace) {
    return <main className="grid h-dvh place-content-center justify-items-center gap-3 p-6 text-body-sm">
      {store.error ? <><p role="alert">{store.error}</p><Button variant="outline" size="sm" onClick={() => { store.clearError(); void store.reload(); }}>重试</Button></> : <Spinner aria-label="读取工作区" />}
    </main>;
  }

  return (
    <CliTools value={workspace.cliTools ?? []}>
    <CliEnvironment value={cliEnvironment}>
    <Sheet open={navigationOpen} onOpenChange={(open) => changeSheet("groups", open)}>
      {store.error && <div role="alert" className="fixed inset-x-4 top-3 z-[70] mx-auto flex w-fit max-w-[90vw] items-center gap-3 rounded-md border border-destructive bg-popover px-4 py-2 text-body-sm text-destructive">
        <span className="wrap-anywhere">{store.error}</span><Button type="button" size="icon-sm" variant="ghost" aria-label="关闭提示" onClick={store.clearError}><X /></Button>
      </div>}
      <div className="grid h-dvh grid-cols-[clamp(244px,19vw,280px)_minmax(0,1fr)] overflow-hidden bg-background max-[760px]:grid-cols-1">
        <aside data-navigation="rail" className="min-h-0 min-w-0 border-r border-separator bg-sidebar max-[760px]:hidden" aria-label="侧栏">{sidebar}</aside>
        <main className="grid min-h-0 min-w-0 grid-cols-1 grid-rows-1" ref={mainRef} tabIndex={-1}>
          {page === "settings" && (
            <div className="grid min-h-0 min-w-0 grid-cols-1 grid-rows-1 bg-card text-body-sm">
              <SettingsPage navigation={navigation} updates={updates} cliEnvironment={cliEnvironment} />
            </div>
          )}
          {page === "members" && (
            <div className="grid min-h-0 min-w-0 grid-cols-1 grid-rows-1 bg-card text-body-sm">
              <MemberDirectory
                agents={agents}
                roles={workspace.roles}
                navigation={navigation}
                onSave={saveAgent}
                onReorder={(ids) => change({ type: "reorderAgents", ids })}
                onToggleEnabled={(id, enabled) => change({ type: "setAgentEnabled", id, enabled })}
                onDelete={(id) => change({ type: "deleteAgent", id })}
              />
            </div>
          )}
          <div
            hidden={page !== "chat"}
            inert={page !== "chat"}
            data-chat={!!group || undefined}
            className={page === "chat"
              ? "chat-conversation grid min-h-0 min-w-0 grid-cols-1 grid-rows-[auto_minmax(0,1fr)] bg-background text-sm text-foreground data-[chat=true]:grid-cols-[minmax(0,1fr)_clamp(268px,23vw,344px)] max-sm:data-[chat=true]:grid-cols-1"
              : "hidden"}
          >
            <PageHeader compact title={group?.name ?? "项目"} navigation={page === "chat" ? navigation : undefined}>
              {group?.worktreePath && (
                <Badge variant="secondary" title={group.worktreePath} className="max-w-56">
                  <GitBranch aria-hidden="true" />
                  <span className="truncate">{groupWorktreeLabel(group)}</span>
                </Badge>
              )}
            </PageHeader>
            {group ? (
              <>
                <Conversation
                  key={group.id}
                  group={group}
                  project={currentProject}
                  agents={agents}
                  messages={workspace.messages}
                  draft={draft}
                  attachments={currentAttachments}
                  replyQuote={currentQuote}
                  composerRef={composerRef}
                  visible={page === "chat"}
                  locateTarget={locateTarget}
                  onDraft={setDraft}
                  onAddImages={(files) => addImages(group.id, files)}
                  onRemoveImage={(id) => removeImage(group.id, id)}
                  onClearQuote={() => clearQuote(group.id)}
                  onQuote={(message) => quoteMessage(group.id, message)}
                  onLocateMessage={(id) => locateConversationTarget({ kind: "message", id })}
                  onSend={() => sendGroupMessage(group.id)}
                  onMention={mention}
                  replyProgress={replyProgress}
                  onRetry={(id, type = "retryJob") => change({ type, id })}
                  onDismissJob={(id) => change({ type: "dismissJob", id })}
                />
                <aside className="col-start-2 row-span-full min-h-0 min-w-0 border-l border-separator bg-background max-sm:hidden" aria-label="群组详情">{details}</aside>
              </>
            ) : (
              <Empty className="gap-3 rounded-none">
                <EmptyMedia><MessagesSquare aria-hidden="true" /></EmptyMedia>
                <EmptyDescription>{projects.length ? "暂无群组" : "暂无项目"}</EmptyDescription>
                {!projects.length && <Button type="button" size="sm" onClick={(event) => newProject(event.currentTarget)}>新建项目</Button>}
                {projects.length === 1 && <Button type="button" size="sm" onClick={(event) => newGroup(projects[0].id, event.currentTarget)}>新建群组</Button>}
              </Empty>
            )}
          </div>
        </main>
      </div>
      <SheetContent side="left" data-navigation="sheet" className="bg-sidebar" inert={!navigationOpen} aria-describedby={undefined} onCloseAutoFocus={restoreSheetFocus}
        onOpenAutoFocus={(event) => {
          if (searchProjectTarget.current) {
            event.preventDefault();
            requestAnimationFrame(focusSearchProject);
          }
        }}>
        <SheetTitle className="sr-only">导航</SheetTitle>
        {sidebar}
      </SheetContent>
      <SearchDialog
        open={dialog?.type === "search" && dialog.open}
        projects={projects}
        groups={groups}
        currentGroup={group}
        currentMessages={workspace.messages}
        onDismiss={() => closeDialog("search")}
        onCloseAutoFocus={restoreDialogFocus}
        onSelectGroup={(result) => {
          if (result.projectId) void toggleProject(result.projectId, false);
          if (result.botId) void toggleAgent(result.botId, false);
          dialogOpener.current = null;
          selectGroup(result.id);
        }}
        onSelectProject={(project) => {
          toggleProject(project.id, false);
          searchProjectTarget.current = project.id;
          if (window.matchMedia("(max-width: 760px)").matches) showDialog({ type: "groups" });
          else closeDialog("search");
        }}
        onSelectMessage={(hit) => { void selectSearchMessage(hit); }}
      />
      {dialog?.type === "bot-form" && (
        <FormDialog key={dialog.id ?? "new-bot"} open={dialog.open} title={dialog.id ? "编辑 Bot" : "新增 Bot"}
          onDismiss={() => closeDialog("bot-form")} onCloseAutoFocus={restoreDialogFocus}>
          <MemberForm agents={agents} id={dialog.id} preset={workspace.roles.find((role) => role.id === dialog.id)} onSave={async (profile) => {
            if (await saveAgent(profile, dialog.id)) closeDialog("bot-form");
          }} />
        </FormDialog>
      )}
      {dialog?.type === "project-form" && (
        <FormDialog key={dialog.id ?? "new-project"} open={dialog.open} title={targetProject ? "编辑项目" : "新建项目"}
          onDismiss={() => closeDialog("project-form")} onCloseAutoFocus={restoreDialogFocus}>
          <ProjectForm project={targetProject} onSave={(fields) => saveProject(fields, dialog.id)} />
        </FormDialog>
      )}
      {dialog?.type === "delete-project" && (
        <DeleteDialog open={dialog.open} title="删除项目" onDismiss={() => closeDialog("delete-project")}
          onCloseAutoFocus={restoreDialogFocus} onConfirm={() => deleteRecord("deleteProject", dialog.id)}>
          删除「{dialog.name}」及其 {groups.filter((entry) => entry.projectId === dialog.id).length} 个群组和聊天记录？
        </DeleteDialog>
      )}
      {dialog?.type === "group-form" && (
        <FormDialog key={dialog.id ?? "new-group"} open={dialog.open} title={targetGroup ? (dialog.botId ? "编辑会话" : "编辑群组") : "新建群组"}
          onDismiss={() => closeDialog("group-form")} onCloseAutoFocus={restoreDialogFocus}>
          <GroupForm group={targetGroup} projectId={dialog.projectId} agents={agents} roles={workspace.roles} onSave={(fields) => saveGroup(fields, dialog.projectId, dialog.id)}
            onOpenMembers={() => { dialogOpener.current = null; navigate("members"); }} />
        </FormDialog>
      )}
      {dialog?.type === "delete-group" && (
        <DeleteDialog open={dialog.open} title={dialog.botId ? "删除会话" : "删除群组"} onDismiss={() => closeDialog("delete-group")}
          onCloseAutoFocus={restoreDialogFocus} onConfirm={() => deleteRecord("deleteGroup", dialog.id)}>
          删除「{dialog.name}」及其聊天记录？
        </DeleteDialog>
      )}
      {dialog?.type === "add-group-members" && targetGroup && (
        <FormDialog key={dialog.id} open={dialog.open} title="添加 Bot"
          onDismiss={() => closeDialog("add-group-members")} onCloseAutoFocus={restoreDialogFocus}>
          <AddGroupMembersForm group={targetGroup} agents={agents} onAdd={(members) => addGroupMembers(dialog.id, members)}
            onOpenMembers={() => { dialogOpener.current = null; navigate("members"); }} />
        </FormDialog>
      )}
    </Sheet>
    </CliEnvironment>
    </CliTools>
  );
}

export default App;
