param([int]$Port = 9224)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Management
Add-Type -ReferencedAssemblies System.Windows.Forms,System.Management -TypeDefinition @'
using System;
using System.Collections.Concurrent;
using System.Diagnostics;
using System.Management;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;

public sealed class Issue1WindowEvent {
    public string Time, Kind, ClassName, Title;
    public uint ProcessId, ParentProcessId;
    public bool Visible;
}

public static class Issue1Monitor {
    private delegate void WinEventProc(IntPtr hook, uint kind, IntPtr window, int obj, int child, uint thread, uint time);
    private static WinEventProc callback = OnWindow;
    private static ConcurrentQueue<Issue1WindowEvent> events = new ConcurrentQueue<Issue1WindowEvent>();
    private static ManagementEventWatcher watcher;
    private static Thread thread;
    private static uint threadId;
    private static ManualResetEventSlim ready = new ManualResetEventSlim(false);
    [DllImport("user32.dll")] private static extern IntPtr SetWinEventHook(uint min, uint max, IntPtr module, WinEventProc proc, uint pid, uint tid, uint flags);
    [DllImport("user32.dll")] private static extern bool UnhookWinEvent(IntPtr hook);
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr window, StringBuilder text, int size);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr window, StringBuilder text, int size);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] private static extern bool PostThreadMessage(uint tid, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] private static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] private static extern bool ShowWindow(IntPtr window, int command);
    [DllImport("user32.dll")] private static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] private static extern bool AttachThreadInput(uint from, uint to, bool attach);
    private delegate bool EnumWindowProc(IntPtr window, IntPtr data);
    [DllImport("user32.dll")] private static extern bool EnumWindows(EnumWindowProc callback, IntPtr data);
    [DllImport("kernel32.dll")] private static extern uint GetCurrentThreadId();

    private static void OnWindow(IntPtr hook, uint kind, IntPtr window, int obj, int child, uint tid, uint time) {
        if (window == IntPtr.Zero || obj != 0 || child != 0 || (kind != 0x8000 && kind != 0x8002)) return;
        StringBuilder name = new StringBuilder(256), title = new StringBuilder(1024);
        GetClassName(window, name, name.Capacity);
        if (name.ToString() != "ConsoleWindowClass" && name.ToString() != "CASCADIA_HOSTING_WINDOW_CLASS") return;
        GetWindowText(window, title, title.Capacity);
        uint pid; GetWindowThreadProcessId(window, out pid);
        events.Enqueue(new Issue1WindowEvent { Time = DateTime.UtcNow.ToString("o"), Kind = kind == 0x8002 ? "window-show" : "window-create", ProcessId = pid, ClassName = name.ToString(), Title = title.ToString(), Visible = IsWindowVisible(window) });
    }

    public static void Start() {
        watcher = new ManagementEventWatcher(new WqlEventQuery("SELECT * FROM Win32_ProcessStartTrace WHERE ProcessName = 'git.exe' OR ProcessName = 'conhost.exe' OR ProcessName = 'OpenConsole.exe'"));
        watcher.EventArrived += delegate(object sender, EventArrivedEventArgs e) {
            events.Enqueue(new Issue1WindowEvent { Time = DateTime.UtcNow.ToString("o"), Kind = "process-start", Title = (string)e.NewEvent["ProcessName"], ProcessId = Convert.ToUInt32(e.NewEvent["ProcessID"]), ParentProcessId = Convert.ToUInt32(e.NewEvent["ParentProcessID"]) });
        };
        watcher.Start();
        thread = new Thread(delegate() {
            threadId = GetCurrentThreadId();
            IntPtr hook = SetWinEventHook(0x8000, 0x8002, IntPtr.Zero, callback, 0, 0, 0);
            ready.Set();
            Application.Run();
            UnhookWinEvent(hook);
        });
        thread.IsBackground = true;
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        ready.Wait();
    }
    public static Issue1WindowEvent[] Snapshot() { return events.ToArray(); }
    public static void Clear() { Issue1WindowEvent item; while(events.TryDequeue(out item)) {} }
    public static bool Focus(bool focus) {
        foreach(Process process in Process.GetProcessesByName("agentgroup")) {
            if(process.SessionId != Process.GetCurrentProcess().SessionId) continue;
            IntPtr window = process.MainWindowHandle;
            if (window == IntPtr.Zero) EnumWindows(delegate(IntPtr candidate, IntPtr data) {
                uint pid; GetWindowThreadProcessId(candidate, out pid);
                if (pid != process.Id) return true;
                StringBuilder title = new StringBuilder(256);
                GetWindowText(candidate, title, title.Capacity);
                if (title.ToString() != "AgentGroup") return true;
                window = candidate; return false;
            }, IntPtr.Zero);
            if (window == IntPtr.Zero) return false;
            uint unused;
            uint foregroundThread = GetWindowThreadProcessId(GetForegroundWindow(), out unused);
            uint currentThread = GetCurrentThreadId();
            bool attached = foregroundThread != currentThread && AttachThreadInput(currentThread, foregroundThread, true);
            ShowWindow(window, focus ? 9 : 6);
            if (focus) SetForegroundWindow(window);
            bool result = !focus || GetForegroundWindow() == window;
            if (attached) AttachThreadInput(currentThread, foregroundThread, false);
            return result;
        }
        return false;
    }
    public static void Stop() {
        watcher.Stop(); watcher.Dispose();
        PostThreadMessage(threadId, 0x0012, IntPtr.Zero, IntPtr.Zero);
        thread.Join(2000);
    }
}
'@

[Issue1Monitor]::Start()
$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, $Port)
$listener.Start()
try {
    while ($true) {
        $client = $listener.AcceptTcpClient()
        try {
            $stream = $client.GetStream()
            $reader = [IO.StreamReader]::new($stream, [Text.Encoding]::ASCII, $false, 1024, $true)
            $request = $reader.ReadLine()
            while ($reader.ReadLine()) {}
            $path = ($request -split ' ')[1]
            switch ($path) {
                '/clear' { [Issue1Monitor]::Clear(); $value = @{ ok = $true } }
                '/focus' { $value = @{ ok = [Issue1Monitor]::Focus($true) } }
                '/blur' { $value = @{ ok = [Issue1Monitor]::Focus($false) } }
                default { $value = @{ events = @([Issue1Monitor]::Snapshot()); error = $lastError } }
            }
            $body = [Text.Encoding]::UTF8.GetBytes(($value | ConvertTo-Json -Depth 6 -Compress))
            $header = [Text.Encoding]::ASCII.GetBytes("HTTP/1.1 200 OK" + [char]13 + [char]10 + "Content-Type: application/json" + [char]13 + [char]10 + "Content-Length: " + $body.Length + [char]13 + [char]10 + "Connection: close" + [char]13 + [char]10 + [char]13 + [char]10)
            $stream.Write($header, 0, $header.Length)
            $stream.Write($body, 0, $body.Length)
        } catch { $lastError = $_.ToString() }
        finally { $client.Dispose() }
        if ($path -eq '/stop') { break }
    }
} finally {
    $listener.Stop()
    [Issue1Monitor]::Stop()
}
