# Runs the GDS oracle (32-bit COM) and compares it with our engine.
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/calibrate.ps1 `
#     -Root "C:\path\to\corpus" -Queries "gadmarc,report" [-Recency]
param(
    [Parameter(Mandatory = $true)][string]$Root,
    [string]$Queries = "gadmarc",
    [string]$Out = "tests\golden\gds_relevance.jsonl",
    [switch]$Recency
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    if (-not (Test-Path -LiteralPath $Root)) { throw "root not found: $Root" }

    $ranking = if ($Recency) { "recency" } else { "relevance" }
    $queryList = $Queries.Split(',') | ForEach-Object { $_.Trim() } | Where-Object { $_ }
    $ps32 = Join-Path $env:SystemRoot 'SysWOW64\WindowsPowerShell\v1.0\powershell.exe'
    if (-not (Test-Path $ps32)) { throw "32-bit PowerShell not found: $ps32" }

    Write-Host "== GDS oracle ($ranking) =="
    # Запросы одной строкой через запятую: при запуске через `-File` массив не разбирается.
    & $ps32 -NoProfile -ExecutionPolicy Bypass -File (Join-Path $repoRoot 'tools\gds-oracle.ps1') `
        -Queries ($queryList -join ',') -Root $Root -Ranking $ranking -Num 100 -Out (Join-Path $repoRoot $Out)
    if ($LASTEXITCODE -ne 0) { throw "oracle failed (is Google Desktop running?)" }

    Write-Host "== compare with poiskovik =="
    $cargoArgs = @("run", "--release", "--quiet", "--example", "compare_oracle", "--",
        "--root", $Root, "--oracle", (Join-Path $repoRoot $Out), "--top", "10")
    if ($Recency) { $cargoArgs += "--recency" }
    & cargo @cargoArgs
}
finally {
    Pop-Location
}
