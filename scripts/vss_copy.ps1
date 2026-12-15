# Копирует заблокированные файлы через точку восстановления VSS (нужны права администратора).
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/vss_copy.ps1
#
# Копирует образец PST и кэш Chrome в dist\vss\, затем удаляет теневую копию.
param(
    [string]$OutDir = "dist\vss",
    [string]$PstDir = "$env:LOCALAPPDATA\Microsoft\Outlook",
    [string]$CacheDir = "$env:LOCALAPPDATA\Google\Chrome\User Data\Default\Cache"
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root $OutDir
New-Item -ItemType Directory -Force $out | Out-Null

Write-Host "== создание теневой копии C: =="
$class = [wmiclass]"root\cimv2:Win32_ShadowCopy"
$res = $class.Create("C:\", "ClientAccessible")
if ($res.ReturnValue -ne 0) { throw "Win32_ShadowCopy.Create вернул $($res.ReturnValue)" }
$shadowId = $res.ShadowID

$shadow = Get-WmiObject Win32_ShadowCopy | Where-Object { $_.ID -eq $shadowId }
if (-not $shadow) { throw "теневая копия $shadowId не найдена" }
$device = $shadow.DeviceObject
Write-Host "теневой том: $device"

try {
    $shadowRoot = $device + "\"

    # 1) PST (может быть занят Outlook).
    Get-ChildItem -LiteralPath $PstDir -Filter *.pst -ErrorAction SilentlyContinue | ForEach-Object {
        $rel = $_.FullName.Substring(3)  # без "C:\"
        $src = $shadowRoot + $rel
        $dst = Join-Path $out $_.Name
        Copy-Item -LiteralPath $src -Destination $dst -Force
        Write-Host ("PST: {0} -> {1} ({2} КБ)" -f $_.Name, $dst, [math]::Round((Get-Item $dst).Length / 1KB))
    }

    # 2) Кэш Chrome (Cache_Data + index).
    if (Test-Path -LiteralPath $CacheDir) {
        $destCache = Join-Path $out "chrome_cache"
        New-Item -ItemType Directory -Force $destCache | Out-Null
        foreach ($sub in @("Cache_Data", "index")) {
            $rel = Join-Path $CacheDir $sub
            if (-not (Test-Path -LiteralPath $rel)) { continue }
            $shadowRel = $rel.Substring(3)
            if (Test-Path -LiteralPath $shadowRel -PathType Leaf) {
                Copy-Item -LiteralPath ($shadowRoot + $shadowRel) -Destination (Join-Path $destCache $sub) -Force
            } else {
                Copy-Item -LiteralPath ($shadowRoot + $shadowRel) -Destination $destCache -Recurse -Force
            }
        }
        $n = (Get-ChildItem $destCache -Recurse -File | Measure-Object).Count
        Write-Host "кэш Chrome: файлов $n -> $destCache"
    } else {
        Write-Host "кэш Chrome не найден: $CacheDir"
    }
}
finally {
    Write-Host "== удаление теневой копии =="
    $shadow.Delete() | Out-Null
}
Write-Host "готово: $out"
