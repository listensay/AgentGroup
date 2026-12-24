import { useRef, useState, type RefObject } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { Bot, ChevronRight, CircleAlert, CirclePause, Clock, Download, Ellipsis, Folder, FolderOpen, GitBranch, MessagesSquare, Pencil, Pin, PinOff, Plus, Search, Settings, Trash2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger } from "@/components/ui/context-menu";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { Empty, EmptyDescription } from "@/components/ui/empty";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { ScrollArea } from "@/components/ui/scroll-area";
import { SidebarContent, SidebarFooter, SidebarHeader, SidebarMenu, SidebarMenuItem } from "@/components/ui/sidebar";
import { Spinner } from "@/components/ui/spinner";
import { agentsInOrder, groupJobStatus, groupWorktreeLabel, JOB_STATUS_LABEL, type AgentCatalog, type AgentProfile, type Group, type GroupJobStatus, type Project } from "@/lib/chat";
import { Avatar } from "./identity";

export type Page = "chat" | "members" | "settings";
type GroupAction = (group: Group, trigger: HTMLButtonElement) => void;

interface SidebarProps {
  projects: Project[];
  groups: Group[];
  agents: AgentCatalog;
  onLocateJob: (group: Group, id: number) => void;
  selected?: string;
  page: Page;
  updateAvailable?: boolean;
  updateVersion?: string;
  updateBusy?: boolean;
  onInstallUpdate?: () => void;
  onSelect: (id: string) => void;
  onSearch: (trigger: HTMLButtonElement) => void;
  onCreateProject: (trigger: HTMLButtonElement) => void;
  onCreateBot: (trigger: HTMLButtonElement) => void;
  onEditBot: (agentId: string, trigger: HTMLButtonElement) => void;
  onAddGroup: (projectId: string, trigger: HTMLButtonElement) => void;
  onCollapseProject: (id: string, collapsed: boolean) => void;
  onCollapseAgent: (id: string, collapsed: boolean) => void;
  onCreateBotChat: (agentId: string) => void;
  onEditProject: (project: Project, trigger: HTMLButtonElement) => void;
  onDeleteProject: (project: Project, trigger: HTMLButtonElement) => void;
  onPin: (id: string) => void;
  onEdit: GroupAction;
  onDelete: GroupAction;
  onNavigate: (page: "members" | "settings") => void;
}

interface GroupEntryProps extends Pick<SidebarProps, "onSelect" | "onPin" | "onEdit" | "onDelete"> {
  group: Group;
  current: boolean;
}

interface ProjectEntryProps extends Pick<SidebarProps, "selected" | "page" | "onSelect" | "onAddGroup" | "onCollapseProject" | "onEditProject" | "onDeleteProject" | "onPin" | "onEdit" | "onDelete"> {
  project: Project;
  groups: Group[];
}

interface BotEntryProps extends Pick<SidebarProps, "selected" | "page" | "onSelect" | "onCollapseAgent" | "onCreateBotChat" | "onEditBot" | "onPin" | "onEdit" | "onDelete"> {
  agentId: string;
  agent: AgentProfile;
  groups: Group[];
}

function GroupStatusMark({ status }: { status: GroupJobStatus }) {
  if (status === "running") {
    return (
      <span
        className="ml-auto inline-flex shrink-0 items-center text-cobalt"
        data-group-status="running"
        role="status"
        aria-label={JOB_STATUS_LABEL[status]}
        title={JOB_STATUS_LABEL[status]}
      >
        <Spinner className="size-3.5" aria-hidden="true" />
      </span>
    );
  }
  if (status === "interrupted" || status === "retrying" || status === "waiting" || status === "queued") {
    const Icon = status === "interrupted" ? CirclePause : Clock;
    return <span className="ml-auto inline-flex shrink-0 text-muted-foreground" data-group-status={status}
      role="status" aria-label={JOB_STATUS_LABEL[status]} title={JOB_STATUS_LABEL[status]}>
      <Icon className="size-3.5" aria-hidden="true" />
    </span>;
  }
  if (status === "failed") {
    return (
      <span
        className="ml-auto inline-flex shrink-0 items-center text-destructive"
        data-group-status="failed"
        role="status"
        aria-label="执行失败"
        title="执行失败"
      >
        <CircleAlert className="size-3.5" aria-hidden="true" />
      </span>
    );
  }
  return null;
}

