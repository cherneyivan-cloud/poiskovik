# Собирает релизный zip-дистрибутив в dist/: exe + README + документация.
# Запуск: powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $version = (Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"(.+)"').Matches[0].Groups[1].Value
    Write-Host "== сборка release (версия $version) =="
    cargo build --release --features gui --bin poiskovik
    if ($LASTEXITCODE -ne 0) { exit 1 }

    $dist = Join-Path $root 'dist'
    $stage = Join-Path $dist "poiskovik-$version"
    if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
    New-Item -ItemType Directory -Force $stage | Out-Null

    Copy-Item (Join-Path $root 'target\release\poiskovik.exe') $stage -Force
    Copy-Item (Join-Path $root 'README.md') $stage -Force
    if (Test-Path (Join-Path $root 'THIRD_PARTY_NOTICES.md')) {
        Copy-Item (Join-Path $root 'THIRD_PARTY_NOTICES.md') $stage -Force
    }
    Copy-Item (Join-Path $root 'scripts\install.ps1') $stage -Force
    New-Item -ItemType Directory -Force (Join-Path $stage 'docs') | Out-Null
    Copy-Item (Join-Path $root 'docs\*.md') (Join-Path $stage 'docs') -Force
    Get-ChildItem (Join-Path $root 'docs') -File | Where-Object { $_.Extension -in '.png', '.jpg', '.svg' } |
        Copy-Item -Destination (Join-Path $stage 'docs') -Force

    $zip = Join-Path $dist "poiskovik-$version-win64.zip"
    if (Test-Path $zip) {
        try {
            Remove-Item $zip -Force -ErrorAction Stop
        }
        catch {
            # Файл может держать индексатор/антивирус (например, Google Desktop читает dist).
            $fallback = Join-Path $dist ("build-" + (Get-Date -Format 'yyyyMMdd-HHmmss'))
            New-Item -ItemType Directory -Force $fallback | Out-Null
            Write-Warning "старый архив занят, новый будет в $fallback"
            $zip = Join-Path $fallback "poiskovik-$version-win64.zip"
        }
    }
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -Force
    Write-Host "Готово: $zip"
    Get-Item $zip | ForEach-Object { "размер: {0:N1} КБ" -f ($_.Length / 1KB) }

    # MSI (если установлен WiX 4 через dotnet tool).
    $wix = Join-Path $env:USERPROFILE ".dotnet\tools\wix.exe"
    if (Test-Path $wix) {
        Write-Host "== MSI (WiX) =="
        $msi = Join-Path (Split-Path -Parent $zip) "poiskovik-$version.msi"
        & $wix build (Join-Path $root 'installer\poiskovik.wxs') -d "Version=$version" -o $msi
        if ($LASTEXITCODE -ne 0) { Write-Host "MSI не собран" }
    }
    else {
        Write-Host "WiX не найден — MSI пропущен (dotnet tool install --global wix --version 4.0.6)"
    }
}
finally {
    Pop-Location
}
