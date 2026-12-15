<#
.SYNOPSIS
  Снимает эталонный порядок результатов из Google Desktop через COM Query API.

.DESCRIPTION
  Выполняет запросы к локальному индексу Google Desktop и сохраняет порядок
  результатов (по релевантности или по дате) в JSONL для сравнения с нашим движком.

  Регистрация плагина НЕ нужна: интерфейс IGoogleDesktopQueryAPI имеет метод
      Query(cookie:int, Query:string, category:VARIANT, ranking:VARIANT)
  и работает с cookie = 0. Проверено на живой установке:
      ranking = 0  -> RELEVANCE (порядок отличается от HTTP-API)
      ranking = 1  -> RECENCY   (совпадает с HTTP/XML-API)
  category = $null (VT_EMPTY) означает «все категории»; пустую строку передавать нельзя
  (E_INVALIDARG).

  Старый путь через Registrar/RegisterPlugin (read-only плагин) оставлен под флагом
  -UseRegistration: на этой машине он отклоняется ("Invalid component description"),
  но может работать в другой сборке GDS.

  Требует: запущенный Google Desktop (COM-сервер активен).

.PARAMETER Queries
  Список поисковых запросов.

.PARAMETER Root
  Если задан — из результатов оставляются только пути под этим каталогом
  (чтобы сравнивать на том же наборе документов, что индексирует наш движок).

.PARAMETER Ranking
  relevance (по умолчанию, ranking=0) или recency (ranking=1).

.PARAMETER Num
  Максимум результатов на запрос (по умолчанию 50).

.PARAMETER Out
  Файл вывода JSONL (по умолчанию tests/golden/gds_relevance.jsonl).

.PARAMETER PluginId
  GUID плагина для -UseRegistration. Если не задан — берётся из tools/gds-plugin-id.txt
  или создаётся.

