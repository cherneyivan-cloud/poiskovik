#!/usr/bin/env bash
# Дымовой тест CLI на Linux/macOS: индексация, поиск, JSON, статус.
# Запуск: bash scripts/linux_smoke.sh [путь-к-бинарнику]
set -euo pipefail

BIN="${1:-./target/release/poiskovik-cli}"
WORK="$(mktemp -d)"
CORPUS="$WORK/corpus"
INDEX="$WORK/index"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$CORPUS/sub"
printf 'квартальный отчёт за 2026 год\nбюджет и план\n' > "$CORPUS/Отчёт 2026.txt"
printf 'alpha beta gamma\n' > "$CORPUS/sub/notes.txt"

fail() { echo "FAIL: $*" >&2; exit 1; }

echo "== index =="
"$BIN" --index-dir "$INDEX" index "$CORPUS" > "$WORK/index.log"
cat "$WORK/index.log"

echo "== search (кириллица) =="
"$BIN" --index-dir "$INDEX" search 'отчёт' -n 2 > "$WORK/search.log"
cat "$WORK/search.log"
grep -qi 'Отчёт 2026.txt' "$WORK/search.log" || fail "не найден файл с кириллицей"

echo "== search (json) =="
"$BIN" --index-dir "$INDEX" search 'notes' --json > "$WORK/search.json"
grep -q '"path"' "$WORK/search.json" || fail "в JSON нет пути"
grep -q 'notes.txt' "$WORK/search.json" || fail "JSON не содержит notes.txt"

echo "== status =="
"$BIN" --index-dir "$INDEX" status | head -4

echo "== повторный index (roots.json) =="
"$BIN" --index-dir "$INDEX" index > /dev/null
echo "OK"

echo "linux smoke: OK"
