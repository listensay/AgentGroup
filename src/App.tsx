import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Menu, MessagesSquare, X } from "lucide-react";

import { Conversation } from "@/components/chat/conversation";
import { AddGroupMembersForm, DeleteDialog, FormDialog, GroupForm, ProjectForm, useDialogState, type GroupFields, type ProjectFields } from "@/components/chat/dialogs";
import { GroupDetails } from "@/components/chat/group-details";
import { MemberDirectory } from "@/components/chat/member-directory";
import { SearchDialog } from "@/components/chat/search-dialog";
import { Sidebar, type Page } from "@/components/chat/sidebar";
import { PageHeader } from "@/components/page-header";
import { Spinner } from "@/components/ui/spinner";
import { SettingsPage } from "@/components/settings-page";
import { Button } from "@/components/ui/button";
import { Empty, EmptyDescription, EmptyMedia } from "@/components/ui/empty";
import { Sheet, SheetContent, SheetTitle, SheetTrigger } from "@/components/ui/sheet";
import { isMentionStart, type AgentId, type AgentProfile } from "@/lib/chat";
import { useWorkspace } from "@/lib/workspace";
import { useUpdates } from "@/lib/updates";

type GroupDialog =
  | { type: "group-form"; id?: string; projectId: string }
  | { type: "add-group-members"; id: string }
  | { type: "delete-group"; id: string; name: string };
type ProjectDialog =
  | { type: "project-form"; id?: string }
  | { type: "delete-project"; id: string; name: string };
type OpenDialog = GroupDialog | ProjectDialog | { type: "groups" } | { type: "search" };

