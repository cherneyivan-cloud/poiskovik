# Performance gate: builds and runs deterministic synthetic perf_gate example.
# Usage: pwsh -File scripts/perf_gate.ps1
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    Write-Host "== cargo build --release --example perf_gate =="
    cargo build --release --example perf_gate
    if ($LASTEXITCODE -ne 0) { exit 1 }
    Write-Host "== perf_gate =="
    cargo run --release --quiet --example perf_gate
    if ($LASTEXITCODE -ne 0) { exit 1 }
    Write-Host "perf_gate: OK"
} finally {
    Pop-Location
}
