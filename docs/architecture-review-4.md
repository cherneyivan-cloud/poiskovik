# Архитектурный обзор poiskovik — раунд 4 (устранение архитектурного долга)

Дата: 2026-12-16. **Ревизия: после 0.2.36 (исправление архитектурного долга).**

Цель раунда — закрыть оставшийся долг из обзоров 1–3 и убрать накопленные
структурные проблемы: монолитные модули, дублирование форматирования, внешний
`sqlite3.exe` для WAL и отсутствие автоматических CI-гейтов.

## Что исправлено

### 1. P2-5 (SQLite): потоковое чтение и собственный WAL

- `src/indexer/history.rs`: `SqliteReader` больше не читает базу целиком в
  `Vec<u8>` (раньше — до 512 МБ). Файл открывается один раз, заголовок читается
  из первых 100 байт, страницы b-tree читаются с диска по требованию
  (`seek` + `read_exact`) в переиспользуемый буфер страницы. Память ридера не
  зависит от размера базы; защитный лимит файла поднят до 4 ГБ.
- Реализован собственный разбор `<db>-wal` (`open_wal_index`): проверяются
  magic/размер страницы/salt, кадры читаются последовательно, изменения
  применяются только после кадра с ненулевым `db_size` (commit), незакоммиченный
  хвост игнорируется. Страницы из закоммиченного WAL подменяют страницы
  основного файла в `SqliteReader::page`.
- Удалён внешний `sqlite3.exe` (`find_sqlite3`, `GDESKTOP_SQLITE3`,
  `wal_checkpoint(TRUNCATE)`): свежие данные истории/закладок/gloda читаются без
  стороннего бинаря. `prepare_db_copy` по-прежнему копирует `-wal`/`-shm`.
- Тест `wal_committed_frames_override_pages_without_external_sqlite3` проверяет
  подмену страницы закоммиченным кадром и игнорирование незакоммиченного.

### 2. A3: модуляризация монолитов

| Было | Стало |
|---|---|
| `src/bin/gui.rs` — 4640 строк (все UI, тема, платформа, тесты) | `gui.rs` — ядро `App` и хелперы; `gui/theme.rs` (палитра/иконка/шрифты), `gui/widgets.rs` (виджеты и векторные иконки), `gui/platform.rs` (URL/папки, веб-сервер, acrylic, сон/простой, singleton, автозапуск), `gui/blocking_hook.rs` (Win32 хук), `gui/palette.rs` (отрисовка окна), `gui/app_impl.rs` (`eframe::App`), `gui/index_job.rs`, `gui/watcher.rs`, `gui/tests.rs` |
| `src/storage/mod.rs` — 2270 строк | `storage/mod.rs` (индекс/снимок/замок/журналы), `storage/settings.rs` (настройки и корни), `storage/meta.rs` (`docs_meta`, контейнеры, ops-журнал), `storage/tests.rs` |
| `src/indexer/parsers.rs` — 3104 строки | `parsers.rs` (диспетчер, текст/HTML, DWG/PDF, медиа), `parsers/mail.rs` (EML/MBOX/MIME), `parsers/office.rs` (DOCX/XLSX/PPTX/ODF/FB2/EPUB/legacy/RTF/ICS/VCF), `parsers/workers.rs` (пул воркеров и протокол), тесты в `parsers/tests.rs` и `parsers/pool_tests.rs` |
| `src/main.rs` — 1669 строк | `main.rs` (CLI-схема, `clap`, диспетчер, main), `main/commands.rs` (импорт истории/закладок/кэша/почты, настройки, автозапуск, watch), `main/tests.rs` |
| `src/search/index.rs` | тесты вынесены в `src/search/index/tests.rs` |
| `src/indexer/mod.rs` | тесты вынесены в `src/indexer/tests.rs` |
| `src/web.rs` | тесты остались локально; общие форматтеры вынесены |

### 3. Общее форматирование вместо копий GUI/веб

- Добавлен `src/format.rs`: `human_size`, `human_age`/`human_age_at`,
  `format_date_ms` (локальная дата Windows с UTC-fallback), `format_date_utc`,
  `now_ms`, `snippet_kind`.
- Удалены дубли `human_size_web`/`format_date_ms`/`civil_from_days` из `web.rs`
  и `format_mtime_date`/`civil_from_days_utc`/`human_size`/`human_age`/
  `snippet_kind` из `gui.rs`. Подпись сниппета теперь одинакова для GUI и веба
  (включая `mpp`/DWG).

### 4. T3: автоматические гейты

- `.github/workflows/ci.yml`: Linux (fmt/clippy/test без GUI), Windows
  (fmt/clippy/test с `--features gui`), `perf-gate` (Linux) и `ui-windows`
  (Windows-Use UI-тест).
- `scripts/gate.ps1` теперь проверяет GUI-цели: `cargo clippy --features gui
  --all-targets -- -D warnings` и `cargo test --features gui`.

### 5. Мелкие хвосты

- `README.md` синхронизирован с текущим интерфейсом (убран устаревший текст про
  «Настройки · Тема»), добавлена ссылка на этот обзор.
- `docs/ROADMAP.md`: запись 146 фиксирует раунд.

## Проверка

- `cargo fmt --check`, `cargo clippy --features gui --all-targets -- -D warnings`
  — чисто.
- `cargo test --features gui`: 253 unit (lib) + 24 GUI + 11 main + 11 CLI +
  1 golden + 5 serve — 305 тестов, все зелёные.
- `cargo test` (без GUI): 253 unit + 11 CLI + 1 golden + 5 serve — зелёные.
- `scripts/ui_test_winuse.py`: 10/10 PASS.
- Пакет `dist/poiskovik-0.2.37`: zip + подписанный MSI; старые версии удалены.

## Что осталось (внешние ограничения, не архитектурный долг)

- B1 — калибровка ранжирования по COM Query API оригинала требует чистой
  Windows-среды с работающим GDS.
- B7 — доверенный сертификат для подписи (сейчас self-signed).
- B9 — полноценная лемматизация (нет зрелого Rust-словаря).
- macOS — живая проверка GUI/хоткеев (`rdev`) и путей браузеров.
- WAL: контрольные суммы кадров не пересчитываются намеренно (файл считается
  недоверенным; границы/типы b-tree валидируются при чтении). Индексы SQLite
  не читаются — они не нужны.

**Итог:** открытых пунктов архитектурных обзоров 1–3 не осталось; монолиты
разбиты по ответственности, форматирование унифицировано, SQLite/WAL читаются
потоково без внешних процессов, CI-гейты восстановлены.
