# Memory growth of the LumaCam window in different window states (focused, unfocused, maximized on
# the 2nd monitor, covered by a fullscreen window, minimized). Shows windows - do not run during a game.
#   powershell -ExecutionPolicy Bypass -File tools\leak_check.ps1 [-Exe path] [-Seconds 10]
# (ASCII only: Windows PowerShell 5.1 reads scripts without BOM as ANSI.)
param([string]$Exe = "", [int]$Seconds = 10, [switch]$Keep)
$root = Split-Path -Parent $PSScriptRoot
if (-not $Exe) { $Exe = "$root\LumaCam.exe" }
if (Get-Process cs2, dota2 -ErrorAction SilentlyContinue) { Write-Output "a game is running - skipping"; exit 3 }
Add-Type -AssemblyName System.Windows.Forms
$sig = @'
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hgt, bool repaint);
[DllImport("user32.dll")] public static extern IntPtr GetShellWindow();
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
'@
$u = Add-Type -MemberDefinition $sig -Name U -Namespace LeakCheck -PassThru
Get-Process LumaCam -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Seconds 2
$p = Start-Process $Exe -WorkingDirectory (Split-Path $Exe) -PassThru
Start-Sleep -Seconds 9
$p.Refresh()
$h = $p.MainWindowHandle
function Measure-Growth($label) {
    Start-Sleep -Seconds 2
    $p.Refresh(); $m0 = $p.PrivateMemorySize64; $c0 = $p.TotalProcessorTime.TotalSeconds
    Start-Sleep -Seconds $Seconds
    $p.Refresh()
    $fg = if ($u::GetForegroundWindow() -eq $h) { 'in focus' } else { 'not in focus' }
    Write-Output ("{0,-44} {1,8:N1} MB/s   private {2,6:N0} MB   cpu {3,3:N0}%   ({4})" -f $label, (($p.PrivateMemorySize64 - $m0) / 1MB / $Seconds), ($p.PrivateMemorySize64 / 1MB), (($p.TotalProcessorTime.TotalSeconds - $c0) / $Seconds * 100), $fg)
}
Measure-Growth "1. window as started"
[void]$u::SetForegroundWindow($u::GetShellWindow())
Measure-Growth "2. same window, focus elsewhere"
$scr = [System.Windows.Forms.Screen]::AllScreens | Where-Object { -not $_.Primary } | Select-Object -First 1
if (-not $scr) { $scr = [System.Windows.Forms.Screen]::PrimaryScreen }
[void]$u::ShowWindow($h, 9); [void]$u::MoveWindow($h, $scr.Bounds.X + 60, $scr.Bounds.Y + 60, 1320, 820, $true); [void]$u::ShowWindow($h, 3)
[void]$u::SetForegroundWindow($u::GetShellWindow())
Measure-Growth "3. maximized on 2nd monitor, no focus"
$f = New-Object System.Windows.Forms.Form
$f.FormBorderStyle = 'None'; $f.StartPosition = 'Manual'; $f.Bounds = $scr.Bounds; $f.BackColor = 'Black'; $f.TopMost = $true; $f.ShowInTaskbar = $false
$f.Show(); [System.Windows.Forms.Application]::DoEvents()
Measure-Growth "4. covered by a fullscreen window"
$f.Close(); $f.Dispose()
[void]$u::ShowWindow($h, 6)
Measure-Growth "5. minimized"
[void]$u::ShowWindow($h, 9); [void]$u::MoveWindow($h, 120, 80, 1320, 820, $true)
Measure-Growth "6. restored"
if (-not $Keep) { [void]$p.CloseMainWindow(); if (-not $p.WaitForExit(5000)) { Stop-Process -Id $p.Id -Force } }
