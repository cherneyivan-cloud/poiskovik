# Устанавливает «Поисковик»: релизная сборка + копирование в %LOCALAPPDATA%\poiskovik\bin.
# Запуск: pwsh -File scripts/install.ps1
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    Write-Host "== сборка release =="
    cargo build --release --features gui --bin poiskovik
    if ($LASTEXITCODE -ne 0) { exit 1 }

    $binDir = Join-Path $env:LOCALAPPDATA 'poiskovik\bin'
    New-Item -ItemType Directory -Force -Path $binDir | Out-Null
    Copy-Item (Join-Path $root 'target\release\poiskovik.exe') $binDir -Force
    Write-Host "Установлено: $binDir\poiskovik.exe"
    Write-Host ""
    Write-Host "Быстрый старт:"
    Write-Host "  $binDir\poiskovik.exe"
}
finally {
    Pop-Location
}
