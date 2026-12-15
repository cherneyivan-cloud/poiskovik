# Восстановление src/indexer/parsers.rs

Файл был случайно повреждён перекодировкой при массовой текстовой замене (UTF-8 прочитан
как ANSI и записан обратно). Восстановлен из резервной копии в WSL (`/root/poiskovik`,
26.11.2026) с повторным применением поздних правок:

- `extract_with_size` снова возвращает `(Extracted, Option<EmailMeta>)` (один проход для
  `.eml`/`.msg`, P2-9);
- `read_mbox_messages` (потоковое разбиение mbox, P2-5);
- удалён `email_meta` (метаданные берутся из `extract_with_size`);
- `MAX_CONTENT_BYTES` заменён на `max_content_bytes()` с лимитом 4 МБ
  (`GDESKTOP_MAX_CONTENT_MB`) — защита памяти при индексации всего диска;
- тесты `truncated_or_garbage_email_inputs_do_not_panic`, проверка метаданных из одного
  прохода.

Все тесты проходят. Урок: массовые замены в файлах с Unicode делать через `edit`, а не
через конвейер PowerShell с `Set-Content` (меняет кодировку).
