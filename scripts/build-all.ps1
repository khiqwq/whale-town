# =============================================================================
# WhaleTown · Mingyue Cross-Platform Build Script (Windows PowerShell)
# Builds stripped LTO release binaries (`mingyue.exe` + `mingyue-desktop.exe`)
# and optionally checks cross-compilation targets (Linux / macOS / Android).
# =============================================================================
param(
    [switch]$CheckCrossTargets
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

Write-Host "[1/3] Running Rust workspace tests..." -ForegroundColor Cyan
cargo test --workspace

Write-Host "[2/3] Building stripped LTO release binaries (mingyue + mingyue-desktop)..." -ForegroundColor Cyan
cargo build --release -p mingyue-server

$cliBin = Join-Path $RepoRoot "target\release\mingyue.exe"
$guiBin = Join-Path $RepoRoot "target\release\mingyue-desktop.exe"
if (Test-Path $cliBin) {
    $sz = [math]::Round((Get-Item $cliBin).Length / 1MB, 2)
    Write-Host "  -> Built $cliBin ($sz MB)" -ForegroundColor Green
}
if (Test-Path $guiBin) {
    $sz = [math]::Round((Get-Item $guiBin).Length / 1MB, 2)
    Write-Host "  -> Built $guiBin ($sz MB, zero-console DWM-safe)" -ForegroundColor Green
}

if ($CheckCrossTargets) {
    Write-Host "[3/3] Verifying cross-platform Rust target compatibility..." -ForegroundColor Cyan
    foreach ($t in @("x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "aarch64-linux-android")) {
        rustup target add $t
        cargo check --workspace --target $t
        Write-Host "  -> Target $t passed cargo check!" -ForegroundColor Green
    }
}
