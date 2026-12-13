import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { openPath } from "@tauri-apps/plugin-opener";
import {
  Check,
  ChevronDown,
  ChevronUp,
  Copy,
  ExternalLink,
  GitBranch,
  Hash,
  Maximize2,
  RefreshCw,
} from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Spinner } from "@/components/ui/spinner";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import type { Project } from "@/lib/chat";
import {
  filterGitFilesByScope,
  gitStatusMeta,
  parseUnifiedDiff,
  splitGitPath,
  summarizeGitFiles,
  type GitChangeScope,
  type GitChangedFile,
  type GitFileDiff,
  type ProjectGitOverview,
} from "@/lib/git-changes";
import { cn } from "@/lib/utils";
import { getProjectGitChanges, getProjectGitDiff } from "@/lib/workspace";

const INITIAL_VISIBLE_FILES = 8;

export interface GitChangesPanelProps {
  project?: Project;
  groupId: string;
  refreshSignal: string;
  onReferenceFile?: (relativePath: string) => void;
}

function DiffCodeView({
  diff,
  loading,
  error,
  compact = false,
}: {
  diff: GitFileDiff | null;
  loading: boolean;
  error: string;
  compact?: boolean;
}) {
  const lines = useMemo(() => (diff ? parseUnifiedDiff(diff.diff) : []), [diff]);

  if (loading) {
    return (
      <div className="flex items-center gap-2 px-3 py-4 text-[12px] text-muted-foreground">
        <Spinner className="size-3.5" aria-hidden="true" />
        <span>加载 Diff</span>
      </div>
    );
  }
  if (error) {
    return (
      <p role="alert" className="px-3 py-3 text-[12px] text-destructive wrap-anywhere">
        {error}
      </p>
    );
  }
  if (!diff) return null;
  if (diff.binary) {
    return <p className="px-3 py-4 text-[12px] text-muted-foreground">二进制文件，不支持文本 Diff 预览</p>;
  }
  if (!lines.length) {
    return <p className="px-3 py-4 text-[12px] text-muted-foreground">暂无文本差异</p>;
  }

  return (
    <div className="select-text">
      <div
        className={cn(
          "min-w-max font-mono",
          compact ? "text-[12px] leading-5" : "text-[13px] leading-6",
        )}
      >
        {lines.map((line, index) => {
          if (line.kind === "hunk") {
            return (
              <div
                key={index}
                className="border-y border-separator/60 bg-specimen-blue/45 px-2.5 py-0.5 text-specimen-blue-border first:border-t-0"
              >
                {line.text}
              </div>
            );
          }
          const prefix = line.kind === "add" ? "+" : line.kind === "del" ? "-" : " ";
          return (
            <div
              key={index}
              className={cn(
                "grid items-baseline",
                compact ? "grid-cols-[auto_1fr]" : "grid-cols-[auto_auto_1fr]",
                line.kind === "add" && "bg-specimen-green/65 text-foreground",
                line.kind === "del" && "bg-destructive/10 text-foreground",
                line.kind === "context" && "text-foreground/85",
              )}
            >
              {compact ? (
                <span
                  aria-hidden="true"
                  className="w-8 shrink-0 select-none border-r border-separator/50 pr-1.5 text-right text-muted-foreground/80 tabular-nums"
                >
                  {line.newLine ?? line.oldLine ?? ""}
                </span>
              ) : (
                <>
                  <span
                    aria-hidden="true"
                    className="w-9 shrink-0 select-none pr-1.5 text-right text-muted-foreground/80 tabular-nums"
                  >
                    {line.oldLine ?? ""}
                  </span>
                  <span
                    aria-hidden="true"
                    className="w-9 shrink-0 select-none border-r border-separator/50 pr-1.5 text-right text-muted-foreground/80 tabular-nums"
                  >
                    {line.newLine ?? ""}
                  </span>
                </>
              )}
              <span className="whitespace-pre px-2">
                <span
                  aria-hidden="true"
                  className={cn(
                    "mr-1 inline-block w-2.5 select-none font-semibold",
                    line.kind === "add" && "text-specimen-green-border",
                    line.kind === "del" && "text-destructive",
                    line.kind === "context" && "text-muted-foreground/50",
                  )}
                >
                  {prefix}
                </span>
                {line.text}
              </span>
            </div>
          );
        })}
      </div>
      {diff.truncated && (
        <div className="border-t border-separator bg-secondary/40 px-3 py-1.5 text-[12px] text-muted-foreground">
          改动较大，仅展示部分内容
        </div>
      )}
    </div>
  );
}

