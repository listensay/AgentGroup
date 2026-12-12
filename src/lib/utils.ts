import { clsx, type ClassValue } from "clsx";
import { extendTailwindMerge } from "tailwind-merge";

// Keep design-system type sizes distinct from text color utilities.
const mergeClasses = extendTailwindMerge({
  extend: {
    theme: {
      radius: ["nav", "tags", "cards", "buttons", "pills"],
      container: ["page"],
      spacing: ["section", "card", "element", "inset"],
      text: [
        "caption",
        "eyebrow",
        "body-sm",
        "body",
        "subheading",
        "heading-sm",
        "heading",
        "heading-lg",
        "display",
      ],
    },
  },
});

export function cn(...inputs: ClassValue[]) {
  return mergeClasses(clsx(inputs));
}
