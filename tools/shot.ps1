# Screenshot of the LumaCam window without showing it: the window is created off-screen and unfocused.
#   tools\shot.ps1 -Out shot.png -Tab 0 [-Scroll 300] [-NoPhone] [-Extra '--set show_grid=true --set compare_split=true']
# (ASCII only: Windows PowerShell 5.1 reads scripts without BOM as ANSI.)
param(
    [string]$Out = "shot.png",
    [int]$Tab = 0,
    [int]$Scroll = 0,
    [double]$After = 5,
    [switch]$NoPhone,
    [switch]$Release,
    [string]$Size = "1280x720",
    [string]$Extra = ''
)
$root = Split-Path -Parent $PSScriptRoot
if (Get-Process cs2, dota2 -ErrorAction SilentlyContinue) { Write-Output "a game is running - skipping (no windows while gaming)"; exit 3 }
$tmp = Join-Path $env:TEMP ("lumacam-shot-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Force $tmp | Out-Null
$emu = $null
if (-not $NoPhone) {
    $emu = Start-Process python -ArgumentList "$root\tools\phone_emu.py", '--port', '47471', '--fps', '60', '--jitter', '6', '--size', $Size, '--seconds', '40' `
        -WindowStyle Hidden -PassThru -RedirectStandardOutput "$tmp\emu.txt" -RedirectStandardError "$tmp\emu.err"
    Start-Sleep -Seconds 4
}
$exe = if ($Release) { "$root\target\release\lumacam.exe" } else { "$root\target\debug\lumacam.exe" }
$args2 = @('--config', "$tmp\settings.json", '--screenshot', $Out, '--shot-after', "$After", '--tab', "$Tab", '--scroll', "$Scroll",
    '--set', 'relay_port=47480', '--set', "resolution=$Size", '--set', "record_dir=$tmp")
if (-not $NoPhone) { $args2 += @('--host', '127.0.0.1', '--port', '47471') } else { $args2 += @('--set', 'connect_on_start=false') }
if ($Extra) { $args2 += ($Extra -split ' ') }
$p = Start-Process $exe -ArgumentList $args2 -PassThru -RedirectStandardOutput "$tmp\app.txt" -RedirectStandardError "$tmp\app.err"
if (-not $p.WaitForExit(40000)) { Stop-Process -Id $p.Id -Force; Write-Output "app did not exit by itself" }
if ($emu) { Stop-Process -Id $emu.Id -Force -ErrorAction SilentlyContinue }
Get-Content "$tmp\app.err" -ErrorAction SilentlyContinue | Select-Object -Last 12
Get-Content "$tmp\app.txt" -ErrorAction SilentlyContinue | Select-Object -Last 4
if (Test-Path $Out) { $len = (Get-Item $Out).Length; Write-Output "ok: $Out $len bytes" } else { Write-Output "no screenshot" }