function GroupEntry({ group, current, onSelect, onPin, onEdit, onDelete }: GroupEntryProps) {
  const [contextOpen, setContextOpen] = useState(false);
  const row = useRef<HTMLButtonElement>(null);
  const more = useRef<HTMLButtonElement>(null);
  const openingDialog = useRef(false);
  const menuLabel = `${group.name}的操作`;
  const PinIcon = group.pinnedAt ? PinOff : Pin;
  const status = groupJobStatus(group.jobs);
  const worktreeLabel = groupWorktreeLabel(group);

  function menuItems(Item: typeof DropdownMenuItem, trigger: RefObject<HTMLButtonElement | null>) {
    function openDialog(action: GroupAction) {
      if (!trigger.current) return;
      openingDialog.current = true;
      action(group, trigger.current);
    }
    const isBotChat = group.botId != null;
    const itemLabel = isBotChat ? "会话" : "群组";
    return (
      <>
        <Item onSelect={() => onPin(group.id)}><PinIcon aria-hidden="true" />{group.pinnedAt ? "取消置顶" : `置顶${itemLabel}`}</Item>
        <Item onSelect={() => openDialog(onEdit)}><Pencil aria-hidden="true" />{`编辑${itemLabel}`}</Item>
        <Item variant="destructive" onSelect={() => openDialog(onDelete)}><Trash2 aria-hidden="true" />{`删除${itemLabel}`}</Item>
      </>
    );
  }

  function onCloseAutoFocus(event: Event) {
    if (openingDialog.current) {
      event.preventDefault();
      openingDialog.current = false;
    }
  }

  return (
    <ContextMenu open={contextOpen} modal={false} onOpenChange={(open) => {
      if (open) row.current?.focus({ preventScroll: true });
      setContextOpen(open);
    }}>
      <ContextMenuTrigger asChild>
        <SidebarMenuItem>
          <Button type="button" ref={row} variant="ghost" className="h-auto min-h-10 w-full min-w-0 justify-start gap-2 rounded-nav px-2 py-1 pr-10 text-body-sm font-medium hover:bg-sidebar-accent aria-current:bg-sidebar-accent aria-current:text-sidebar-accent-foreground aria-current:hover:bg-sidebar-accent" aria-current={current || undefined}
            onClick={() => onSelect(group.id)}>
            {group.pinnedAt != null && <Pin className="size-3.5 shrink-0 text-muted-foreground" role="img" aria-label="已置顶" />}
            {worktreeLabel && (
              <span className="inline-flex shrink-0 text-muted-foreground" title={`Worktree: ${worktreeLabel}`}>
                <GitBranch className="size-3.5" aria-hidden="true" />
              </span>
            )}
            <span className="truncate">{group.name}</span>
            <GroupStatusMark status={status} />
          </Button>
          <DropdownMenu modal={false}>
            <DropdownMenuTrigger asChild>
              <Button type="button" ref={more} variant="ghost" size="icon-sm" className="absolute top-1/2 right-1 size-8 -translate-y-1/2 opacity-0 group-hover/menu-item:opacity-100 group-focus-within/menu-item:opacity-100 aria-expanded:opacity-100 pointer-coarse:opacity-100" aria-label={menuLabel}>
                <Ellipsis aria-hidden="true" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" collisionPadding={6} loop onCloseAutoFocus={onCloseAutoFocus}>
              {menuItems(DropdownMenuItem, more)}
            </DropdownMenuContent>
          </DropdownMenu>
        </SidebarMenuItem>
      </ContextMenuTrigger>
      <ContextMenuContent aria-label={menuLabel} collisionPadding={6} loop onCloseAutoFocus={onCloseAutoFocus}>
        {menuItems(ContextMenuItem, row)}
      </ContextMenuContent>
    </ContextMenu>
  );
}

