$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    $iconPath = Join-Path $repoRoot "assets\app.ico"
    $embedScript = Join-Path $PSScriptRoot "embed-icon.ps1"
    if (-not (Test-Path $iconPath)) {
        Write-Host "==> Generating assets/app.ico..." -ForegroundColor Cyan
        python (Join-Path $PSScriptRoot "generate-icon.py")
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }

    Write-Host "==> Running unit tests..." -ForegroundColor Cyan
    cargo test
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "==> Building release binaries (iCue Sync Connector)..." -ForegroundColor Cyan
    cargo build --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "==> Embedding app icon into release executables..." -ForegroundColor Cyan
    & $embedScript -ExePath (Join-Path $repoRoot "target\release\icue-sync-connector-tray.exe") -IconPath $iconPath
    & $embedScript -ExePath (Join-Path $repoRoot "target\release\icue-sync-connector.exe") -IconPath $iconPath

    Write-Host "==> Building standalone GUI installer..." -ForegroundColor Cyan
    cargo build --manifest-path "installer\Cargo.toml" --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $distDir = Join-Path $repoRoot "dist"
    New-Item -ItemType Directory -Force -Path $distDir | Out-Null
    $setupSrc = Join-Path $repoRoot "installer\target\release\iCue-Sync-Connector-Setup.exe"
    $setupDst = Join-Path $distDir "iCue-Sync-Connector-Setup.exe"
    Copy-Item -Path $setupSrc -Destination $setupDst -Force
    & $embedScript -ExePath $setupDst -IconPath $iconPath

    $sizeMb = [Math]::Round((Get-Item $setupDst).Length / 1MB, 2)
    Write-Host "==> Installer ready: $setupDst ($sizeMb MB)" -ForegroundColor Green
} finally {
    Pop-Location
}
