# Build LumaCam (release) and put LumaCam.exe next to this script.
#   powershell -ExecutionPolicy Bypass -File build.ps1 [-Test]
# Needs: Rust (rustup, gnu toolchain) and WinLibs MinGW (winget install BrechtSanders.WinLibs.POSIX.UCRT).
# (ASCII only: Windows PowerShell 5.1 reads scripts without BOM as ANSI.)
param([switch]$Test)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$gcc = Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages" -Recurse -Filter gcc.exe -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match 'mingw64\\bin' } | Select-Object -First 1
if (-not $gcc) { Write-Output "MinGW not found: winget install BrechtSanders.WinLibs.POSIX.UCRT"; exit 1 }
$env:PATH = "$env:USERPROFILE\.cargo\bin;$($gcc.DirectoryName);$env:PATH"
$env:CMAKE_GENERATOR = 'Ninja'
# dlltool comes from MinGW; local paths (user name included) must not end up inside the exe
$sep = [string][char]0x1f
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-C', "dlltool=$($gcc.DirectoryName)\dlltool.exe",
    "--remap-path-prefix=$env:USERPROFILE\.cargo=cargo",
    "--remap-path-prefix=$env:USERPROFILE\.rustup=rustup",
    "--remap-path-prefix=$PSScriptRoot=lumacam"
) -join $sep
if ("$env:USERPROFILE$PSScriptRoot" -notmatch ' ') {
    $env:CFLAGS = "-ffile-prefix-map=$($env:USERPROFILE -replace '\\', '/')=. -ffile-prefix-map=$($PSScriptRoot -replace '\\', '/')=."
}
if ($Test) {
    cargo test --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
try {
    Copy-Item target\release\lumacam.exe LumaCam.exe -Force
    Write-Output "ok: $PSScriptRoot\LumaCam.exe"
} catch {
    Write-Output "LumaCam.exe is running - close it and run build.ps1 again (new build is in target\release\lumacam.exe)"
    exit 2
}
