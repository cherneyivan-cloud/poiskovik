#!/usr/bin/env bash
# Дымовой тест `poiskovik watch` (Linux/macOS): новый файл должен попасть в индекс.
# Запуск: bash scripts/watch_smoke.sh [путь-к-бинарнику]
set -euo pipefail

BIN="${1:-./target/release/poiskovik-cli}"
WORK="$(mktemp -d)"
CORPUS="$WORK/corpus"
INDEX="$WORK/index"
WPID=""
cleanup() {
    if [ -n "$WPID" ]; then kill "$WPID" 2>/dev/null || true; fi
    rm -rf "$WORK"
}
trap cleanup EXIT

mkdir -p "$CORPUS"
"$BIN" --index-dir "$INDEX" index "$CORPUS" > /dev/null

"$BIN" --index-dir "$INDEX" watch "$CORPUS" --debounce 1 > "$WORK/watch.log" 2>&1 &
WPID=$!
sleep 2

printf 'needlewatch alpha\n' > "$CORPUS/new.txt"

for i in $(seq 1 20); do
    sleep 1
    if "$BIN" --index-dir "$INDEX" search needlewatch --json 2>/dev/null | grep -q 'new.txt'; then
        echo "watch: OK (новый файл в индексе через ${i} с)"
        exit 0
    fi
done

echo "FAIL: watcher не проиндексировал новый файл" >&2
tail -5 "$WORK/watch.log" >&2
exit 1
