import { useEffect, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Download, ExternalLink, RotateCw } from "lucide-react";

import { MarkdownContent } from "@/components/chat/markdown";
import { RefreshIcon } from "@/components/refresh-icon";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import type { Release, UpdatesStore } from "@/lib/updates";

function date(value: string) {
  if (/^\d{4}-\d{2}-\d{2}$/.test(value)) return value;
  const parsed = new Date(value);
  return Number.isNaN(parsed.getTime()) ? "" : parsed.toLocaleDateString("zh-CN");
}

function ReleaseEntry({ release, currentVersion }: { release: Release; currentVersion: string }) {
  const [error, setError] = useState("");
  async function openRelease() {
    try { await openUrl(release.url); setError(""); }
    catch { setError("无法打开发布页面"); }
  }
  return (
    <Card className="gap-2 border border-separator p-3">
      <div className="flex items-center justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <h3 className="wrap-anywhere text-caption font-semibold">{release.name || release.tag}</h3>
          {release.tag.replace(/^[vV]/, "") === currentVersion && <Badge variant="blue" className="px-2 py-0.5 tracking-normal">当前版本</Badge>}
          {release.publishedAt && <time dateTime={release.publishedAt} className="text-muted-foreground">{date(release.publishedAt)}</time>}
        </div>
        <Button variant="ghost" size="xs" className="w-7 px-0" aria-label={`查看 ${release.tag} 发布页面`} onClick={() => void openRelease()}><ExternalLink aria-hidden="true" /></Button>
      </div>
      {release.body?.trim() ? (
        <MarkdownContent text={release.body} className="text-caption [&_*]:[font-size:inherit] [&_:not(pre)>code]:border-specimen-blue-border [&_:not(pre)>code]:bg-specimen-blue [&_:not(pre)>code]:text-mention" />
      ) : <p className="text-muted-foreground">暂无更新说明</p>}
      {error && <p role="alert" className="text-destructive">{error}</p>}
    </Card>
  );
}

export function UpdateSettings({ updates }: { updates: UpdatesStore }) {
  const { report, checking, checkError, currentVersion, progress, updateError } = updates;
  const [linkError, setLinkError] = useState("");
  const status = checking ? "正在检查更新" : checkError ? checkError : !report ? "尚未检查更新"
    : report.available ? `新版本 ${report.latest?.tag}` : report.latest ? "已是最新版本" : "暂无发布版本";
  const downloading = progress?.phase === "downloading";
  const percent = downloading && progress.total ? Math.min(100, Math.floor(progress.downloaded * 100 / progress.total)) : 0;

  async function openReleases() {
    try {
      await openUrl(report?.latest?.url ?? "https://github.com/listensay/AgentGroup/releases");
      setLinkError("");
    } catch { setLinkError("无法打开发布页面"); }
  }

  return (
    <div className="space-y-4">
      <div className="space-y-3">
        <Card className="gap-2 border border-separator p-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="space-y-1">
              <h2 className="text-caption font-semibold">AgentGroup <span className="font-normal text-muted-foreground">{currentVersion ? `v${currentVersion}` : "—"}</span></h2>
              <p role="status" className={checkError ? "text-destructive" : "text-muted-foreground"}>{status}</p>
            </div>
            <div className="flex flex-wrap gap-2">
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                className="size-7"
                disabled={checking || !!progress}
                aria-label={checking ? "检查中" : "检查更新"}
                title={checking ? "检查中" : "检查更新"}
                onClick={() => void updates.check()}
              >
                <RefreshIcon spinning={checking} />
              </Button>
              {report?.available && report.asset && (
                <Button size="xs" aria-live="polite" disabled={checking || !!progress} onClick={() => void updates.install()}>
                  {progress ? <RotateCw aria-hidden="true" className="animate-spin" /> : <Download aria-hidden="true" />}
                  {downloading ? `下载中 ${percent}%` : progress ? "正在安装" : "更新并重启"}
                </Button>
              )}
              {report?.available && !report.asset && <Button size="xs" onClick={() => void openReleases()}><ExternalLink aria-hidden="true" />查看下载</Button>}
            </div>
          </div>
          {report?.available && !report.asset && <p className="text-muted-foreground">当前版本暂不支持自动安装</p>}
          {downloading && <progress aria-label="更新下载进度" className="h-2 w-full accent-cobalt" max={progress.total || 1} value={progress.downloaded} />}
          {updates.checkedAt && <p className="text-caption text-muted-foreground">上次检查 {updates.checkedAt.toLocaleString("zh-CN")}</p>}
          {(updateError || linkError) && <Alert variant="destructive"><AlertDescription className="text-caption">{updateError || linkError}</AlertDescription></Alert>}
        </Card>
        {report?.available && report.latest && <ReleaseEntry release={report.latest} currentVersion={currentVersion} />}
      </div>
      <ReleaseHistory updates={updates} excludeId={report?.available ? report.latest?.id : undefined} />
    </div>
  );
}

export function ReleaseHistory({ updates, excludeId }: { updates: UpdatesStore; excludeId?: number }) {
  const { loadHistory } = updates;
  useEffect(() => { void loadHistory(); }, [loadHistory]);
  const releases = excludeId == null ? updates.releases : updates.releases.filter((release) => release.id !== excludeId);
  return (
    <section className="space-y-2" aria-label="更新记录" aria-busy={updates.historyLoading}>
      <div className="flex items-center justify-between gap-3">
        <h2 className="text-caption font-semibold">更新记录</h2>
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          className="size-7"
          disabled={updates.historyLoading}
          aria-label={updates.historyLoading ? "加载中" : "刷新更新记录"}
          title={updates.historyLoading ? "加载中" : "刷新更新记录"}
          onClick={() => void loadHistory()}
        >
          <RefreshIcon spinning={updates.historyLoading} />
        </Button>
      </div>
      {releases.map((release) => <ReleaseEntry key={release.id} release={release} currentVersion={updates.currentVersion} />)}
      {!releases.length && !updates.historyLoading && !updates.historyError && <p className="py-6 text-center text-muted-foreground">暂无更新记录</p>}
      {updates.historyError && <Alert variant="destructive"><AlertDescription className="text-caption">{updates.historyError}</AlertDescription></Alert>}
      {updates.hasMore && <Button variant="outline" size="xs" disabled={updates.historyLoading} onClick={() => void loadHistory(updates.historyPage + 1)}>加载更多</Button>}
    </section>
  );
}
