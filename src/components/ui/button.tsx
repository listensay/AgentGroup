import * as React from "react";
import { Slot } from "@radix-ui/react-slot";
import { cva, type VariantProps } from "class-variance-authority";

import { cn } from "@/lib/utils";

const buttonVariants = cva(
  "inline-flex shrink-0 items-center justify-center gap-2 whitespace-nowrap rounded-buttons border-[1.5px] leading-snug font-semibold tracking-[0.01em] transition-[color,background-color,border-color,opacity] duration-150 outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-4 focus-visible:outline-ring disabled:pointer-events-none disabled:opacity-50 aria-invalid:border-destructive aria-invalid:outline-destructive [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
  {
    variants: {
      variant: {
        default:
          "border-transparent bg-primary text-primary-foreground hover:bg-blue-800 active:bg-blue-900",
        destructive:
          "border-destructive text-destructive hover:bg-destructive/10 focus-visible:outline-destructive",
        outline:
          "border-border bg-transparent text-foreground hover:bg-interaction-hover",
        cancel:
          "border-border bg-transparent text-foreground hover:bg-interaction-hover/30",
        secondary:
          "border-input bg-transparent text-muted-foreground hover:bg-interaction-hover hover:text-secondary-foreground",
        ghost:
          "border-transparent text-foreground hover:bg-interaction-hover hover:text-secondary-foreground",
        link: "border-transparent text-foreground underline-offset-4 hover:underline",
      },
      size: {
        default: "h-12 px-6 py-3",
        xs: "h-7 gap-1 px-2.5 text-caption font-medium [&_svg:not([class*='size-'])]:size-3.5",
        sm: "h-10 gap-1.5 px-4 py-2",
        lg: "h-14 px-8 py-4",
        icon: "size-12",
        "icon-sm": "size-9 p-0",
      },
    },
    defaultVariants: {
      variant: "default",
      size: "default",
    },
  },
);

function Button({
  className,
  variant,
  size,
  asChild = false,
  ...props
}: React.ComponentProps<"button"> &
  VariantProps<typeof buttonVariants> & {
    asChild?: boolean;
  }) {
  const Comp = asChild ? Slot : "button";

  return (
    <Comp
      data-slot="button"
      className={cn(buttonVariants({ variant, size, className }))}
      {...props}
    />
  );
}

export { Button, buttonVariants };
