# Живая проверка watcher на Windows: создание, изменение и удаление файла.
# Запуск: powershell -NoProfile -ExecutionPolicy Bypass -File scripts\watch_smoke.ps1
$ErrorActionPreference = 'Stop'
$bin = (Resolve-Path (Join-Path $PSScriptRoot '..\target\release\poiskovik-cli.exe')).Path
$work = Join-Path $env:TEMP ("poiskovik_watch_smoke_" + [guid]::NewGuid().ToString('N'))
$corpus = Join-Path $work 'corpus'
$index = Join-Path $work 'index'
New-Item -ItemType Directory -Force $corpus, $index | Out-Null
$watch = $null

function Search-Json([string]$q) {
    return (& $bin --index-dir $index search $q --json 2>$null)
}

function Wait-For([scriptblock]$check, [int]$seconds = 20) {
    for ($i = 1; $i -le $seconds; $i++) {
        Start-Sleep -Seconds 1
        if (& $check) { return $i }
    }
    return 0
}

try {
    & $bin --index-dir $index index $corpus | Out-Null
    $watch = Start-Process -FilePath $bin `
        -ArgumentList '--index-dir', "`"$index`"", 'watch', "`"$corpus`"", '--debounce', '1' `
        -PassThru -RedirectStandardOutput (Join-Path $work 'watch.log') -WindowStyle Hidden
    Start-Sleep -Seconds 2

    # 1) Создание.
    Set-Content -Path (Join-Path $corpus 'new.txt') -Value 'needlewatch alpha' -Encoding UTF8
    $sec = Wait-For { (Search-Json 'needlewatch') -match 'new.txt' }
    if ($sec -eq 0) { throw 'новый файл не попал в индекс' }
    Write-Host "watch create: OK (${sec} с)"

    # 2) Изменение.
    Set-Content -Path (Join-Path $corpus 'new.txt') -Value 'zebraupdate beta' -Encoding UTF8
    $sec = Wait-For { (Search-Json 'zebraupdate') -match 'new.txt' }
    if ($sec -eq 0) { throw 'изменённый файл не переиндексирован' }
    Write-Host "watch update: OK (${sec} с)"

    # 3) Удаление.
    [System.IO.File]::Delete((Join-Path $corpus 'new.txt'))
    $sec = Wait-For { (Search-Json 'zebraupdate') -notmatch 'new.txt' }
    if ($sec -eq 0) { throw 'удалённый файл остался в индексе' }
    Write-Host "watch delete: OK (${sec} с)"

    $log = Get-Content (Join-Path $work 'watch.log') -Raw -Encoding UTF8
    if ($log -match 'перечитано файлов: 1') {
        Write-Host 'watch: точечная переиндексация (перечитано файлов: 1)'
    }
}
finally {
    if ($watch -and -not $watch.HasExited) { Stop-Process -Id $watch.Id -Force -ErrorAction SilentlyContinue }
    try {
        if ([System.IO.Directory]::Exists($work)) { [System.IO.Directory]::Delete($work, $true) }
    }
    catch { }
}
