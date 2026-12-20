# Копирует заблокированные файлы через точку восстановления VSS (нужны права администратора).
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/vss_copy.ps1
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/vss_copy.ps1 -OutDir "D:\tmp\outlook"
#
# Копирует PST/OST Outlook и кэш Chrome во временный каталог (по умолчанию —
# %TEMP%\poiskovik-vss), затем удаляет теневую копию. Выходной каталог можно
# передать параметром -OutDir (относительный путь считается от корня проекта).
param(
    [string]$OutDir = "",
    [string]$PstDir = "$env:LOCALAPPDATA\Microsoft\Outlook",
    [string]$CacheDir = "$env:LOCALAPPDATA\Google\Chrome\User Data\Default\Cache"
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $out = Join-Path $env:TEMP "poiskovik-vss"
} elseif ([System.IO.Path]::IsPathRooted($OutDir)) {
    $out = $OutDir
} else {
    $out = Join-Path $root $OutDir
}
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

    # 1) Хранилища Outlook: PST (личные папки) и OST (кэш Exchange/IMAP).
    # Они могут быть заняты запущенным Outlook, поэтому читаем из теневой копии.
    Get-ChildItem -LiteralPath $PstDir -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Extension -in @(".pst", ".ost") } |
        ForEach-Object {
            $rel = $_.FullName.Substring(3)  # без "C:\"
            $src = $shadowRoot + $rel
            if (-not (Test-Path -LiteralPath $src)) { return }
            $dst = Join-Path $out $_.Name
            Copy-Item -LiteralPath $src -Destination $dst -Force
            $kind = if ($_.Extension -ieq ".ost") { "OST" } else { "PST" }
            Write-Host ("{0}: {1} -> {2} ({3} КБ)" -f $kind, $_.Name, $dst, [math]::Round((Get-Item $dst).Length / 1KB))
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
