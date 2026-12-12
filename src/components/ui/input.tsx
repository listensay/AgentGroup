import * as React from "react";

import { cn } from "@/lib/utils";

const textFieldStyles = [
  "w-full min-w-0 rounded-buttons border border-input bg-input-surface px-4 py-3",
  "text-base leading-snug text-foreground placeholder:text-muted-foreground",
  "outline-none transition-[color,background-color,border-color] duration-150 focus:border-ring aria-invalid:border-destructive",
  "disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50",
];

function Input({ className, type, ...props }: React.ComponentProps<"input">) {
  return (
    <input
      type={type}
      data-slot="input"
      className={cn(
        textFieldStyles,
        "flex h-12 file:inline-flex file:h-6 file:border-0 file:bg-transparent file:text-sm file:font-medium file:text-foreground",
        className,
      )}
      {...props}
    />
  );
}

export { Input, textFieldStyles };
