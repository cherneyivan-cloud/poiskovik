# Signs the built MSI/EXE with a code-signing certificate.
# Real certificate: pass -Thumbprint <sha1> (CurrentUser\My or LocalMachine\My).
# Dev/self-signed:   pass -SelfSigned to create a temporary CurrentUser code-signing cert.
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/sign.ps1 -Thumbprint <sha1>
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/sign.ps1 -SelfSigned
param(
    [string]$Thumbprint,
    [switch]$SelfSigned,
    [string]$Msi = "dist\poiskovik-0.2.40.msi",
    [string[]]$Exe = @("target\release\poiskovik.exe"),
    [switch]$NoTimestamp
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if ($SelfSigned) {
        $cert = New-SelfSignedCertificate -Type CodeSigningCert `
            -Subject "CN=poiskovik dev" -CertStoreLocation Cert:\CurrentUser\My `
            -KeyExportPolicy Exportable -KeyAlgorithm RSA -KeyLength 2048 -HashAlgorithm SHA256
        $Thumbprint = $cert.Thumbprint
        Write-Host "Создан self-signed сертификат: $Thumbprint (CurrentUser\My)"
    }
    if (-not $Thumbprint) { throw "Укажите -Thumbprint или -SelfSigned" }

    $signtool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Directory |
        Sort-Object Name -Descending |
        ForEach-Object { Join-Path $_.FullName "x64\signtool.exe" } |
        Where-Object { Test-Path $_ } |
        Select-Object -First 1
    if (-not $signtool) { throw "signtool.exe не найден (Windows SDK)" }

    $files = @(@($Msi) + $Exe) | Where-Object { Test-Path $_ }
    if (-not $files) { throw "Нет файлов для подписи" }

    foreach ($file in $files) {
        $signArgs = @("sign", "/sha1", $Thumbprint, "/fd", "SHA256")
        if (-not $NoTimestamp) {
            $signArgs += @("/td", "SHA256", "/tr", "http://timestamp.digicert.com")
        }
        $signArgs += $file
        Write-Host "== подпись $file =="
        & $signtool @signArgs
        if ($LASTEXITCODE -ne 0) { throw "signtool failed for $file" }
    }
    Write-Host "Готово."
}
finally {
    Pop-Location
}
