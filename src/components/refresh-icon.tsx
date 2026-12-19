import { useEffect, useState } from "react";
import { RotateCw } from "lucide-react";

import { cn } from "@/lib/utils";

export function RefreshIcon({ spinning, className }: { spinning: boolean; className?: string }) {
  const [animating, setAnimating] = useState(spinning);

  useEffect(() => {
    if (spinning) setAnimating(true);
  }, [spinning]);

  return (
    <span
      aria-hidden="true"
      onAnimationIteration={() => {
        if (!spinning) setAnimating(false);
      }}
      className={cn(
        "inline-flex size-3.5 items-center justify-center origin-center will-change-transform",
        animating && "animate-refresh-spin",
        className,
      )}
    >
      <RotateCw className="size-3.5" />
    </span>
  );
}
