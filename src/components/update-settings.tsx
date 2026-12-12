import { useEffect, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Download, ExternalLink, FolderOpen, RotateCw } from "lucide-react";

import { MarkdownContent } from "@/components/chat/markdown";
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
    <Card className="gap-4 border border-separator p-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <h3 className="wrap-anywhere font-sans text-base font-semibold">{release.name || release.tag}</h3>
          {release.tag.replace(/^[vV]/, "") === currentVersion && <Badge variant="blue">当前版本</Badge>}
          {release.publishedAt && <time dateTime={release.publishedAt} className="text-body-sm text-muted-foreground">{date(release.publishedAt)}</time>}
        </div>
        <Button variant="ghost" size="icon-sm" aria-label={`查看 ${release.tag} 发布页面`} onClick={() => void openRelease()}><ExternalLink aria-hidden="true" /></Button>
      </div>
      {release.body?.trim() ? <MarkdownContent text={release.body} className="text-body-sm" /> : <p className="text-body-sm text-muted-foreground">暂无更新说明</p>}
      {error && <p role="alert" className="text-body-sm text-destructive">{error}</p>}
    </Card>
  );
}

export function UpdateSettings({ updates }: { updates: UpdatesStore }) {
  const { report, checking, checkError, currentVersion, downloading, downloaded, progress, downloadError } = updates;
  const [linkError, setLinkError] = useState("");
  const status = checking ? "正在检查更新" : checkError ? checkError : !report ? "尚未检查更新"
    : report.available ? `新版本 ${report.latest?.tag}` : report.latest ? "已是最新版本" : "暂无发布版本";
  const percent = progress?.total ? Math.min(100, Math.floor(progress.downloaded / progress.total * 100)) : 0;

  async function openReleases() {
    try {
      await openUrl(report?.latest?.url ?? "https://github.com/listensay/AgentGroup/releases");
      setLinkError("");
    } catch { setLinkError("无法打开发布页面"); }
  }

  return (
    <div className="space-y-4">
      <Card className="gap-4 border border-separator p-4">
        <div className="flex flex-wrap items-center justify-between gap-4">
          <div className="space-y-1.5">
            <h2 className="font-sans text-base font-semibold">AgentGroup <span className="font-normal text-muted-foreground">{currentVersion ? `v${currentVersion}` : "—"}</span></h2>
            <p role="status" className={`text-body-sm ${checkError ? "text-destructive" : "text-muted-foreground"}`}>{status}</p>
          </div>
          <div className="flex flex-wrap gap-2">
            <Button variant="outline" size="sm" disabled={checking || downloading} onClick={() => void updates.check()}>
              <RotateCw aria-hidden="true" className={checking ? "animate-spin" : undefined} />{checking ? "检查中" : "检查更新"}
            </Button>
            {report?.available && report.asset && (downloaded
              ? <Button size="sm" onClick={() => void updates.reveal()}><FolderOpen aria-hidden="true" />查看安装包</Button>
              : <Button size="sm" disabled={checking || downloading} onClick={() => void updates.download()}><Download aria-hidden="true" />{downloading ? "下载中" : "下载更新"}</Button>)}
            {report?.available && !report.asset && <Button size="sm" onClick={() => void openReleases()}><ExternalLink aria-hidden="true" />查看下载</Button>}
          </div>
        </div>
        {report?.available && !report.asset && <p className="text-body-sm text-muted-foreground">暂无适用于当前系统的安装包</p>}
        {downloading && progress && <div className="space-y-2">
          <div className="flex justify-between gap-3 text-body-sm text-muted-foreground"><span>正在下载</span><span>{percent}%</span></div>
          <progress aria-label="更新下载进度" className="h-2 w-full accent-cobalt" max={progress.total || 1} value={progress.downloaded} />
        </div>}
        {downloaded && <p role="status" className="text-body-sm text-muted-foreground">下载完成</p>}
        {updates.checkedAt && <p className="text-caption text-muted-foreground">上次检查 {updates.checkedAt.toLocaleString("zh-CN")}</p>}
        {(downloadError || linkError) && <Alert variant="destructive"><AlertDescription>{downloadError || linkError}</AlertDescription></Alert>}
      </Card>
      {report?.available && report.latest && <ReleaseEntry release={report.latest} currentVersion={currentVersion} />}
    </div>
  );
}

export function ReleaseHistory({ updates }: { updates: UpdatesStore }) {
  const { loadHistory } = updates;
  useEffect(() => { void loadHistory(); }, [loadHistory]);
  return (
    <section className="space-y-3" aria-label="更新记录" aria-busy={updates.historyLoading}>
      <div className="flex items-center justify-between gap-3">
        <h2 className="font-sans text-base font-semibold">更新记录</h2>
        <Button variant="outline" size="sm" disabled={updates.historyLoading} onClick={() => void loadHistory()}>
          <RotateCw aria-hidden="true" className={updates.historyLoading ? "animate-spin" : undefined} />{updates.historyLoading ? "加载中" : "刷新"}
        </Button>
      </div>
      {updates.releases.map((release) => <ReleaseEntry key={release.id} release={release} currentVersion={updates.currentVersion} />)}
      {!updates.releases.length && !updates.historyLoading && !updates.historyError && <p className="py-8 text-center text-body-sm text-muted-foreground">暂无更新记录</p>}
      {updates.historyError && <Alert variant="destructive"><AlertDescription>{updates.historyError}</AlertDescription></Alert>}
      {updates.hasMore && <Button variant="outline" size="sm" disabled={updates.historyLoading} onClick={() => void loadHistory(updates.historyPage + 1)}>加载更多</Button>}
    </section>
  );
}
