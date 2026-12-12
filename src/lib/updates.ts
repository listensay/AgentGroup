import { useCallback, useEffect, useRef, useState } from "react";
import { Channel, invoke, isTauri } from "@tauri-apps/api/core";
import { getVersion } from "@tauri-apps/api/app";

export interface Release {
  id: number;
  tag: string;
  name: string | null;
  body: string | null;
  publishedAt: string | null;
  url: string;
}

interface UpdateReport {
  currentVersion: string;
  latest: Release | null;
  available: boolean;
  asset: { id: number; name: string; size: number } | null;
}

interface ReleasePage {
  releases: Release[];
  hasMore: boolean;
}

interface DownloadProgress {
  downloaded: number;
  total: number;
}

const checkInterval = 6 * 60 * 60 * 1000;

export function useUpdates() {
  const [currentVersion, setCurrentVersion] = useState("");
  const [report, setReport] = useState<UpdateReport | null>(null);
  const [checking, setChecking] = useState(false);
  const [checkError, setCheckError] = useState("");
  const [checkedAt, setCheckedAt] = useState<Date | null>(null);
  const [releases, setReleases] = useState<Release[]>([]);
  const [historyPage, setHistoryPage] = useState(0);
  const [hasMore, setHasMore] = useState(false);
  const [historyLoading, setHistoryLoading] = useState(false);
  const [historyError, setHistoryError] = useState("");
  const [downloading, setDownloading] = useState(false);
  const [progress, setProgress] = useState<DownloadProgress | null>(null);
  const [downloadedAsset, setDownloadedAsset] = useState<number | null>(null);
  const [downloadError, setDownloadError] = useState("");
  const busy = useRef({ checking: false, history: false, download: false });
  const lastAttempt = useRef(0);

  const check = useCallback(async () => {
    if (busy.current.checking || busy.current.download) return;
    busy.current.checking = true;
    lastAttempt.current = Date.now();
    setChecking(true);
    setCheckError("");
    try {
      const next = await invoke<UpdateReport>("check_app_update");
      setReport(next);
      setCurrentVersion(next.currentVersion);
      setCheckedAt(new Date());
    } catch (cause) {
      setCheckError(String(cause));
    } finally {
      busy.current.checking = false;
      setChecking(false);
    }
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    void getVersion().then(setCurrentVersion, () => {});
    // Delay the initial check to avoid duplicate requests during StrictMode's effect replay.
    const initial = window.setTimeout(() => void check(), 1000);
    const timer = window.setInterval(() => void check(), checkInterval);
    const resume = () => {
      if (document.visibilityState === "visible" && Date.now() - lastAttempt.current >= checkInterval) void check();
    };
    document.addEventListener("visibilitychange", resume);
    window.addEventListener("online", resume);
    return () => {
      window.clearTimeout(initial);
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", resume);
      window.removeEventListener("online", resume);
    };
  }, [check]);

  const loadHistory = useCallback(async (page = 1) => {
    if (busy.current.history) return;
    busy.current.history = true;
    setHistoryLoading(true);
    setHistoryError("");
    try {
      const result = await invoke<ReleasePage>("get_app_releases", { page });
      setReleases((previous) => {
        const combined = page === 1 ? result.releases : [...previous, ...result.releases];
        return [...new Map(combined.map((release) => [release.id, release])).values()];
      });
      setHasMore(result.hasMore);
      setHistoryPage(page);
    } catch (cause) {
      setHistoryError(String(cause));
    } finally {
      busy.current.history = false;
      setHistoryLoading(false);
    }
  }, []);

  async function download() {
    const asset = report?.asset;
    if (!asset || !report.available || busy.current.download || busy.current.checking) return;
    busy.current.download = true;
    setDownloading(true);
    setDownloadedAsset(null);
    setDownloadError("");
    setProgress({ downloaded: 0, total: asset.size });
    const onProgress = new Channel<DownloadProgress>();
    onProgress.onmessage = setProgress;
    try {
      await invoke<string>("download_app_update", { assetId: asset.id, onProgress });
      setDownloadedAsset(asset.id);
    } catch (cause) {
      setDownloadError(String(cause));
    } finally {
      busy.current.download = false;
      setDownloading(false);
    }
  }

  async function reveal() {
    setDownloadError("");
    try { await invoke("reveal_app_update"); }
    catch (cause) {
      setDownloadedAsset(null);
      setDownloadError(String(cause));
    }
  }

  return {
    currentVersion, report, checking, checkError, checkedAt, check,
    releases, historyPage, hasMore, historyLoading, historyError, loadHistory,
    downloading, progress, downloaded: !!report?.asset && downloadedAsset === report.asset.id,
    downloadError, download, reveal,
  };
}

export type UpdatesStore = ReturnType<typeof useUpdates>;
