import { useEffect, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { X } from "lucide-react";

import { cn } from "@/lib/utils";

interface ImageLightboxProps {
  src: string | null;
  alt?: string;
  actions?: ReactNode;
  onClose: () => void;
}

const EXIT_MS = 200;

export function ImageLightbox({ src, alt = "", actions, onClose }: ImageLightboxProps) {
  const [activeSrc, setActiveSrc] = useState<string | null>(src);
  const [activeAlt, setActiveAlt] = useState(alt);
  const [visible, setVisible] = useState(false);

  useEffect(() => {
    if (src) {
      setActiveSrc(src);
      setActiveAlt(alt);
      let frame2 = 0;
      const frame1 = requestAnimationFrame(() => {
        frame2 = requestAnimationFrame(() => setVisible(true));
      });
      return () => {
        cancelAnimationFrame(frame1);
        cancelAnimationFrame(frame2);
      };
    }
    setVisible(false);
    const timer = window.setTimeout(() => setActiveSrc(null), EXIT_MS);
    return () => window.clearTimeout(timer);
  }, [src, alt]);

  useEffect(() => {
    if (!src) return;
    function onKeyDown(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [src, onClose]);

  if (!activeSrc) return null;

  return createPortal(
    <div
      role="dialog"
      aria-modal="true"
      aria-label={activeAlt || "图片预览"}
      className={cn(
        "fixed inset-0 z-[80] flex items-center justify-center bg-black/80 p-6 select-none transition-opacity duration-200 ease-out",
        visible ? "opacity-100" : "opacity-0",
      )}
      onClick={onClose}
    >
      <div
        className={cn(
          "absolute top-4 right-4 flex items-center gap-2 transition-[transform,opacity] duration-200 ease-out",
          visible ? "translate-y-0 opacity-100" : "-translate-y-1.5 opacity-0",
        )}
        onClick={(event) => event.stopPropagation()}
      >
        {actions}
        <button
          type="button"
          aria-label="关闭预览"
          onClick={onClose}
          className="grid size-9 cursor-pointer place-items-center rounded-full bg-white/15 text-white transition-colors hover:bg-white/25 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-white"
        >
          <X className="size-4" aria-hidden="true" />
        </button>
      </div>
      <img
        src={activeSrc}
        alt={activeAlt}
        className={cn(
          "max-h-[90dvh] max-w-[92vw] cursor-default rounded-sm object-contain transition-[transform,opacity] duration-200 ease-out will-change-transform",
          visible ? "scale-100 opacity-100" : "scale-92 opacity-0",
        )}
        onClick={(event) => event.stopPropagation()}
      />
    </div>,
    document.body,
  );
}
