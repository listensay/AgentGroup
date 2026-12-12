import type { ComponentProps } from "react";
import { X } from "lucide-react";
import { Dialog as SheetPrimitive } from "radix-ui";

import { cn } from "@/lib/utils";
import { Button } from "./button";
import { DialogOverlay, dialogAnimation } from "./dialog";

const Sheet = SheetPrimitive.Root;
const SheetTrigger = SheetPrimitive.Trigger;
const SheetTitle = SheetPrimitive.Title;

function SheetContent({ className, side = "right", children, ...props }: ComponentProps<typeof SheetPrimitive.Content> & {
  side?: "left" | "right";
}) {
  return (
    <SheetPrimitive.Portal>
      <DialogOverlay />
      <SheetPrimitive.Content data-slot="sheet-content" data-side={side} className={cn(
        "fixed inset-y-0 z-50 flex h-dvh w-[min(19.375rem,92vw)] flex-col overflow-hidden border-separator bg-background text-foreground outline-none",
        dialogAnimation,
        side === "left"
          ? "left-0 border-r data-[state=open]:slide-in-from-left data-[state=closed]:slide-out-to-left"
          : "right-0 border-l data-[state=open]:slide-in-from-right data-[state=closed]:slide-out-to-right",
        className,
      )} {...props}>
        {children}
        <SheetPrimitive.Close asChild>
          <Button type="button" variant="ghost" size="icon-sm" className="absolute right-3 top-4" aria-label="关闭">
            <X aria-hidden="true" />
          </Button>
        </SheetPrimitive.Close>
      </SheetPrimitive.Content>
    </SheetPrimitive.Portal>
  );
}

export { Sheet, SheetContent, SheetTitle, SheetTrigger };