function ProjectEntry({ project, groups, selected, page, onSelect, onAddGroup, onCollapseProject, onEditProject, onDeleteProject, onPin, onEdit, onDelete }: ProjectEntryProps) {
  const [contextOpen, setContextOpen] = useState(false);
  const row = useRef<HTMLButtonElement>(null);
  const openingDialog = useRef(false);
  const expanded = !project.collapsed;
  const menuLabel = `${project.name}的操作`;
  const collapsedStatus = !expanded ? groupJobStatus(groups.flatMap((group) => group.jobs)) : null;

  function openDialog(action: (project: Project, trigger: HTMLButtonElement) => void) {
    if (!row.current) return;
    openingDialog.current = true;
    action(project, row.current);
  }

  function onCloseAutoFocus(event: Event) {
    if (openingDialog.current) {
      event.preventDefault();
      openingDialog.current = false;
    }
  }

  return (
    <ContextMenu open={contextOpen} modal={false} onOpenChange={(open) => {
      if (open) row.current?.focus({ preventScroll: true });
      setContextOpen(open);
    }}>
      <SidebarMenuItem>
        <Collapsible open={expanded} onOpenChange={(open) => onCollapseProject(project.id, !open)}>
          <ContextMenuTrigger asChild>
            <div className="group/project grid grid-cols-[minmax(0,1fr)_auto] items-center">
              <CollapsibleTrigger asChild>
                <Button type="button" ref={row} variant="ghost" className="group/folder h-10 min-w-0 justify-start gap-2 rounded-nav px-2 py-1 text-left text-body-sm" data-project-id={project.id}
                  aria-label={`${expanded ? "收起" : "展开"}项目 ${project.name}`}>
                  <ChevronRight aria-hidden="true" className="size-3.5 shrink-0 transition-transform group-data-[state=open]/folder:rotate-90" />
                  {expanded ? <FolderOpen aria-hidden="true" className="shrink-0" /> : <Folder aria-hidden="true" className="shrink-0" />}
                  <strong className="truncate font-medium">{project.name}</strong>
                  <GroupStatusMark status={collapsedStatus} />
                </Button>
              </CollapsibleTrigger>
              <Button type="button" variant="ghost" size="icon-sm" className="size-8 opacity-0 group-hover/project:opacity-100 group-focus-within/project:opacity-100 pointer-coarse:opacity-100" aria-label={`在${project.name}中新建群组`}
                onClick={(event) => onAddGroup(project.id, event.currentTarget)}><Plus aria-hidden="true" /></Button>
            </div>
          </ContextMenuTrigger>
          <CollapsibleContent>
            {groups.length > 0 && (
              <SidebarMenu className="my-1 ml-5 w-auto gap-1 border-l border-separator pl-1">
                {groups.map((group) => (
                  <GroupEntry key={group.id} group={group}
                    current={page === "chat" && selected === group.id} onSelect={onSelect} onPin={onPin} onEdit={onEdit} onDelete={onDelete} />
                ))}
              </SidebarMenu>
            )}
          </CollapsibleContent>
        </Collapsible>
      </SidebarMenuItem>
      <ContextMenuContent aria-label={menuLabel} collisionPadding={6} loop onCloseAutoFocus={onCloseAutoFocus}>
        <ContextMenuItem onSelect={() => openDialog(onEditProject)}><Pencil aria-hidden="true" />编辑项目</ContextMenuItem>
        <ContextMenuItem variant="destructive" onSelect={() => openDialog(onDeleteProject)}><Trash2 aria-hidden="true" />删除项目</ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}

function BotEntry({ agentId, agent, groups, selected, page, onSelect, onCollapseAgent, onCreateBotChat, onEditBot, onPin, onEdit, onDelete }: BotEntryProps) {
  const [contextOpen, setContextOpen] = useState(false);
  const row = useRef<HTMLButtonElement>(null);
  const openingDialog = useRef(false);
  const expanded = !agent.collapsed;
  const menuLabel = `${agent.name}的操作`;
  const collapsedStatus = !expanded ? groupJobStatus(groups.flatMap((group) => group.jobs)) : null;

  function openEditDialog() {
    if (!row.current) return;
    openingDialog.current = true;
    onEditBot(agentId, row.current);
  }

  function onCloseAutoFocus(event: Event) {
    if (openingDialog.current) {
      event.preventDefault();
      openingDialog.current = false;
    }
  }

  return (
    <ContextMenu open={contextOpen} modal={false} onOpenChange={(open) => {
      if (open) row.current?.focus({ preventScroll: true });
      setContextOpen(open);
    }}>
      <SidebarMenuItem>
        <Collapsible open={expanded} onOpenChange={(open) => onCollapseAgent(agentId, !open)}>
          <ContextMenuTrigger asChild>
            <div className="group/bot-row grid grid-cols-[minmax(0,1fr)_auto] items-center">
              <CollapsibleTrigger asChild>
                <Button type="button" ref={row} variant="ghost" className="group/bot h-10 min-w-0 justify-start gap-2 rounded-nav px-2 py-1 text-left text-body-sm" data-bot-id={agentId}
                  aria-label={`${expanded ? "收起" : "展开"} Bot ${agent.name}`}>
                  <ChevronRight aria-hidden="true" className="size-3.5 shrink-0 transition-transform group-data-[state=open]/bot:rotate-90" />
                  <Avatar avatar={agent.avatar} className="size-5 shrink-0 [&>svg]:size-3" />
                  <strong className="truncate font-medium">{agent.name}</strong>
                  <GroupStatusMark status={collapsedStatus} />
                </Button>
              </CollapsibleTrigger>
              <Button type="button" variant="ghost" size="icon-sm" className="size-8 opacity-0 group-hover/bot-row:opacity-100 group-focus-within/bot-row:opacity-100 pointer-coarse:opacity-100" aria-label={`与${agent.name}新建会话`}
                onClick={() => onCreateBotChat(agentId)}><Plus aria-hidden="true" /></Button>
            </div>
          </ContextMenuTrigger>
          <CollapsibleContent>
            {groups.length > 0 && (
              <SidebarMenu className="my-1 ml-5 w-auto gap-1 border-l border-separator pl-1">
                {groups.map((group) => (
                  <GroupEntry key={group.id} group={group}
                    current={page === "chat" && selected === group.id} onSelect={onSelect} onPin={onPin} onEdit={onEdit} onDelete={onDelete} />
                ))}
              </SidebarMenu>
            )}
          </CollapsibleContent>
        </Collapsible>
      </SidebarMenuItem>
      <ContextMenuContent aria-label={menuLabel} collisionPadding={6} loop onCloseAutoFocus={onCloseAutoFocus}>
        <ContextMenuItem onSelect={openEditDialog}><Pencil aria-hidden="true" />编辑 Bot</ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}

export function Sidebar({ projects, groups, agents, onLocateJob, selected, page, updateAvailable, updateVersion, updateBusy, onInstallUpdate, onSelect, onSearch, onCreateProject, onCreateBot, onEditBot, onAddGroup, onCollapseProject, onCollapseAgent, onCreateBotChat, onEditProject, onDeleteProject, onPin, onEdit, onDelete, onNavigate }: SidebarProps) {
  const bots = agentsInOrder(agents).filter(([id, agent]) => id !== "assistant" && agent.enabled !== false);
  const interrupted = groups.flatMap((group) =>
    group.jobs.filter((job) => job.status === "interrupted").map((job) => ({ group, job })),
  );
  const isMac = navigator.userAgent.includes("Macintosh");
  const nativeMacWindow = isTauri() && isMac;
  const searchTitle = `搜索项目、群组或消息 (${isMac ? "⌘K" : "Ctrl+K"})`;
  return (
    <div className="sidebar-navigation flex h-full min-h-0 select-none flex-col">
      <SidebarHeader className="gap-0 p-0">
        {nativeMacWindow && <div data-tauri-drag-region data-window-controls aria-hidden="true"
          className="h-11 shrink-0 select-none in-data-[navigation=sheet]:hidden" />}
        <div data-tauri-drag-region="deep" className="flex min-h-[72px] items-center justify-between gap-2 px-4 in-data-[navigation=sheet]:pr-14">
          <div className="flex min-w-0 items-center gap-2">
            <span className="grid size-7 place-items-center rounded-sm bg-deep-iris text-white [&>svg]:size-[18px]"><MessagesSquare aria-hidden="true" /></span>
            <span className="font-display text-subheading font-medium">AgentGroup</span>
          </div>
          <Button type="button" variant="ghost" size="icon-sm"
            aria-label="搜索项目、群组或消息" title={searchTitle} aria-haspopup="dialog"
            onClick={(event) => onSearch(event.currentTarget)}>
            <Search aria-hidden="true" />
          </Button>
        </div>
        {interrupted.length > 0 && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button type="button" variant="ghost" className="mx-4 h-9 justify-start gap-2 px-2 text-sm">
                <CirclePause aria-hidden="true" />已中断
                <span className="ml-auto tabular-nums text-muted-foreground">{interrupted.length}</span>
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="start" className="w-64 max-w-[calc(100vw-2rem)]">
              {interrupted.map(({ group, job }) => (
                <DropdownMenuItem key={job.id} onSelect={() => onLocateJob(group, job.id)}>
                  <span className="min-w-0 flex-1 truncate">{group.name}</span>
                  <span className="max-w-28 truncate text-muted-foreground">{agents[job.agentId]?.name}</span>
                </DropdownMenuItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
        )}
        <div className="mx-4 mt-2 flex min-h-9 items-center justify-between gap-2 pl-2">
          <h2 className="font-sans text-body-sm font-semibold">项目</h2>
          <Button type="button" variant="ghost" size="icon-sm" aria-label="新建项目"
            onClick={(event) => onCreateProject(event.currentTarget)}><Plus aria-hidden="true" /></Button>
        </div>
      </SidebarHeader>
      <SidebarContent className="gap-0 overflow-hidden">
        <ScrollArea className="min-h-0 flex-1">
          <nav className="px-3 pt-1 pb-2" aria-label="项目">
            <SidebarMenu>
              {projects.map((project) => (
                <ProjectEntry key={project.id} project={project} groups={groups.filter((group) => group.projectId === project.id)}
                  selected={selected} page={page} onSelect={onSelect} onAddGroup={onAddGroup} onCollapseProject={onCollapseProject}
                  onEditProject={onEditProject} onDeleteProject={onDeleteProject} onPin={onPin} onEdit={onEdit} onDelete={onDelete} />
              ))}
            </SidebarMenu>
            {!projects.length && <Empty className="p-3 md:p-3"><EmptyDescription>暂无项目</EmptyDescription></Empty>}
          </nav>
          <div className="mx-4 mt-2 flex min-h-9 items-center justify-between gap-2 pl-2">
            <h2 className="font-sans text-body-sm font-semibold">Bot</h2>
            <Button type="button" variant="ghost" size="icon-sm" aria-label="新增 Bot"
              onClick={(event) => onCreateBot(event.currentTarget)}><Plus aria-hidden="true" /></Button>
          </div>
          <nav className="px-3 pt-1 pb-4" aria-label="Bot">
            <SidebarMenu>
              {bots.map(([agentId, agent]) => (
                <BotEntry key={agentId} agentId={agentId} agent={agent}
                  groups={groups.filter((group) => group.botId === agentId)}
                  selected={selected} page={page} onSelect={onSelect}
                  onCollapseAgent={onCollapseAgent} onCreateBotChat={onCreateBotChat} onEditBot={onEditBot}
                  onPin={onPin} onEdit={onEdit} onDelete={onDelete} />
              ))}
            </SidebarMenu>
            {!bots.length && <Empty className="p-3 md:p-3"><EmptyDescription>暂无 Bot</EmptyDescription></Empty>}
          </nav>
        </ScrollArea>
      </SidebarContent>
      <SidebarFooter className="shrink-0 border-t border-separator p-3">
        <nav aria-label="应用导航">
          <SidebarMenu>
            <SidebarMenuItem>
              <Button type="button" variant="ghost" size="sm" className="w-full justify-start rounded-nav hover:bg-sidebar-accent aria-[current=page]:bg-sidebar-accent aria-[current=page]:text-sidebar-accent-foreground aria-[current=page]:hover:bg-sidebar-accent" aria-current={page === "members" ? "page" : undefined}
                onClick={() => onNavigate("members")}><Bot aria-hidden="true" />Bot管理</Button>
            </SidebarMenuItem>
            <SidebarMenuItem className="flex items-center gap-1">
              <Button type="button" variant="ghost" size="sm" className="min-w-0 flex-1 justify-start rounded-nav hover:bg-sidebar-accent aria-[current=page]:bg-sidebar-accent aria-[current=page]:text-sidebar-accent-foreground aria-[current=page]:hover:bg-sidebar-accent" aria-current={page === "settings" ? "page" : undefined}
                onClick={() => onNavigate("settings")}><Settings aria-hidden="true" />设置</Button>
              {updateAvailable && (
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  className="size-8 shrink-0 rounded-nav text-cobalt hover:bg-sidebar-accent hover:text-cobalt"
                  disabled={updateBusy}
                  aria-label={updateBusy ? "正在更新" : (updateVersion ? `下载更新 ${updateVersion}` : "下载更新")}
                  title={updateBusy ? "正在更新" : (updateVersion ? `下载更新 ${updateVersion}` : "下载更新")}
                  onClick={() => (onInstallUpdate ? onInstallUpdate() : onNavigate("settings"))}
                >
                  {updateBusy ? <Spinner className="size-4" aria-hidden="true" /> : <Download className="size-4" aria-hidden="true" />}
                </Button>
              )}
            </SidebarMenuItem>
          </SidebarMenu>
        </nav>
      </SidebarFooter>
    </div>
  );
}
