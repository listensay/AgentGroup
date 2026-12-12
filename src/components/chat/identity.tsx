import type { ReactNode } from "react";
import { Bot, MessagesSquare, Terminal } from "lucide-react";
import { Avatar as AvatarRoot, AvatarFallback, AvatarImage } from "@/components/ui/avatar";
import { avatarUrl } from "@/lib/avatars";
import { SELF_NAME } from "@/lib/chat";
import { cliName, type CliId } from "@/lib/cli";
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

export function CliIdentity({ cli }: { cli: CliId }) {
  return <span className="inline-flex min-w-0 items-center gap-1.5"><Terminal aria-hidden="true" className="size-3.5" />{cliName(cli)}</span>;
}

export function MemberIdentity({ own, name, role, avatar }: { own?: boolean; name: string; role: ReactNode; avatar?: number | null }) {
  return (
    <><Avatar own={own} avatar={avatar} /><span className="flex min-w-0 flex-col gap-0.5 text-left wrap-anywhere">
      <strong className="text-body-sm font-semibold">{name}</strong>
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
