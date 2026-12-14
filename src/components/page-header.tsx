import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

export function PageHeader({ title, navigation, icon, children, compact = false }: {
  title: string; navigation?: ReactNode; icon?: ReactNode; children?: ReactNode; compact?: boolean;
}) {
  return (
    <header data-tauri-drag-region="deep" className={cn("col-start-1 flex min-w-0 select-none items-center gap-3 border-b border-separator px-inset", compact
      ? "min-h-14 bg-background py-2" : "min-h-20 bg-card/50 py-3 max-[760px]:min-h-16")}>
      {navigation}{icon}
      <h1 className={cn("min-w-0 truncate font-medium", compact ? "text-base" : "text-heading")}>{title}</h1>
      {children}
    </header>
  );
}
