$ErrorActionPreference = "Stop"

Write-Host "Building LAN Flow for Windows (release)..." -ForegroundColor Cyan
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Host "Rust/Cargo not found. Install from https://rustup.rs and re-run this script." -ForegroundColor Red
    exit 1
}

cargo build --release

$exe = Join-Path $PSScriptRoot "target\release\lan-flow.exe"
Write-Host ""
Write-Host "Build complete: $exe" -ForegroundColor Green
Write-Host ""
Write-Host "Optional (run PowerShell as Administrator to allow incoming LAN connections & discovery):" -ForegroundColor Yellow
Write-Host '  netsh advfirewall firewall add rule name="LAN Flow Input (TCP 24800)" dir=in action=allow protocol=TCP localport=24800'
Write-Host '  netsh advfirewall firewall add rule name="LAN Flow Discovery (UDP 24801)" dir=in action=allow protocol=UDP localport=24801'