function FileStatText({ file }: { file: GitChangedFile }) {
  if (file.binary) {
    return <span className="shrink-0 font-mono text-[12px] text-muted-foreground">二进制</span>;
  }
  return (
    <span className="inline-flex shrink-0 items-center gap-1 font-mono text-[12px] tabular-nums">
      {file.additions > 0 && <span className="text-specimen-green-border">+{file.additions}</span>}
      {file.deletions > 0 && <span className="text-destructive">-{file.deletions}</span>}
      {file.additions === 0 && file.deletions === 0 && (
        <span className="text-muted-foreground">0</span>
      )}
    </span>
  );
}

export function GitChangesPanel({
  project,
  groupId,
  refreshSignal,
  onReferenceFile,
}: GitChangesPanelProps) {
  const [overview, setOverview] = useState<ProjectGitOverview | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState("");
  const [userScope, setUserScope] = useState<GitChangeScope | null>(null);
  const [showAllFiles, setShowAllFiles] = useState(false);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [diffOpen, setDiffOpen] = useState(false);
  const [diffData, setDiffData] = useState<GitFileDiff | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [diffError, setDiffError] = useState("");
  const [openError, setOpenError] = useState("");
  const [copiedDiff, setCopiedDiff] = useState(false);
  const requestSeq = useRef(0);
  const diffSeq = useRef(0);
  const copyTimer = useRef<number | null>(null);
  const closingToComposer = useRef(false);

  useEffect(() => () => {
    if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
  }, []);

  useEffect(() => {
    setUserScope(null);
    setShowAllFiles(false);
    setSelectedPath(null);
    setDiffOpen(false);
    setDiffData(null);
    setDiffError("");
    setOpenError("");
  }, [groupId, project?.id]);

  const refresh = useCallback(async () => {
    if (!project) {
      setOverview(null);
      setLoadError("");
      return;
    }
    const seq = ++requestSeq.current;
    setLoading(true);
    try {
      const next = await getProjectGitChanges(project.id, groupId);
      if (seq !== requestSeq.current) return;
      setOverview(next);
      setLoadError(next.error ?? "");
    } catch (cause) {
      if (seq !== requestSeq.current) return;
      setLoadError(String(cause));
    } finally {
      if (seq === requestSeq.current) setLoading(false);
    }
  }, [project, groupId]);

  useEffect(() => {
    void refresh();
  }, [refresh, refreshSignal]);

  useEffect(() => {
    function onFocus() {
      void refresh();
    }
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [refresh]);

  const hasDistinctRound = Boolean(
    overview && overview.roundFileCount > 0 && overview.roundFileCount < overview.totalFileCount,
  );
  const effectiveScope: GitChangeScope = useMemo(() => {
    if (!overview || overview.roundFileCount === 0) return "all";
    if (!hasDistinctRound) return "round";
    return userScope ?? "round";
  }, [overview, hasDistinctRound, userScope]);

  const scopedFiles = useMemo(
    () => (overview ? filterGitFilesByScope(overview.files, effectiveScope) : []),
    [overview, effectiveScope],
  );
  const summary = useMemo(() => summarizeGitFiles(scopedFiles), [scopedFiles]);
  const visibleFiles = showAllFiles ? scopedFiles : scopedFiles.slice(0, INITIAL_VISIBLE_FILES);

  const selectedFile = useMemo(
    () => (selectedPath ? scopedFiles.find((file) => file.path === selectedPath) ?? null : null),
    [scopedFiles, selectedPath],
  );

  useEffect(() => {
    if (selectedPath && !selectedFile) {
      setSelectedPath(null);
      setDiffData(null);
      setDiffError("");
      setDiffOpen(false);
    }
  }, [selectedPath, selectedFile]);

  const loadDiff = useCallback(async (file: GitChangedFile) => {
    if (!project) return;
    const seq = ++diffSeq.current;
    setDiffLoading(true);
    setDiffError("");
    try {
      const result = await getProjectGitDiff(project.id, file.path, {
        groupId,
        scope: effectiveScope,
      });
      if (seq !== diffSeq.current) return;
      setDiffData(result);
    } catch (cause) {
      if (seq !== diffSeq.current) return;
      setDiffData(null);
      setDiffError(String(cause));
    } finally {
      if (seq === diffSeq.current) setDiffLoading(false);
    }
  }, [project, groupId, effectiveScope]);

  useEffect(() => {
    if (!selectedFile) {
      setDiffData(null);
      setDiffError("");
      return;
    }
    void loadDiff(selectedFile);
  }, [selectedFile, loadDiff, overview]);

  function openLocalFile(file: GitChangedFile) {
    setOpenError("");
    void openPath(file.absolutePath).catch(() => {
      setOpenError("无法打开文件");
    });
  }

  function referenceInComposer(file: GitChangedFile, closeModal = false) {
    if (!onReferenceFile) return;
    if (closeModal) {
      closingToComposer.current = true;
      setDiffOpen(false);
    }
    onReferenceFile(file.displayPath);
  }

  function handleCopyDiff() {
    if (!diffData?.diff) return;
    void navigator.clipboard?.writeText(diffData.diff).then(() => {
      setCopiedDiff(true);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => {
        setCopiedDiff(false);
        copyTimer.current = null;
      }, 1800);
    }).catch(() => undefined);
  }

  const branchLabel = overview?.branch ?? null;
  const branchTooltip = overview
    ? [
        overview.branch ?? "未知分支",
        overview.headShort ? `(${overview.headShort})` : "",
        overview.ahead > 0 ? `领先 ${overview.ahead}` : "",
        overview.behind > 0 ? `落后 ${overview.behind}` : "",
      ].filter(Boolean).join(" ")
    : "";

  return (
    <section aria-label="Git 变更">
      <div className="flex items-center justify-between gap-2">
        <h2 className="font-sans text-[14px] font-semibold leading-5 text-foreground">Git 变更</h2>
        <div className="flex min-w-0 items-center gap-1">
          {overview?.isRepo && branchLabel && (
            <span
              data-slot="git-branch"
              title={branchTooltip}
              className="inline-flex max-w-[144px] items-center gap-1 rounded-sm border border-border bg-secondary/50 px-1.5 py-0.5 font-mono text-[12px] text-foreground"
            >
              <GitBranch className="size-3 shrink-0 text-muted-foreground" aria-hidden="true" />
              <span className="truncate">{branchLabel}</span>
            </span>
          )}
          {project && (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  className="size-7 shrink-0"
                  aria-label="刷新 Git 变更"
                  disabled={loading}
                  onClick={() => void refresh()}
                >
                  <RefreshCw className={cn("size-3.5", loading && "animate-spin")} aria-hidden="true" />
                </Button>
              </TooltipTrigger>
              <TooltipContent>刷新变更</TooltipContent>
            </Tooltip>
          )}
        </div>
      </div>

      {!project ? (
        <p className="mt-2.5 text-[14px] leading-5 text-muted-foreground">暂无项目</p>
      ) : !overview && loading ? (
        <div className="mt-2.5 flex items-center gap-2 text-[14px] leading-5 text-muted-foreground">
          <Spinner className="size-3.5" aria-hidden="true" />
          <span>读取中</span>
        </div>
      ) : loadError ? (
        <p role="alert" className="mt-2.5 text-[12px] leading-5 text-destructive wrap-anywhere">
          {loadError}
        </p>
      ) : !overview?.isRepo ? (
        <p className="mt-2.5 text-[14px] leading-5 text-muted-foreground">当前目录未初始化 Git</p>
      ) : overview.totalFileCount === 0 ? (
        <p className="mt-2.5 text-[14px] leading-5 text-muted-foreground">工作区无变更</p>
      ) : (
        <div className="mt-2.5 space-y-2.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            {hasDistinctRound ? (
              <div className="inline-flex items-center gap-1" role="tablist" aria-label="变更范围">
                <button
                  type="button"
                  role="tab"
                  aria-selected={effectiveScope === "round"}
                  onClick={() => setUserScope("round")}
                  className={cn(
                    "cursor-pointer rounded-sm px-2 py-0.5 text-[12px] font-medium transition-colors focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring",
                    effectiveScope === "round"
                      ? "bg-accent text-foreground"
                      : "text-muted-foreground hover:bg-interaction-hover hover:text-foreground",
                  )}
                >
                  本轮 {overview.roundFileCount}
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={effectiveScope === "all"}
                  onClick={() => setUserScope("all")}
                  className={cn(
                    "cursor-pointer rounded-sm px-2 py-0.5 text-[12px] font-medium transition-colors focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring",
                    effectiveScope === "all"
                      ? "bg-accent text-foreground"
                      : "text-muted-foreground hover:bg-interaction-hover hover:text-foreground",
                  )}
                >
                  全部 {overview.totalFileCount}
                </button>
              </div>
            ) : (
              <div className="flex items-center gap-1.5 text-[12px] text-muted-foreground tabular-nums">
                {overview.roundFileCount > 0 && (
                  <Badge variant="blue" className="px-1.5 py-0 text-[12px] font-medium tracking-normal">
                    本轮
                  </Badge>
                )}
                <span>{summary.fileCount} 个文件</span>
              </div>
            )}
            <div className="flex items-center gap-1.5 font-mono text-[12px] tabular-nums">
              <span className="text-specimen-green-border">+{summary.additions}</span>
              <span className="text-destructive">-{summary.deletions}</span>
            </div>
          </div>

          <ul className="-mx-1.5 space-y-0.5" aria-label="变更文件列表">
            {visibleFiles.map((file) => {
              const meta = gitStatusMeta(file.status);
              const { name, dir } = splitGitPath(file.displayPath);
              const active = selectedFile?.path === file.path;
              return (
                <li key={file.path} className="group/git-file relative">
                  <button
                    type="button"
                    data-git-file={file.path}
                    aria-expanded={active}
                    title={file.oldPath ? `${file.oldPath} → ${file.displayPath}` : file.displayPath}
                    onClick={() => {
                      setOpenError("");
                      setSelectedPath((current) => (current === file.path ? null : file.path));
                    }}
                    onDoubleClick={() => {
                      setSelectedPath(file.path);
                      setDiffOpen(true);
                    }}
                    className={cn(
                      "flex w-full min-w-0 cursor-pointer items-center gap-2 rounded-nav px-2 py-1.5 text-left transition-colors hover:bg-interaction-hover focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring",
                      active && "bg-accent text-foreground",
                    )}
                  >
                    <span
                      className={cn("w-3.5 shrink-0 text-center font-mono text-[12px] font-semibold", meta.toneClass)}
                      aria-label={meta.label}
                    >
                      {meta.code}
                    </span>
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span className="truncate text-[14px] font-medium leading-5 text-foreground">{name}</span>
                      {dir && <span className="truncate text-[12px] leading-4 text-muted-foreground">{dir}</span>}
                    </span>
                    <FileStatText file={file} />
                  </button>
                </li>
              );
            })}
          </ul>

          {scopedFiles.length > INITIAL_VISIBLE_FILES && (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="-ml-1.5 h-7 gap-1 px-2 text-[12px] text-primary"
              aria-expanded={showAllFiles}
              onClick={() => setShowAllFiles((current) => !current)}
            >
              {showAllFiles ? "收起文件列表" : `展开全部 ${scopedFiles.length} 个文件`}
              {showAllFiles
                ? <ChevronUp className="size-3.5" aria-hidden="true" />
                : <ChevronDown className="size-3.5" aria-hidden="true" />}
            </Button>
          )}

          {selectedFile && (
            <div
              data-slot="git-inline-diff"
              className="overflow-hidden rounded-cards border border-border bg-card"
            >
              <div className="flex items-center justify-between gap-1.5 border-b border-separator bg-secondary/45 px-2.5 py-1.5">
                <span
                  className="min-w-0 flex-1 truncate font-mono text-[12px] font-medium text-foreground"
                  title={selectedFile.displayPath}
                >
                  {selectedFile.displayPath}
                </span>
                <div className="flex shrink-0 items-center gap-0.5">
                  {selectedFile.status !== "D" && (
                    <Tooltip>
                      <TooltipTrigger asChild>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon-sm"
                          className="size-6"
                          aria-label={`打开文件 ${selectedFile.displayPath}`}
                          onClick={() => openLocalFile(selectedFile)}
                        >
                          <ExternalLink className="size-3.5" aria-hidden="true" />
                        </Button>
                      </TooltipTrigger>
                      <TooltipContent>打开本地文件</TooltipContent>
                    </Tooltip>
                  )}
                  {onReferenceFile && (
                    <Tooltip>
                      <TooltipTrigger asChild>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon-sm"
                          className="size-6"
                          aria-label={`引用文件 ${selectedFile.displayPath}`}
                          onClick={() => referenceInComposer(selectedFile)}
                        >
                          <Hash className="size-3.5" aria-hidden="true" />
                        </Button>
                      </TooltipTrigger>
                      <TooltipContent>引用到输入框</TooltipContent>
                    </Tooltip>
                  )}
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-sm"
                        className="size-6"
                        aria-label="放大查看 Diff"
                        onClick={() => setDiffOpen(true)}
                      >
                        <Maximize2 className="size-3.5" aria-hidden="true" />
                      </Button>
                    </TooltipTrigger>
                    <TooltipContent>放大查看</TooltipContent>
                  </Tooltip>
                </div>
              </div>
              <div className="max-h-60 overflow-auto">
                <DiffCodeView diff={diffData} loading={diffLoading} error={diffError} compact />
              </div>
              {openError && (
                <p role="alert" className="border-t border-separator px-2.5 py-1 text-[12px] text-destructive">
                  {openError}
                </p>
              )}
            </div>
          )}
        </div>
      )}

      <Dialog open={diffOpen && !!selectedFile} onOpenChange={setDiffOpen}>
        <DialogContent
          className="w-[min(94vw,1080px)] max-w-5xl p-0 sm:p-0"
          bodyClassName="gap-0 overflow-hidden"
          aria-describedby={undefined}
          onCloseAutoFocus={(event) => {
            if (closingToComposer.current) {
              event.preventDefault();
              closingToComposer.current = false;
            }
          }}
        >
          {selectedFile && (
            <div className="flex h-[min(80dvh,720px)] min-h-0 flex-col">
              <div className="flex shrink-0 flex-wrap items-center justify-between gap-3 border-b border-separator px-5 py-3.5 pr-14">
                <div className="flex min-w-0 items-center gap-2">
                  {branchLabel && (
                    <Badge variant="outline" className="shrink-0 gap-1 px-2 py-0.5 font-mono text-[12px] tracking-normal">
                      <GitBranch className="size-3" aria-hidden="true" />
                      {branchLabel}
                    </Badge>
                  )}
                  <DialogTitle className="truncate font-mono text-[14px] font-medium text-foreground">
                    {selectedFile.displayPath}
                  </DialogTitle>
                  <FileStatText file={selectedFile} />
                </div>
                <div className="flex shrink-0 items-center gap-1.5">
                  {selectedFile.status !== "D" && (
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className="h-8 gap-1.5 px-2.5 text-[14px]"
                      onClick={() => openLocalFile(selectedFile)}
                    >
                      <ExternalLink className="size-3.5" aria-hidden="true" />
                      打开文件
                    </Button>
                  )}
                  {onReferenceFile && (
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className="h-8 gap-1.5 px-2.5 text-[14px]"
                      onClick={() => referenceInComposer(selectedFile, true)}
                    >
                      <Hash className="size-3.5" aria-hidden="true" />
                      引用到对话
                    </Button>
                  )}
                  {diffData && !diffData.binary && diffData.diff && (
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      className="h-8 gap-1.5 px-2.5 text-[14px]"
                      onClick={handleCopyDiff}
                    >
                      {copiedDiff
                        ? <Check className="size-3.5" aria-hidden="true" />
                        : <Copy className="size-3.5" aria-hidden="true" />}
                      {copiedDiff ? "已复制" : "复制 Diff"}
                    </Button>
                  )}
                </div>
              </div>

              <div className="flex min-h-0 flex-1 overflow-hidden">
                {scopedFiles.length > 1 && (
                  <aside
                    aria-label="变更文件"
                    className="w-60 shrink-0 overflow-y-auto border-r border-separator bg-secondary/25 p-2 max-md:hidden"
                  >
                    <ul className="space-y-0.5">
                      {scopedFiles.map((file) => {
                        const meta = gitStatusMeta(file.status);
                        const { name, dir } = splitGitPath(file.displayPath);
                        const active = file.path === selectedFile.path;
                        return (
                          <li key={file.path}>
                            <button
                              type="button"
                              aria-current={active || undefined}
                              onClick={() => setSelectedPath(file.path)}
                              className={cn(
                                "flex w-full min-w-0 cursor-pointer items-center gap-2 rounded-nav px-2 py-1.5 text-left transition-colors hover:bg-interaction-hover",
                                active && "bg-accent text-foreground",
                              )}
                            >
                              <span className={cn("w-3.5 shrink-0 text-center font-mono text-[12px] font-semibold", meta.toneClass)}>
                                {meta.code}
                              </span>
                              <span className="flex min-w-0 flex-1 flex-col">
                                <span className="truncate text-[14px] font-medium leading-5">{name}</span>
                                {dir && <span className="truncate text-[12px] leading-4 text-muted-foreground">{dir}</span>}
                              </span>
                              <FileStatText file={file} />
                            </button>
                          </li>
                        );
                      })}
                    </ul>
                  </aside>
                )}
                <div className="min-w-0 flex-1 overflow-auto bg-background">
                  <DiffCodeView diff={diffData} loading={diffLoading} error={diffError} />
                </div>
              </div>
            </div>
          )}
        </DialogContent>
      </Dialog>
    </section>
  );
}
