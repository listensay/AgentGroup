import { useEffect, useState } from "react";
import { Play, RotateCcw, Square } from "lucide-react";

import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent,
  AlertDialogDescription, AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { DialogFooter, DialogHeader } from "@/components/ui/dialog";
import { canRetryJob, JOB_STATUS_LABEL, type ReplyJob, type RunJobAction } from "@/lib/chat";
import { usePendingAction } from "./dialogs";

export function JobStatus({ job }: { job: ReplyJob }) {
  const [now, setNow] = useState(Date.now);
  const due = job.status === "retrying" ? job.retryAt : null;
  useEffect(() => {
    if (!due) return;
    setNow(Date.now());
    const timer = window.setInterval(() => {
      const time = Date.now();
      setNow(time);
      if (time >= due) window.clearInterval(timer);
    }, 1000);
    return () => window.clearInterval(timer);
  }, [due]);
  if (!due) return JOB_STATUS_LABEL[job.status];
  const seconds = Math.ceil((due - now) / 1000);
  return <span className="tabular-nums" role="timer">
    {seconds > 0 ? `等待重试 · ${seconds} 秒` : "等待调度"}
  </span>;
}

export function JobControls({ job, onAction }: { job: ReplyJob; onAction: RunJobAction }) {
  const { busy, run } = usePendingAction();
  const [confirm, setConfirm] = useState(false);
  if (!canRetryJob(job)) return null;
  const waiting = job.status === "retrying";
  const restartOnly = !job.canResume && (job.hasSession || job.status === "interrupted");
  const label = waiting ? "立即重试" : job.canResume ? "继续" : "重试";
  const ActionIcon = job.canResume ? Play : RotateCcw;

  return <>
    {!restartOnly && <Button type="button" size="sm" variant="outline" className="h-8 gap-1.5 px-2.5 text-[14px] tracking-normal"
      disabled={busy} onClick={() => void run(() => onAction(job.id))}>
      <ActionIcon className="size-3.5" aria-hidden="true" />{label}
    </Button>}
    {waiting ? (
      <Button type="button" size="sm" variant="ghost" className="h-8 gap-1.5 px-2 text-[14px] tracking-normal"
        disabled={busy} onClick={() => void run(() => onAction(job.id, "cancelRetry"))}>
        <Square className="size-3.5" aria-hidden="true" />停止重试
      </Button>
    ) : (job.canResume || restartOnly) && (
      <AlertDialog open={confirm} onOpenChange={setConfirm}>
        <Button type="button" size="sm" variant={restartOnly ? "outline" : "ghost"} className="h-8 gap-1.5 px-2 text-[14px] tracking-normal"
          disabled={busy} onClick={() => setConfirm(true)}>
          <RotateCcw className="size-3.5" aria-hidden="true" />重新执行
        </Button>
        <AlertDialogContent onBackdropClick={() => setConfirm(false)}>
          <DialogHeader>
            <AlertDialogTitle className="text-heading-sm">重新执行任务</AlertDialogTitle>
          </DialogHeader>
          <AlertDialogDescription>将从头执行此任务，保留已有文件改动。</AlertDialogDescription>
          <DialogFooter>
            <AlertDialogCancel size="sm">取消</AlertDialogCancel>
            <AlertDialogAction size="sm" disabled={busy} onClick={() => void run(() => onAction(job.id, "restartJob"))}>
              重新执行
            </AlertDialogAction>
          </DialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    )}
  </>;
}
