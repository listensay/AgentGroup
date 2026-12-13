import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Square } from "lucide-react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";

import { Button } from "@/components/ui/button";
import { Marker, MarkerContent, MarkerIcon } from "@/components/ui/marker";
import { Spinner } from "@/components/ui/spinner";

interface TerminalFrame {
  sequence: number;
  data: number[];
  cols: number | null;
  rows: number | null;
  closed: boolean;
}

interface TerminalSnapshot {
  frames: TerminalFrame[];
  sequence: number;
  closed: boolean;
}

let lastAttachment = 0;

function concatChunks(chunks: number[][]): Uint8Array {
  let total = 0;
  for (const chunk of chunks) total += chunk.length;
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.length;
  }
  return merged;
}

export function ReplyTerminal({ jobId, active, label, actionsContainer }: {
  jobId: number; active: boolean; label: string; actionsContainer: HTMLDivElement | null;
}) {
  const host = useRef<HTMLDivElement>(null);
  const terminalRef = useRef<Terminal | null>(null);
  const activeRef = useRef(active);
  const labelRef = useRef(label);
  const [connected, setConnected] = useState(false);
  const [closed, setClosed] = useState(false);
  const [unavailable, setUnavailable] = useState(false);
  const [error, setError] = useState("");
  const [stopping, setStopping] = useState(false);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    activeRef.current = active;
    if (terminalRef.current) {
      terminalRef.current.options.disableStdin = !active || closed;
      terminalRef.current.options.cursorBlink = active && !closed;
    }
  }, [active, closed]);

  useEffect(() => {
    labelRef.current = label;
    terminalRef.current?.textarea?.setAttribute("aria-label", label);
  }, [label]);

  useEffect(() => {
    const element = host.current;
    if (!element) return;
    let disposed = false;
    let initialized = false;
    let ready = false;
    let ended = false;
    let draining = false;
    let cursor = 0;
    let resizeFrame = 0;
    let outbound = Promise.resolve();
    const replies: string[] = [];
    const attachmentId = lastAttachment = Math.max(lastAttachment + 1, Date.now() * 1000);
    const pending = new Map<number, TerminalFrame>();
    const terminal = new Terminal({
      cols: 80, rows: 24,
      fontSize: 12, lineHeight: 1.35,
      fontFamily: 'Menlo, Consolas, "SFMono-Regular", "Liberation Mono", monospace',
      scrollback: 5000,
      cursorBlink: activeRef.current,
      disableStdin: !activeRef.current,
      allowTransparency: false,
      theme: {
        background: "#211b30", foreground: "#f3ecf7", cursor: "#c4b5df", selectionBackground: "#6956a880",
        black: "#84788f", red: "#f4a4b9", green: "#85c3a3", yellow: "#e5ae8a",
        blue: "#92b4de", magenta: "#b8a3de", cyan: "#79bdb9", white: "#f3ecf7",
        brightBlack: "#b1a5be", brightRed: "#ffc2d2", brightGreen: "#a5dfbf", brightYellow: "#ffcfaa",
        brightBlue: "#b5d1f5", brightMagenta: "#d3bfff", brightCyan: "#a1ddd8", brightWhite: "#ffffff",
      },
    });
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    terminal.open(element);
    terminal.attachCustomKeyEventHandler(() => ready);
    terminalRef.current = terminal;
    terminal.textarea?.setAttribute("aria-label", labelRef.current);
    setConnected(false);
    setClosed(false);
    setUnavailable(false);
    setError("");
    setStopping(false);

    function send(command: string, args: Record<string, unknown>) {
      outbound = outbound.then(async () => {
        if (disposed || ended || !activeRef.current) return;
        await invoke(command, { jobId, ...args });
      }).catch((cause: unknown) => {
        if (!disposed && !ended) setError(String(cause));
      });
    }

    function sendInput(data: Uint8Array) {
      for (let offset = 0; offset < data.length; offset += 32 * 1024) {
        send("write_reply_terminal", { data: Array.from(data.subarray(offset, offset + 32 * 1024)) });
      }
    }

    function markClosed() {
      if (ended) return;
      ended = true;
      terminal.options.disableStdin = true;
      terminal.options.cursorBlink = false;
      setClosed(true);
    }

    function resize(retries = 0) {
      if (!ready || disposed || element!.clientWidth === 0 || element!.clientHeight === 0) return;
      if (!fit.proposeDimensions()) {
        if (retries < 5) resizeFrame = requestAnimationFrame(() => resize(retries + 1));
        return;
      }
      fit.fit();
      terminal.refresh(0, terminal.rows - 1);
      send("resize_reply_terminal", { cols: terminal.cols, rows: terminal.rows });
    }

    function scheduleResize() {
      cancelAnimationFrame(resizeFrame);
      resizeFrame = requestAnimationFrame(() => resize(0));
    }

    async function flushChunks(chunks: number[][]) {
      if (!chunks.length || disposed) return;
      const data = chunks.length === 1 ? new Uint8Array(chunks[0]) : concatChunks(chunks);
      chunks.length = 0;
      await new Promise<void>((resolve) => terminal.write(data, resolve));
    }

    async function applyFrames(frames: TerminalFrame[]) {
      const chunks: number[][] = [];
      let sawClosed = false;
      for (const frame of frames) {
        if (disposed) return;
        if (frame.cols && frame.rows && (frame.cols !== terminal.cols || frame.rows !== terminal.rows)) {
          await flushChunks(chunks);
          if (disposed) return;
          terminal.resize(frame.cols, frame.rows);
        }
        if (frame.data.length) chunks.push(frame.data);
        if (frame.closed) sawClosed = true;
      }
      await flushChunks(chunks);
      if (!disposed && sawClosed) markClosed();
    }

    async function drain() {
      if (!initialized || draining || disposed) return;
      draining = true;
      try {
        while (!disposed && pending.has(cursor + 1)) {
          const batch: TerminalFrame[] = [];
          let frame: TerminalFrame | undefined;
          while ((frame = pending.get(cursor + 1))) {
            pending.delete(frame.sequence);
            cursor = frame.sequence;
            batch.push(frame);
          }
          await applyFrames(batch);
        }
        if (!ready && !disposed) {
          ready = true;
          terminal.options.disableStdin = ended || !activeRef.current;
          terminal.options.cursorBlink = activeRef.current && !ended;
          if (element!.clientWidth > 0 && element!.clientHeight > 0 && fit.proposeDimensions()) {
            fit.fit();
            terminal.refresh(0, terminal.rows - 1);
          }
          terminal.scrollToBottom();
          setConnected(true);
          // Startup output can contain cursor / device queries before the
          // viewer attaches. Answer them after replay so the CLI can initialize.
          for (const data of replies.splice(0)) {
            sendInput(new TextEncoder().encode(data));
          }
          scheduleResize();
        }
      } catch (cause) {
        if (!disposed) setError(String(cause));
      } finally {
        draining = false;
        if (!disposed && pending.has(cursor + 1)) void drain();
      }
    }

    async function hydrate(snapshot: TerminalSnapshot) {
      draining = true;
      try {
        await applyFrames(snapshot.frames);
        if (disposed) return;
        cursor = snapshot.sequence;
        for (const sequence of pending.keys()) {
          if (sequence <= cursor) pending.delete(sequence);
        }
        if (snapshot.closed) markClosed();
        initialized = true;
      } catch (cause) {
        if (!disposed) setError(String(cause));
      } finally {
        draining = false;
      }
      if (!disposed && initialized) void drain();
    }

    const channel = new Channel<TerminalFrame>((frame) => {
      if (disposed || frame.sequence <= cursor) return;
      pending.set(frame.sequence, frame);
      void drain();
    });
    const input = terminal.onData((data) => {
      if (ready) sendInput(new TextEncoder().encode(data));
      else {
        replies.push(data);
        if (replies.length > 32) replies.shift();
      }
    });
    const binaryInput = terminal.onBinary((data) => {
      if (ready) sendInput(Uint8Array.from(data, (character) => character.charCodeAt(0)));
    });
    const observer = new ResizeObserver(scheduleResize);
    observer.observe(element);
    void invoke<TerminalSnapshot | null>("attach_reply_terminal", { jobId, attachmentId, onData: channel }).then((snapshot) => {
      if (disposed) {
        void invoke("detach_reply_terminal", { jobId, attachmentId, channelId: channel.id }).catch(() => {});
        return;
      }
      if (!snapshot) { setUnavailable(true); return; }
      void hydrate(snapshot);
    }).catch((cause: unknown) => {
      if (!disposed) setError(String(cause));
    });

    return () => {
      disposed = true;
      observer.disconnect();
      cancelAnimationFrame(resizeFrame);
      input.dispose();
      binaryInput.dispose();
      channel.onmessage = () => {};
      void invoke("detach_reply_terminal", { jobId, attachmentId, channelId: channel.id }).catch(() => {});
      terminalRef.current = null;
      terminal.dispose();
    };
  }, [jobId, attempt]);

  async function stop() {
    setStopping(true);
    try { await invoke("stop_reply_terminal", { jobId }); }
    catch (cause) { setError(String(cause)); setStopping(false); }
  }

  return (
    <div aria-live="off" className={unavailable ? "hidden" : "w-full min-w-0"}>
      {actionsContainer && active && !closed && !unavailable && createPortal(
        <Button type="button" size="icon-sm" variant="outline"
          className="size-3.5 rounded-full border-current text-chat-muted hover:text-chat-foreground"
          aria-label="停止执行" title="停止执行" disabled={!connected || stopping} onClick={() => void stop()}>
          <Square aria-hidden="true" className="size-1.5 fill-current" />
        </Button>,
        actionsContainer,
      )}
      <div className="relative overflow-hidden rounded-cards border border-separator bg-[#211b30] p-3">
        <div ref={host} inert={!connected} className="h-[min(26rem,55dvh)] min-h-60 w-full min-w-0" />
        {!connected && !error && <div className="absolute inset-0 grid place-items-center bg-[#211b30] text-[#f3ecf7]">
          <Marker role="status" className="w-fit text-sm text-inherit"><MarkerIcon><Spinner aria-hidden="true" /></MarkerIcon><MarkerContent>连接终端</MarkerContent></Marker>
        </div>}
      </div>
      {error && <div className="mt-2 flex min-w-0 flex-wrap items-center gap-2">
        {error && <p role="alert" className="min-w-0 flex-1 text-sm wrap-anywhere text-destructive">{error}</p>}
        {error && active && <Button type="button" size="sm" variant="outline" onClick={() => setAttempt((current) => current + 1)}>重连</Button>}
      </div>}
    </div>
  );
}
