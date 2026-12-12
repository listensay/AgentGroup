import type { ReactNode } from "react";

export function PageHeader({ title, navigation, icon, children }: {
  title: string; navigation?: ReactNode; icon?: ReactNode; children?: ReactNode;
}) {
  return (
    <header className="col-start-1 flex min-h-20 min-w-0 items-center gap-3 border-b border-separator bg-card/50 px-inset py-3 max-[760px]:min-h-16">
      {navigation}{icon}
      <h1 className="min-w-0 truncate text-heading font-medium">{title}</h1>
      {children}
    </header>
  );
}
