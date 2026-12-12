import type { ComponentProps } from "react";
import { AlertDialog as AlertDialogPrimitive } from "radix-ui";

import { cn } from "@/lib/utils";
import { Button } from "./button";
import { dialogContentStyles, dialogOverlayStyles } from "./dialog";

const AlertDialog = AlertDialogPrimitive.Root;
const AlertDialogTitle = AlertDialogPrimitive.Title;
const AlertDialogDescription = AlertDialogPrimitive.Description;

function AlertDialogContent({ className, onBackdropClick, ...props }: ComponentProps<typeof AlertDialogPrimitive.Content> & {
  onBackdropClick?: () => void;
}) {
  return (
    <AlertDialogPrimitive.Portal>
      <AlertDialogPrimitive.Overlay data-slot="alert-dialog-overlay" className={dialogOverlayStyles} onClick={onBackdropClick} />
      <AlertDialogPrimitive.Content data-slot="alert-dialog-content" className={cn(dialogContentStyles, className)} {...props} />
    </AlertDialogPrimitive.Portal>
  );
}

function AlertDialogAction({ variant = "default", size, ...props }: ComponentProps<typeof AlertDialogPrimitive.Action> &
  Pick<ComponentProps<typeof Button>, "variant" | "size">) {
  return <Button asChild variant={variant} size={size}><AlertDialogPrimitive.Action {...props} /></Button>;
}

function AlertDialogCancel({ variant = "outline", size, ...props }: ComponentProps<typeof AlertDialogPrimitive.Cancel> &
  Pick<ComponentProps<typeof Button>, "variant" | "size">) {
  return <Button asChild variant={variant} size={size}><AlertDialogPrimitive.Cancel {...props} /></Button>;
}

export { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogTitle };
