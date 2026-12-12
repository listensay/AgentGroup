import type { ComponentProps } from "react";

import { cn } from "@/lib/utils";
import { textFieldStyles } from "./input";

function Textarea({ className, ...props }: ComponentProps<"textarea">) {
  return (
    <textarea
      data-slot="textarea"
      className={cn(textFieldStyles, "block resize-y appearance-none", className)}
      {...props}
    />
  );
}

export { Textarea };
