import { AtSign } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Spinner } from "@/components/ui/spinner";
import { SELF_NAME, type AgentCatalog, type AgentId, type Group } from "@/lib/chat";
import { CliIdentity, MemberIdentity } from "./identity";

interface DetailsProps {
  group: Group;
  agents: AgentCatalog;
  onMention: (id: AgentId) => void;
}

export function GroupDetails({ group, agents, onMention }: DetailsProps) {
  const running = new Set(group.jobs.filter((job) => job.status === "running").map((job) => job.agentId));
  return (
    <ScrollArea className="h-full min-h-0">
      <div className="space-y-6 px-4 py-6 xl:px-6">
        {group.topic && <section aria-label="群组需求" className="grid gap-2">
          <h2 className="font-sans text-body font-semibold">群组需求</h2>
          <p className="text-body-sm leading-relaxed whitespace-pre-wrap wrap-anywhere">{group.topic}</p>
        </section>}
        <section aria-label="群组成员">
          <div className="flex items-center justify-between gap-2">
            <h2 className="font-sans text-body font-semibold">群组成员</h2>
            <Badge variant="secondary">{group.members.length + 1}</Badge>
          </div>
          <ul className="-mx-1.5 mt-3 grid gap-1">
            {group.members.map((id) => (
              <li key={id}>
                <Button
                  type="button" variant="ghost" className="group/person h-auto w-full justify-start gap-2.5 rounded-nav px-1.5 py-2 whitespace-normal"
                  onClick={() => onMention(id)}
                  aria-label={`提及 ${agents[id].name}`}
                >
                  <MemberIdentity name={agents[id].name} role={<CliIdentity cli={agents[id].cli} />} />
                  {running.has(id)
                    ? <Spinner className="ml-auto size-4 text-muted-foreground" aria-label={`${agents[id].name}执行中`} />
                    : <AtSign className="ml-auto size-4 text-muted-foreground opacity-0 group-hover/person:opacity-100 group-focus-visible/person:opacity-100" aria-hidden="true" />}
                </Button>
              </li>
            ))}
            <li className="flex items-center gap-2.5 px-1.5 py-2">
              <MemberIdentity own name={SELF_NAME} role="群组发起人" />
            </li>
          </ul>
        </section>
      </div>
    </ScrollArea>
  );
}
