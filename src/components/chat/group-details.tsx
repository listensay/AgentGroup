import { AtSign, Plus } from "lucide-react";

import { Button } from "@/components/ui/button";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Spinner } from "@/components/ui/spinner";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { type AgentCatalog, type AgentId, type Group } from "@/lib/chat";
import { MemberIdentity } from "./identity";

interface DetailsProps {
  group: Group;
  agents: AgentCatalog;
  onMention: (id: AgentId) => void;
  onAddMembers: (trigger: HTMLButtonElement) => void;
}

export function GroupDetails({ group, agents, onMention, onAddMembers }: DetailsProps) {
  const running = new Set(group.jobs.filter((job) => job.status === "running").map((job) => job.agentId));
  return (
    <ScrollArea className="h-full min-h-0 select-none">
      <div className="space-y-6 px-4 py-6 pt-4 xl:px-6">
        <section aria-label="群组 Bot">
          <div className="flex items-center justify-between gap-2">
            <h2 className="font-sans text-[14px] font-semibold">群组 Bot</h2>
            <Tooltip>
              <TooltipTrigger asChild>
                <Button type="button" variant="ghost" size="icon-sm" aria-label="添加 Bot"
                  onClick={(event) => onAddMembers(event.currentTarget)}><Plus aria-hidden="true" /></Button>
              </TooltipTrigger>
              <TooltipContent>添加 Bot</TooltipContent>
            </Tooltip>
          </div>
          <ul className="-mx-1.5 mt-3 grid gap-1 [&_strong]:text-[14px]">
            {group.members.map((id) => (
              <li key={id}>
                <Button
                  type="button" variant="ghost" className="group/person h-auto w-full justify-start gap-2.5 rounded-nav px-1.5 py-2 whitespace-normal"
                  onClick={() => onMention(id)}
                  aria-label={`提及 ${agents[id].name}`}
                >
                  <MemberIdentity name={agents[id].name} role={agents[id].model || agents[id].defaultModel || "默认模型"} avatar={agents[id].avatar} />
                  {running.has(id)
                    ? <Spinner className="ml-auto size-4 text-muted-foreground" aria-label={`${agents[id].name}执行中`} />
                    : <AtSign className="ml-auto size-4 text-muted-foreground opacity-0 group-hover/person:opacity-100 group-focus-visible/person:opacity-100" aria-hidden="true" />}
                </Button>
              </li>
            ))}
          </ul>
        </section>
      </div>
    </ScrollArea>
  );
}