.PARAMETER UseRegistration
  Использовать регистрацию плагина (Registrar) вместо прямого Query(cookie=0).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools/gds-oracle.ps1 `
    -Queries "test","iterator" -Root C:\path\to\corpus -Ranking relevance
#>
[CmdletBinding()]
param(
    [string[]]$Queries = @("test"),
    [string]$Root = "",
    [ValidateSet("relevance", "recency")][string]$Ranking = "relevance",
    [int]$Num = 50,
    [string]$Out = "",
    [string]$PluginId = "",
    [switch]$UseRegistration
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent $scriptDir

# Список запросов можно передать и как массив, и одной строкой через запятую
# (при запуске через `-File` PowerShell не разбирает массив аргументов).
$Queries = @(
    $Queries |
        ForEach-Object { $_ -split ',' } |
        ForEach-Object { $_.Trim() } |
        Where-Object { $_ }
)
if ($Queries.Count -eq 0) { throw "не заданы запросы (-Queries)" }

if ([string]::IsNullOrWhiteSpace($Out)) {
    $Out = Join-Path $repoRoot "tests\golden\gds_relevance.jsonl"
}

# RELEVANCE_RANKING = 0, RECENCY_RANKING = 1 (подтверждено живым сравнением с HTTP-API).
$RankingConst = if ($Ranking -eq "relevance") { 0 } else { 1 }

# --- COM-хелперы ---
function Invoke-Com {
    param([Parameter(Mandatory)][object]$Obj, [Parameter(Mandatory)][string]$Method, [object[]]$Arguments = @())
    return $Obj.GetType().InvokeMember(
        $Method,
        [System.Reflection.BindingFlags]::InvokeMethod,
        $null, $Obj, $Arguments
    )
}

function Get-ComProp {
    param([Parameter(Mandatory)][object]$Obj, [Parameter(Mandatory)][string]$Name)
    try {
        return $Obj.GetType().InvokeMember(
            $Name,
            [System.Reflection.BindingFlags]::GetProperty,
            $null, $Obj, $null
        )
    } catch {
        return $null
    }
}

function Get-ItemProp {
    param([Parameter(Mandatory)][object]$Item, [Parameter(Mandatory)][string]$Name)
    # Нативный интерфейс — метод GetProperty; если его нет — обращение к свойству.
    try {
        return (Invoke-Com $Item "GetProperty" @($Name))
    } catch {
        return (Get-ComProp $Item $Name)
    }
}

$qapi = New-Object -ComObject GoogleDesktop.QueryAPI
$cookie = 0

if ($UseRegistration) {
    # --- Регистрация read-only плагина (старый путь; может быть запрещена политикой) ---
    if ([string]::IsNullOrWhiteSpace($PluginId)) {
        $idFile = Join-Path $scriptDir "gds-plugin-id.txt"
        if (Test-Path $idFile) {
            $PluginId = (Get-Content $idFile -Raw).Trim()
        } else {
            $PluginId = "{" + ([guid]::NewGuid().ToString().ToUpper()) + "}"
            Set-Content -Path $idFile -Value $PluginId -Encoding ASCII
        }
    }
    Write-Host "PluginId: $PluginId"
    $registrar = New-Object -ComObject GoogleDesktop.Registrar
    Invoke-Com $registrar "StartComponentRegistration" @($PluginId, "poiskovik oracle calibration (read-only)") | Out-Null
    $regObj = Invoke-Com $registrar "GetRegistrationInterface" @("GoogleDesktop.QueryRegistration")
    $cookie = Invoke-Com $regObj "RegisterPlugin" @($PluginId, $true)
    Invoke-Com $registrar "FinishComponentRegistration" | Out-Null
    Write-Host "cookie: $cookie"
} else {
    Write-Host "Прямой Query API (cookie=0), плагин не регистрируется"
}

function Invoke-Query {
    param([string]$QueryText)
    # 4 аргумента: cookie, query, category(VARIANT), ranking(VARIANT).
    # category = $null (VT_EMPTY) = все категории.
    return (Invoke-Com $qapi "Query" @($cookie, $QueryText, $null, $RankingConst))
}

# --- Обработка запросов ---
$rootNorm = if ([string]::IsNullOrWhiteSpace($Root)) { $null } else { $Root.TrimEnd('\').ToLowerInvariant() }
$lines = New-Object System.Collections.Generic.List[string]

function Test-UnderRoot {
    param([string]$uri)
    if (-not $rootNorm) { return $true }
    if ([string]::IsNullOrWhiteSpace($uri)) { return $false }
    $u = $uri.ToLowerInvariant()
    if ($u.StartsWith("file:///")) {
        $u = $u.Substring(8).Replace('/', '\')
    }
    return ($u.StartsWith($rootNorm + '\') -or $u -eq $rootNorm)
}

foreach ($q in $Queries) {
    Write-Host "Запрос: '$q' ($Ranking)"
    $results = New-Object System.Collections.Generic.List[object]
    try {
        $set = Invoke-Query $q
        $order = 0
        while ($order -lt $Num) {
            $item = Invoke-Com $set "Next"
            if ($null -eq $item) { break }
            $uri = [string](Get-ItemProp $item "uri")
            if ([string]::IsNullOrWhiteSpace($uri)) { $uri = [string](Get-ItemProp $item "url") }
            if (-not (Test-UnderRoot $uri)) {
                continue  # вне нашего набора документов
            }
            $results.Add([ordered]@{
                order    = $order
                title    = [string](Get-ItemProp $item "title")
                uri      = $uri
                category = [string](Get-ItemProp $item "schema")
            })
            $order++
        }
    } catch {
        Write-Warning "Запрос '$q' не выполнен: $($_.Exception.Message)"
    }

    $record = [ordered]@{
        query   = $q
        ranking = $Ranking
        root    = $Root
        results = $results
    }
    $lines.Add(($record | ConvertTo-Json -Depth 6 -Compress))
    Write-Host "  результатов: $($results.Count)"
}

# Запись без BOM (PowerShell 5.1 добавляет BOM в UTF8).
[System.IO.File]::WriteAllLines($Out, $lines, (New-Object System.Text.UTF8Encoding($false)))
Write-Host "Сохранено: $Out"
