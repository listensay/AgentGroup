import type { ReactNode } from "react";
import antigravityIcon from "@lobehub/icons-static-svg/icons/antigravity-color.svg";
import claudeCodeIcon from "@lobehub/icons-static-svg/icons/claudecode-color.svg";
import codexIcon from "@lobehub/icons-static-svg/icons/codex-color.svg";
import { Bot, MessagesSquare, Terminal } from "lucide-react";
import { Avatar as AvatarRoot, AvatarFallback, AvatarImage } from "@/components/ui/avatar";
import { avatarUrl } from "@/lib/avatars";
import { SELF_NAME, type AgentProfile } from "@/lib/chat";
import { useCliName, type CliId } from "@/lib/cli";
import { cn } from "@/lib/utils";

export function Avatar({ own = false, avatar, className }: { own?: boolean; avatar?: number | null; className?: string }) {
  const src = own ? undefined : avatarUrl(avatar);
  return (
    <AvatarRoot aria-hidden="true" className={cn("size-9 border border-separator bg-accent text-accent-foreground", own && "bg-background", className)}>
      {src && <AvatarImage src={src} alt="" />}
      <AvatarFallback>{own ? SELF_NAME : <Bot className="size-5" />}</AvatarFallback>
    </AvatarRoot>
  );
}

const cliIcons: Record<CliId, string> = {
  codex: codexIcon,
  claude: claudeCodeIcon,
  agy: antigravityIcon,
};

export function CliIdentity({ cli, model }: Pick<AgentProfile, "cli" | "model">) {
  const cliName = useCliName();
  const icon = cliIcons[cli];
  return (
    <div className="flex items-center gap-2.5">
      {icon ? <img src={icon} alt="" className="size-6 shrink-0" /> : <Terminal aria-hidden="true" className="size-6 shrink-0" />}
      <div className="grid min-w-0 gap-1 whitespace-normal wrap-anywhere">
        <span>{cliName(cli)}</span>
        <small className="text-caption text-muted-foreground">{model ?? "CLI 默认"}</small>
      </div>
    </div>
  );
}

export function MemberIdentity({
  own,
  name,
  role,
  avatar,
  disabled,
}: {
  own?: boolean;
  name: string;
  role: ReactNode;
  avatar?: number | null;
  disabled?: boolean;
}) {
  return (
    <><Avatar own={own} avatar={avatar} className={disabled ? "grayscale opacity-60" : undefined} /><span className="flex min-w-0 flex-col gap-0.5 text-left wrap-anywhere">
      <strong className={cn("text-body-sm font-semibold", disabled && "text-muted-foreground line-through decoration-muted-foreground/60")}>{name}</strong>
      <small className="text-caption font-normal text-muted-foreground">{role}</small>
    </span></>
  );
}

export function GroupMark({ className }: { className?: string }) {
  return (
    <span aria-hidden="true" className={cn("grid size-8 shrink-0 place-items-center rounded-full border border-separator bg-accent text-accent-foreground", className)}>
      <MessagesSquare className="size-[55%]" />
    </span>
  );
}
