# gate: fmt + clippy (warnings as errors) + tests. Запуск: pwsh -File scripts/gate.ps1
$ErrorActionPreference = 'Stop'

Write-Host "== cargo fmt --check =="
cargo fmt --check
if ($LASTEXITCODE -ne 0) { exit 1 }

Write-Host "== cargo clippy -D warnings (с GUI) =="
cargo clippy --features gui --all-targets -- -D warnings
if ($LASTEXITCODE -ne 0) { exit 1 }

Write-Host "== cargo test (с GUI) =="
cargo test --features gui
if ($LASTEXITCODE -ne 0) { exit 1 }

Write-Host "gate: OK"
