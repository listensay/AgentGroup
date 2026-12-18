param(
    [string]$Root = 'C:/AgentGroup-issue1',
    [string]$AppPath,
    [string]$UserId = (Get-CimInstance Win32_ComputerSystem).UserName,
    [switch]$ExpectHidden
)

# Run in elevated Windows PowerShell with a signed-in desktop user.
# Requires the installed AgentGroup release, Git, and Node.js 22.13+.
# Creates a test repository/group and backs up the application database.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if (-not $UserId) { throw 'Sign in to the Windows desktop before running this test.' }
$node = (Get-Command node -ErrorAction Stop).Source
Get-Command git -ErrorAction Stop | Out-Null
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this script from an elevated Windows PowerShell.'
}
$sid = [Security.Principal.NTAccount]::new($UserId).Translate([Security.Principal.SecurityIdentifier]).Value
$profile = (Get-ItemProperty (Join-Path 'HKLM:/SOFTWARE/Microsoft/Windows NT/CurrentVersion/ProfileList' $sid)).ProfileImagePath
if (-not $AppPath) { $AppPath = Join-Path $profile 'AppData/Local/AgentGroup/agentgroup.exe' }
if (-not (Test-Path $AppPath)) { throw "AgentGroup executable not found: $AppPath" }
New-Item -ItemType Directory -Force $Root | Out-Null
foreach ($name in @('windows-git-console.mjs', 'windows-git-console.ps1', 'windows-git-console-run.ps1')) {
    $source = Join-Path $PSScriptRoot $name
    $destination = Join-Path $Root $name
    if ([IO.Path]::GetFullPath($source) -ne [IO.Path]::GetFullPath($destination)) {
        Copy-Item $source $destination -Force
    }
}
$launchFile = Join-Path $Root 'launch.ps1'
$launch = @'
$ErrorActionPreference = 'Stop'
$app = Get-Process agentgroup -ErrorAction SilentlyContinue | Where-Object SessionId -eq (Get-Process -Id $PID).SessionId
foreach ($process in $app) {
    $process.CloseMainWindow() | Out-Null
    if (-not $process.WaitForExit(10000)) { throw 'Close AgentGroup before running the test.' }
}
& '__NODE__' '__HARNESS__' --setup '--root=__ROOT__'
if ($LASTEXITCODE) { throw 'Fixture setup failed.' }
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = '--remote-debugging-port=9223'
Start-Process '__APP__'
'@
$launch = $launch.Replace('__NODE__', $node.Replace("'", "''")).Replace('__HARNESS__', (Join-Path $Root 'windows-git-console.mjs').Replace("'", "''")).Replace('__APP__', $AppPath.Replace("'", "''")).Replace('__ROOT__', $Root.Replace("'", "''"))
Set-Content $launchFile $launch -Encoding UTF8
$monitorFile = Join-Path $Root 'windows-git-console.ps1'
$monitorAction = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument ('-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File "' + $monitorFile + '"')
$launchAction = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument ('-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File "' + $launchFile + '"')
$monitorPrincipal = New-ScheduledTaskPrincipal -UserId $UserId -LogonType Interactive -RunLevel Highest
$launchPrincipal = New-ScheduledTaskPrincipal -UserId $UserId -LogonType Interactive -RunLevel Limited
try { Invoke-RestMethod http://127.0.0.1:9224/stop -TimeoutSec 2 | Out-Null } catch {}
Register-ScheduledTask -TaskName 'AgentGroupIssue1Monitor' -Action $monitorAction -Principal $monitorPrincipal -Force | Out-Null
Register-ScheduledTask -TaskName 'AgentGroupIssue1Launch' -Action $launchAction -Principal $launchPrincipal -Force | Out-Null
$exitCode = 1
try {
    Start-ScheduledTask -TaskName 'AgentGroupIssue1Monitor'
    $ready = $false
    for ($i = 0; $i -lt 100; $i++) {
        try { Invoke-RestMethod http://127.0.0.1:9224/clear -TimeoutSec 1 | Out-Null; $ready = $true; break } catch { Start-Sleep -Milliseconds 200 }
    }
    if (-not $ready) { throw 'Window/process monitor did not start.' }
    $previousLaunch = (Get-ScheduledTaskInfo -TaskName 'AgentGroupIssue1Launch').LastRunTime
    Start-ScheduledTask -TaskName 'AgentGroupIssue1Launch'
    $launched = $false
    for ($i = 0; $i -lt 400; $i++) {
        $info = Get-ScheduledTaskInfo -TaskName 'AgentGroupIssue1Launch'
        if ($info.LastRunTime -gt $previousLaunch -and (Get-ScheduledTask -TaskName 'AgentGroupIssue1Launch').State -ne 'Running') {
            if ($info.LastTaskResult -ne 0) { throw "Fixture/app launch failed: $($info.LastTaskResult)" }
            $launched = $true; break
        }
        Start-Sleep -Milliseconds 200
    }
    if (-not $launched) { throw 'Fixture/app launch timed out.' }
    $ready = $false
    for ($i = 0; $i -lt 150; $i++) {
        try {
            $pages = Invoke-RestMethod http://127.0.0.1:9223/json/list -TimeoutSec 1
            if ($pages | Where-Object { $_.url -like '*tauri.localhost*' }) { $ready = $true; break }
        } catch {}
        Start-Sleep -Milliseconds 200
    }
    if (-not $ready) { throw 'AgentGroup debugging endpoint did not start.' }
    $testArgs = @((Join-Path $Root 'windows-git-console.mjs'), '--startup', "--root=$Root")
    if ($ExpectHidden) { $testArgs += '--expect-hidden' }
    & $node @testArgs
    $exitCode = $LASTEXITCODE
} finally {
    try { Invoke-RestMethod http://127.0.0.1:9224/stop -TimeoutSec 2 | Out-Null } catch {}
    Unregister-ScheduledTask -TaskName 'AgentGroupIssue1Monitor' -Confirm:$false -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName 'AgentGroupIssue1Launch' -Confirm:$false -ErrorAction SilentlyContinue
}
exit $exitCode
