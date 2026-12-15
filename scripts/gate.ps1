# gate: fmt + clippy (warnings as errors) + tests. Запуск: pwsh -File scripts/gate.ps1
$ErrorActionPreference = 'Stop'

Write-Host "== cargo fmt --check =="
cargo fmt --check
if ($LASTEXITCODE -ne 0) { exit 1 }

Write-Host "== cargo clippy -D warnings =="
cargo clippy --all-targets -- -D warnings
if ($LASTEXITCODE -ne 0) { exit 1 }

Write-Host "== cargo test =="
cargo test
if ($LASTEXITCODE -ne 0) { exit 1 }

Write-Host "gate: OK"
