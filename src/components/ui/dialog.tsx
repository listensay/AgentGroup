import type { ComponentProps } from "react";
import { X } from "lucide-react";
import { Dialog as DialogPrimitive } from "radix-ui";

import { cn } from "@/lib/utils";
import { Button } from "./button";

const Dialog = DialogPrimitive.Root;
const DialogClose = DialogPrimitive.Close;
const DialogTitle = DialogPrimitive.Title;

const dialogAnimation = "duration-200 data-[state=open]:animate-in data-[state=open]:ease-out data-[state=closed]:animate-out data-[state=closed]:ease-in";
const dialogFade = "data-[state=open]:fade-in-0 data-[state=closed]:fade-out-0";
const dialogOverlayStyles = cn("fixed inset-0 z-50 bg-black/50", dialogAnimation, dialogFade);

function DialogOverlay({ className, ...props }: ComponentProps<typeof DialogPrimitive.Overlay>) {
  return <DialogPrimitive.Overlay data-slot="dialog-overlay" className={cn(dialogOverlayStyles, className)} {...props} />;
}

const dialogContentStyles = cn(
  "fixed left-1/2 top-1/2 z-50 flex max-h-[calc(100dvh-2rem)] w-[calc(100%-2rem)] max-w-lg -translate-x-1/2 -translate-y-1/2 flex-col gap-5 overflow-hidden rounded-cards border border-separator bg-popover p-5 text-popover-foreground outline-none sm:p-6",
  dialogAnimation, dialogFade, "data-[state=open]:zoom-in-95 data-[state=closed]:zoom-out-95",
);

function DialogContent({ className, children, bodyClassName, showCloseButton = true, ...props }: ComponentProps<typeof DialogPrimitive.Content> & { bodyClassName?: string; showCloseButton?: boolean }) {
  return (
    <DialogPrimitive.Portal>
      <DialogOverlay />
      <DialogPrimitive.Content data-slot="dialog-content" className={cn(dialogContentStyles, className)} {...props}>
        <div className={cn("flex min-h-0 flex-auto flex-col gap-5 overflow-x-hidden overflow-y-auto overscroll-contain [&>form]:shrink-0 [&>[data-slot=dialog-header]]:shrink-0", bodyClassName)}>
          {children}
        </div>
        {showCloseButton && (
          <DialogClose asChild>
            <Button type="button" variant="ghost" size="icon-sm" className="absolute right-3 top-4" aria-label="关闭">
              <X aria-hidden="true" />
            </Button>
          </DialogClose>
        )}
      </DialogPrimitive.Content>
    </DialogPrimitive.Portal>
  );
}

function DialogHeader({ className, ...props }: ComponentProps<"div">) {
  return <div data-slot="dialog-header" className={cn("flex flex-col gap-2 pr-9 text-left", className)} {...props} />;
}

function DialogFooter({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="dialog-footer"
      className={cn("flex flex-col-reverse gap-2 sm:flex-row sm:justify-end [&>button]:h-8 [&>button]:px-3 [&>button]:py-1", className)}
      {...props}
    />
  );
}

export { Dialog, DialogClose, DialogContent, DialogFooter, DialogHeader, DialogOverlay, DialogTitle, dialogAnimation, dialogContentStyles, dialogOverlayStyles };
