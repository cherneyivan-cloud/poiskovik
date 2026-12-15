# Инструменты эталонной калибровки (Google Desktop COM Query API)

Набор снимает эталонный **порядок результатов по релевантности** из оригинального
Google Desktop и сравнивает его с нашим движком на общем множестве документов.

Официальный путь: HTTP/XML-API оригинала всегда сортирует по дате, а **COM Query API**
принимает параметр `ranking` (`RELEVANCE_RANKING = 0`, `RECENCY_RANKING = 1`) — только
через него можно получить порядок по релевантности.

## Файлы

- `gds-oracle.ps1` — регистрирует read-only плагин Query API, выполняет запросы,
  сохраняет порядок результатов в JSONL (без BOM).
- `../examples/compare_oracle.rs` — сканирует тот же каталог нашим движком и сравнивает
  порядок на пересечении путей: `top-N overlap` и `τ Кендалла`.

## Требования и предосторожности

- **Google Desktop должен быть запущен** (COM-сервер активен).
- Регистрация плагина может потребовать **подтверждения пользователя** в UI.
- На рабочей машине GDS индексирует личные данные (например, `Downloads`); для калибровки
  безопаснее **VM или отдельный пользователь Windows с чистым профилем** (пустой
  `Downloads`, целевой корпус в `Documents`).
- Процесс GDS защищён от завершения; не пытайтесь убить его принудительно.

## 1. Снять эталон

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File tools/gds-oracle.ps1 `
  -Queries "gadmarc","report","quarterly report" `
  -Root "C:\path\to\corpus" `
  -Ranking relevance `
  -Num 50 `
  -Out tests\golden\gds_relevance.jsonl
```

- `-Root` необязателен: если задан, в результат попадают только пути под этим каталогом
  (совпадает с тем, что индексирует наш движок).
- `-Ranking relevance|recency`.
- GUID плагина сохраняется в `tools/gds-plugin-id.txt` (стабильная регистрация).

Формат строки (`gds_relevance.jsonl`):
```json
{"query":"...","ranking":"relevance","root":"...","results":[
  {"order":0,"title":"...","uri":"...","category":"..."}, ...]}
```

## 2. Сравнить с нашим движком

```powershell
cargo run --release --example compare_oracle -- `
  --root "C:\path\to\corpus" `
  --oracle tests\golden\gds_relevance.jsonl `
  --top 10
```

Вывод по каждому запросу: `top-N overlap` и `τ Кендалла`; в конце — средние значения и
вердикт. `--recency` сравнивает режим по дате (там эталон обычно совпадает лучше).

## 3. Скорректировать веса

По результатам править `docs/ranking.md` и `W_*` в `src/search/index.rs`, затем:
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/gate.ps1
```

## Ограничения

- Query API отдаёт свойства `uri`, `title`, `schema` (категорию); релевантный балл не
  раскрывается — сравнивается только **порядок**.
- Часть запросов может не выполниться без подтверждения регистрации плагина.
