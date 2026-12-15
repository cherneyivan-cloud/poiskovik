#!/usr/bin/env bash
# Сравнивает холодный поиск с mmap-снимком postings.bin и без него.
# Запуск: bash scripts/snapshot_bench.sh [бинарник] [число файлов]
set -euo pipefail

BIN="${1:-./target/release/poiskovik-cli}"
N="${2:-20000}"
WORK="$(mktemp -d)"
CORPUS="$WORK/corpus"
INDEX="$WORK/index"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$CORPUS"
echo "генерация $N файлов…"
for i in $(seq 1 "$N"); do
    printf 'alpha beta gamma needle%s\n' "$i" > "$CORPUS/f$i.txt"
done

/usr/bin/time -f "index: %e с (user %U)" "$BIN" --index-dir "$INDEX" index "$CORPUS" > /dev/null
echo "размер индекса: $(du -sh "$INDEX" | cut -f1)"
ls -la "$INDEX" | awk '{print "  " $5, $9}' | tail -5

echo "== поиск со снимком postings.bin =="
for _ in 1 2 3; do
    /usr/bin/time -f "  %e с (user %U)" "$BIN" --index-dir "$INDEX" search needle19999 -n 5 > /dev/null
done

rm -f "$INDEX/postings.bin"
echo "== поиск без снимка (перетокенизация индекса) =="
# Первый запуск пересобирает индекс, второй — уже тёплый (снимок не сохраняется: search).
for _ in 1 2 3; do
    /usr/bin/time -f "  %e с (user %U)" "$BIN" --index-dir "$INDEX" search needle19999 -n 5 > /dev/null
done
