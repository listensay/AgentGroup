import * as React from "react";
import { Slot } from "@radix-ui/react-slot";
import { cva, type VariantProps } from "class-variance-authority";

import { cn } from "@/lib/utils";

const badgeVariants = cva(
  "inline-flex w-fit shrink-0 items-center justify-center gap-1.5 whitespace-nowrap rounded-tags border px-2.5 py-1 text-caption font-medium tracking-[0.05em] transition-[color,background-color,border-color] duration-150 outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-4 focus-visible:outline-ring aria-invalid:border-destructive aria-invalid:outline-destructive [&>svg]:pointer-events-none [&>svg]:size-3",
  {
    variants: {
      variant: {
        default:
          "border-border bg-secondary text-secondary-foreground [a&]:hover:bg-interaction-hover",
        secondary:
          "border-separator bg-secondary text-muted-foreground [a&]:hover:bg-interaction-hover",
        destructive:
          "border-destructive bg-transparent text-destructive [a&]:hover:bg-destructive/10 focus-visible:outline-destructive",
        outline:
          "border-border bg-transparent text-foreground [a&]:hover:bg-interaction-hover",
        pink: "border-specimen-pink-border bg-specimen-pink text-foreground",
        orange: "border-specimen-orange-border bg-specimen-orange text-foreground",
        green: "border-specimen-green-border bg-specimen-green text-foreground",
        blue: "border-specimen-blue-border bg-specimen-blue text-foreground",
        teal: "border-specimen-teal-border bg-specimen-teal text-foreground",
        purple: "border-specimen-purple-border bg-specimen-purple text-foreground",
      },
    },
    defaultVariants: {
      variant: "default",
    },
  },
);

function Badge({
  className,
  variant,
  asChild = false,
  ...props
}: React.ComponentProps<"span"> &
  VariantProps<typeof badgeVariants> & { asChild?: boolean }) {
  const Comp = asChild ? Slot : "span";

  return (
    <Comp
      data-slot="badge"
      className={cn(badgeVariants({ variant }), className)}
      {...props}
    />
  );
}

export { Badge, badgeVariants };
