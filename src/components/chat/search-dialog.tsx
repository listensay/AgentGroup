import { Folder, Search } from "lucide-react";

import { Command, CommandDialog, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from "@/components/ui/command";
import type { Group, Project } from "@/lib/chat";
import { GroupMark } from "./identity";

export function SearchDialog({ open, projects, groups, onDismiss, onCloseAutoFocus, onSelectGroup, onSelectProject }: {
  open: boolean;
  projects: Project[];
  groups: Group[];
  onDismiss: () => void;
  onCloseAutoFocus: (event: Event) => void;
  onSelectGroup: (group: Group) => void;
  onSelectProject: (project: Project) => void;
}) {
  const projectNames = new Map(projects.map((project) => [project.id, project.name]));

  return (
    <CommandDialog open={open} title="搜索项目或群组" onOpenChange={(next) => { if (!next) onDismiss(); }} onCloseAutoFocus={onCloseAutoFocus}>
      <Command label="搜索项目或群组" loop>
        <div className="flex min-h-16 shrink-0 items-center gap-3 border-b border-separator pr-14 pl-5 text-muted-foreground [&>svg]:size-[18px]">
          <Search aria-hidden="true" />
          <CommandInput className="h-12 w-full min-w-0 bg-transparent text-body-sm text-foreground outline-none" aria-label="搜索项目或群组" placeholder="搜索项目或群组" />
        </div>
        <CommandList label="搜索结果" className="min-h-0 max-h-[min(360px,calc(100dvh-98px))] overscroll-contain p-1.5">
          <CommandEmpty>未找到结果</CommandEmpty>
          <CommandGroup heading="项目">
            {projects.map((project) => (
              <CommandItem className="min-h-11 cursor-pointer gap-3 px-2.5 py-2" key={project.id} value={`project:${project.id}`} keywords={[project.name]} onSelect={() => onSelectProject(project)}>
                <span className="grid size-8 shrink-0 place-items-center"><Folder aria-hidden="true" /></span>
                <span className="flex min-w-0 flex-col gap-0.5 [&>strong]:truncate [&>strong]:font-medium"><strong>{project.name}</strong></span>
              </CommandItem>
            ))}
          </CommandGroup>
          <CommandGroup heading="群组">
            {groups.map((group) => (
              <CommandItem className="min-h-11 cursor-pointer gap-3 px-2.5 py-2" key={group.id} value={`group:${group.id}`} keywords={[group.name, projectNames.get(group.projectId) ?? ""]} onSelect={() => onSelectGroup(group)}>
                <GroupMark />
                <span className="flex min-w-0 flex-col gap-0.5 [&>strong]:truncate [&>strong]:font-medium"><strong>{group.name}</strong><small className="truncate text-caption text-muted-foreground">{projectNames.get(group.projectId)}</small></span>
              </CommandItem>
            ))}
          </CommandGroup>
        </CommandList>
      </Command>
    </CommandDialog>
  );
}