function App() {
  const store = useWorkspace();
  const updates = useUpdates();
  const { workspace, change, replyProgress } = store;
  const projects = workspace?.projects ?? [];
  const groups = workspace?.groups ?? [];
  const agents = workspace?.agents ?? {};
  const selected = workspace?.selected ?? undefined;
  const { dialog, showDialog, closeDialog } = useDialogState<OpenDialog>();
  const [page, setPage] = useState<Page>("chat");
  const composerRef = useRef<HTMLTextAreaElement>(null);
  const mainRef = useRef<HTMLElement>(null);
  const navigationRef = useRef<HTMLButtonElement>(null);
  const dialogOpener = useRef<HTMLButtonElement | null>(null);
  const movingFromSheet = useRef(false);
  const searchProjectTarget = useRef<string | null>(null);
  const group = groups.find((entry) => entry.id === selected);
  const draft = group?.draft ?? "";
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
    document.documentElement.classList.toggle("dark", !!workspace?.dark);
  }, [workspace?.dark]);

  function navigate(next: Page) {
    setPage(next);
    closeDialog();
  }

  async function selectGroup(id: string) {
    if (await change({ type: "selectGroup", id })) navigate("chat");
  }

  async function saveGroup(fields: GroupFields, projectId: string, id?: string) {
    if (!await change({ type: "saveGroup", ...fields, projectId, id })) return;
    if (!id) {
      dialogOpener.current = null;
      setPage("chat");
    }
    closeDialog("group-form");
  }

  async function saveProject(fields: ProjectFields, id?: string) {
    if (await change({ type: "saveProject", ...fields, id })) closeDialog("project-form");
  }

  async function addGroupMembers(id: string, members: AgentId[]) {
    if (await change({ type: "addGroupMembers", id, members })) closeDialog("add-group-members");
  }

  async function deleteRecord(type: "deleteGroup" | "deleteProject", id: string) {
    if (await change({ type, id })) closeDialog(type === "deleteGroup" ? "delete-group" : "delete-project");
  }

  function toggleProject(id: string, collapsed: boolean) {
    return change({ type: "collapseProject", id, collapsed });
  }

  function saveAgent(profile: AgentProfile, id?: AgentId) {
    return change({ type: "saveAgent", id, profile });
  }

  function setDraft(value: string) {
    if (group) store.setDraft(group.id, value);
  }

  function mention(id: AgentId, range?: { start: number; end: number }) {
    const field = composerRef.current;
    if (!field || !group?.members.includes(id)) return;
    const before = draft.slice(0, range?.start ?? field.selectionStart);
    const after = draft.slice(range?.end ?? field.selectionEnd);
    const needsSpace = range ? !isMentionStart(draft, range.start) : /\S$/.test(before);
    const prefix = `${before}${needsSpace ? " " : ""}@${agents[id].name} `;
    setDraft(prefix + after.replace(/^ /, ""));
    requestAnimationFrame(() => {
      if (field !== composerRef.current) return;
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
  const newGroup = (projectId: string, trigger: HTMLButtonElement) => openGroupDialog({ type: "group-form", projectId }, trigger);
  const sidebar = (
    <Sidebar
      projects={projects}
      groups={groups}
      selected={selected}
      page={page}
      updateAvailable={updates.report?.available}
      onSelect={selectGroup}
      onSearch={(trigger) => {
        movingFromSheet.current = navigationOpen;
        dialogOpener.current = movingFromSheet.current ? navigationRef.current : trigger;
        showDialog({ type: "search" });
      }}
      onCreateProject={newProject}
      onAddGroup={newGroup}
      onCollapseProject={toggleProject}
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
      onEdit={({ id, projectId }, trigger) => openGroupDialog({ type: "group-form", id, projectId }, trigger)}
      onDelete={({ id, name }, trigger) => openGroupDialog({ type: "delete-group", id, name }, trigger)}
      onNavigate={navigate}
    />
  );
  const details = group && <GroupDetails group={group} agents={agents} onMention={mention}
    onAddMembers={(trigger) => openGroupDialog({ type: "add-group-members", id: group.id }, trigger)} />;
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
    <Sheet open={navigationOpen} onOpenChange={(open) => changeSheet("groups", open)}>
      {store.error && <div role="alert" className="fixed inset-x-4 top-3 z-[70] mx-auto flex w-fit max-w-[90vw] items-center gap-3 rounded-md border border-destructive bg-popover px-4 py-2 text-body-sm text-destructive">
        <span className="wrap-anywhere">{store.error}</span><Button type="button" size="icon-sm" variant="ghost" aria-label="关闭提示" onClick={store.clearError}><X /></Button>
      </div>}
      <div className="grid h-dvh grid-cols-[clamp(244px,19vw,280px)_minmax(0,1fr)] overflow-hidden bg-background max-[760px]:grid-cols-1">
        <aside data-navigation="rail" className="min-h-0 min-w-0 border-r border-separator bg-sidebar max-[760px]:hidden" aria-label="侧栏">{sidebar}</aside>
        <main className="grid min-h-0 min-w-0 grid-cols-1 grid-rows-1" ref={mainRef} tabIndex={-1}>
          {page === "settings" && (
            <div className="grid min-h-0 min-w-0 grid-cols-1 grid-rows-1 bg-card text-body-sm">
              <SettingsPage navigation={navigation} dark={workspace.dark} onThemeChange={(dark) => void change({ type: "setTheme", dark })} updates={updates} />
            </div>
          )}
          {page === "members" && (
            <div className="grid min-h-0 min-w-0 grid-cols-1 grid-rows-1 bg-card text-body-sm">
              <MemberDirectory agents={agents} roles={workspace.roles} navigation={navigation} onSave={saveAgent} onDelete={(id) => change({ type: "deleteAgent", id })} />
            </div>
          )}
          <div
            hidden={page !== "chat"}
            inert={page !== "chat"}
            data-chat={!!group || undefined}
            className={page === "chat"
              ? "chat-conversation grid min-h-0 min-w-0 grid-cols-1 grid-rows-[auto_minmax(0,1fr)] bg-background text-sm text-foreground data-[chat=true]:grid-cols-[minmax(0,1fr)_clamp(218px,19vw,284px)] max-sm:data-[chat=true]:grid-cols-1"
              : "hidden"}
          >
            <PageHeader compact title={group?.name ?? "项目"} navigation={page === "chat" ? navigation : undefined} />
            {group ? (
              <>
                <Conversation key={group.id} group={group} agents={agents} messages={workspace.messages} draft={draft} composerRef={composerRef}
                  visible={page === "chat"}
                  onDraft={setDraft} onSend={() => change({ type: "sendMessage", groupId: group.id, text: draft })} onMention={mention}
                  replyProgress={replyProgress}
                  onRetry={(id) => change({ type: "retryJob", id })} onDismissJob={(id) => change({ type: "dismissJob", id })} />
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
      <SearchDialog open={dialog?.type === "search" && dialog.open} projects={projects} groups={groups}
        onDismiss={() => closeDialog("search")} onCloseAutoFocus={restoreDialogFocus}
        onSelectGroup={(result) => {
          toggleProject(result.projectId, false);
          dialogOpener.current = null;
          selectGroup(result.id);
        }}
        onSelectProject={(project) => {
          toggleProject(project.id, false);
          searchProjectTarget.current = project.id;
          if (window.matchMedia("(max-width: 760px)").matches) showDialog({ type: "groups" });
          else closeDialog("search");
        }} />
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
        <FormDialog key={dialog.id ?? "new-group"} open={dialog.open} title={targetGroup ? "编辑群组" : "新建群组"}
          onDismiss={() => closeDialog("group-form")} onCloseAutoFocus={restoreDialogFocus}>
          <GroupForm group={targetGroup} agents={agents} roles={workspace.roles} onSave={(fields) => saveGroup(fields, dialog.projectId, dialog.id)}
            onOpenMembers={() => { dialogOpener.current = null; navigate("members"); }} />
        </FormDialog>
      )}
      {dialog?.type === "delete-group" && (
        <DeleteDialog open={dialog.open} title="删除群组" onDismiss={() => closeDialog("delete-group")}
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
  );
}

export default App;
