$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    Write-Host "==> Running unit tests..." -ForegroundColor Cyan
    cargo test
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "==> Building release binaries (iCue Sync Connector)..." -ForegroundColor Cyan
    cargo build --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "==> Building standalone GUI installer..." -ForegroundColor Cyan
    cargo build --manifest-path "installer\Cargo.toml" --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $distDir = Join-Path $repoRoot "dist"
    New-Item -ItemType Directory -Force -Path $distDir | Out-Null
    $setupSrc = Join-Path $repoRoot "installer\target\release\iCue-Sync-Connector-Setup.exe"
    $setupDst = Join-Path $distDir "iCue-Sync-Connector-Setup.exe"
    Copy-Item -Path $setupSrc -Destination $setupDst -Force

    $sizeMb = [Math]::Round((Get-Item $setupDst).Length / 1MB, 2)
    Write-Host "==> Installer ready: $setupDst ($sizeMb MB)" -ForegroundColor Green
} finally {
    Pop-Location
}
