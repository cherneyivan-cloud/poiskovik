# Фикстуры Outlook для тестов

Файлы взяты из крейта `pst-markdown 0.2.0` (`tests/fixtures/`):

- `mail.pst` — 4 письма (папки `Inbox`, `Projects`, `Projects/Engine`);
- `mail-2013.ost` — тот же набор в формате OST Outlook 2013+ (4 KiB страницы, zlib);
- `dist-list.pst` — встреча (`IPM.Appointment`), контакт (`IPM.Contact`) и список рассылки (`IPM.DistList`).

Используются тестами `tests/outlook.rs` и `tests/cli.rs` для проверки
индексации, поиска и обновления Outlook-индекса в тестовом режиме
(`GDESKTOP_OUTLOOK=1`).
