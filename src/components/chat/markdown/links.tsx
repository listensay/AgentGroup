import { useState, type ReactNode } from "react";
import { openPath, openUrl } from "@tauri-apps/plugin-opener";

import { joinProjectPath } from "@/lib/chat";
import { useProjectPath } from "../mention-text";
import type { LinkTarget } from "./types";

function stripFileLineAnchor(raw: string): string {
  const withoutHash = raw.replace(/#L?\d+(?:-L?\d+)?$/i, "");
  return withoutHash.replace(/:(\d+)(?::\d+)?$/, "");
}

function isSafeRelativeFileLink(raw: string): string | null {
  const normalized = stripFileLineAnchor(raw).replace(/^\.\//, "");
  if (!normalized || normalized.startsWith("/") || normalized.startsWith("\\")) return null;
  if (/^[A-Za-z][A-Za-z0-9+.-]*:/.test(normalized)) return null;
  if (normalized.split(/[\\/]/).some((segment) => segment === ".." || segment === "")) return null;
  const hasSlash = normalized.includes("/");
  const hasExt = /\.[A-Za-z][A-Za-z0-9]{0,9}$/.test(normalized);
  if (!hasSlash && !hasExt) return null;
  if (/[\s:*?"<>|#]/.test(normalized)) return null;
  return normalized;
}

export function safeLinkTarget(raw: string): LinkTarget | null {
  const cleaned = raw.trim().replace(/^<(.+)>$/, "$1");
  if (!cleaned || /[\u0000-\u001f\u007f]/.test(cleaned)) return null;
  try {
    const windowsPath = /^[A-Za-z]:[\\/]/.test(cleaned);
    if (windowsPath || /^\/(?!\/)/.test(cleaned)) {
      const path = stripFileLineAnchor(cleaned);
      const normalized = windowsPath ? `/${path.replaceAll("\\", "/")}` : path;
      const encoded = normalized.split("/").map(encodeURIComponent).join("/").replace(/^\/([A-Za-z])%3A\//, "/$1:/");
      return { href: `file://${encoded}`, path };
    }
    if (/^[A-Za-z][A-Za-z0-9+.-]*:/.test(cleaned)) {
      const parsed = new URL(cleaned);
      if (parsed.protocol === "http:" || parsed.protocol === "https:" || parsed.protocol === "mailto:") {
        return { href: parsed.href };
      }
      if (parsed.protocol === "file:" && (!parsed.hostname || parsed.hostname === "localhost")) {
        const path = decodeURIComponent(parsed.pathname).replace(/^\/([A-Za-z]:\/)/, "$1");
        if (path && !/[\u0000-\u001f\u007f]/.test(path)) return { href: parsed.href, path };
      }
      return null;
    }
    const relativePath = isSafeRelativeFileLink(cleaned);
    if (relativePath) {
      return { href: relativePath, relativePath };
    }
  } catch {
    return null;
  }
  return null;
}

export function trimTrailingUrlPunctuation(raw: string): string {
  let url = raw;
  while (url.length > 0) {
    const last = url[url.length - 1];
    if (/[.,;:!?'"，。；：！？】」》]/.test(last)) {
      url = url.slice(0, -1);
      continue;
    }
    if (last === ")") {
      const opens = (url.match(/\(/g) ?? []).length;
      const closes = (url.match(/\)/g) ?? []).length;
      if (closes > opens) {
        url = url.slice(0, -1);
        continue;
      }
    }
    if (last === "]") {
      const opens = (url.match(/\[/g) ?? []).length;
      const closes = (url.match(/\]/g) ?? []).length;
      if (closes > opens) {
        url = url.slice(0, -1);
        continue;
      }
    }
    break;
  }
  return url;
}

export function ExternalLink({ href, path, relativePath, children }: LinkTarget & { children: ReactNode }) {
  const [error, setError] = useState(false);
  const projectPath = useProjectPath();
  const resolvedPath = path ?? (relativePath && projectPath ? joinProjectPath(projectPath, relativePath) : undefined);
  return (
    <>
      <a
        href={href}
        title={resolvedPath ?? href}
        rel="noreferrer noopener"
        className="font-medium text-chat-link underline decoration-chat-link/50 underline-offset-4 transition-colors hover:decoration-chat-link focus-visible:rounded-xs focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring"
        onClick={(event) => {
          event.preventDefault();
          setError(false);
          if (resolvedPath !== undefined) {
            void openPath(resolvedPath).catch(() => setError(true));
            return;
          }
          if (relativePath !== undefined) {
            setError(true);
            return;
          }
          void openUrl(href).catch(() => {
            window.open(href, "_blank", "noopener,noreferrer");
          });
        }}
      >
        {children}
      </a>
      {error && <span role="alert" className="ml-2 text-destructive">无法打开文件</span>}
    </>
  );
}
