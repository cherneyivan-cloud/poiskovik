//! Общие человекочитаемые форматы для GUI, веб-страницы и отчётов.
//!
//! Раньше `gui.rs` и `web.rs` держали две расходящиеся копии расчёта размера,
//! даты и подписи фрагмента. Теперь источник один, а тесты — в этом модуле.

use crate::core::Category;

/// Текущее время в epoch-мс (UTC).
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Человекочитаемый размер файла: `512 Б`, `2.0 КБ`, `5.0 МБ`, `1.25 ГБ`.
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} Б")
    } else if b < KB * KB {
        format!("{:.1} КБ", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} МБ", b / (KB * KB))
    } else {
        format!("{:.2} ГБ", b / (KB * KB * KB))
    }
}

/// Относительный возраст по epoch-мс на момент `now_ms`:
/// `только что`, `N мин назад`, `N ч назад`, `N дн назад`.
pub fn human_age_at(ms: i64, now_ms: i64) -> String {
    if ms <= 0 {
        return "неизвестно".to_string();
    }
    let delta = (now_ms - ms).max(0) / 1000;
    match delta {
        0..=59 => "только что".to_string(),
        60..=3599 => format!("{} мин назад", delta / 60),
        3600..=86_399 => format!("{} ч назад", delta / 3600),
        _ => format!("{} дн назад", delta / 86_400),
    }
}

/// Относительный возраст файла/снимка относительно текущего времени.
pub fn human_age(ms: i64) -> String {
    human_age_at(ms, now_ms())
}

/// Дата изменения файла в локальном времени: `дд.мм.гггг`.
///
/// На Windows используется системный часовой пояс (`FileTimeToLocalFileTime` +
/// `FileTimeToSystemTime`); на остальных ОС — UTC-fallback без внешних крейтов.
pub fn format_date_ms(ms: i64) -> String {
    if ms <= 0 {
        return "-".to_string();
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
        use windows_sys::Win32::System::Time::FileTimeToSystemTime;
        let ticks = (ms as i128 + 11_644_473_600_000i128) * 10_000i128;
        let ticks = ticks.clamp(0, i64::MAX as i128) as u64;
        let ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let mut local = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
        // SAFETY: ft/local/st — валидные структуры; вызовы только конвертируют время.
        let ok = unsafe {
            FileTimeToLocalFileTime(&ft, &mut local) != 0
                && FileTimeToSystemTime(&local, &mut st) != 0
        };
        if ok {
            return format!("{:02}.{:02}.{:04}", st.wDay, st.wMonth, st.wYear);
        }
    }
    format_date_utc(ms)
}

/// Дата в UTC (`дд.мм.гггг`) — детерминированный fallback и основа тестов.
pub fn format_date_utc(ms: i64) -> String {
    if ms <= 0 {
        return "-".to_string();
    }
    let secs = ms / 1000;
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{d:02}.{m:02}.{y}")
}

/// Дни от 1970-01-01 → (год, месяц, день) по алгоритму Хауарда Хиннанта.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

/// Подпись контекста фрагмента по типу файла (как в макете: Лист/Раздел/Строка).
pub fn snippet_kind(name: &str, category: Category) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match category {
        Category::Email => "Письмо",
        Category::Task => "Задача",
        Category::Calendar => "Встреча",
        Category::Contact => "Контакт",
        Category::Web => "Страница",
        _ => match ext.as_str() {
            "mpp" => "Задача",
            "xls" | "xlsx" | "xlsm" | "ods" | "csv" | "tsv" => "Лист",
            "dwg" | "dxf" => "Слой / аннотация",
            "pdf" | "doc" | "docx" | "odt" | "rtf" | "ppt" | "pptx" | "odp" => "Раздел",
            _ => "Строка",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_size_is_readable() {
        assert_eq!(human_size(512), "512 Б");
        assert_eq!(human_size(2048), "2.0 КБ");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 МБ");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.00 ГБ");
    }

    #[test]
    fn human_age_buckets_are_stable() {
        let now = 1_700_000_000_000;
        assert_eq!(human_age_at(now, now), "только что");
        assert_eq!(human_age_at(now - 120_000, now), "2 мин назад");
        assert_eq!(human_age_at(now - 7_200_000, now), "2 ч назад");
        assert_eq!(human_age_at(now - 2 * 86_400_000, now), "2 дн назад");
        assert_eq!(human_age_at(0, now), "неизвестно");
    }

    #[test]
    fn dates_use_dd_mm_yyyy_and_empty_marker() {
        assert_eq!(format_date_utc(0), "-");
        assert_eq!(format_date_utc(1_700_000_000_000), "14.11.2023");
        let local = format_date_ms(1_700_000_000_000);
        let parts: Vec<&str> = local.split('.').collect();
        assert_eq!(parts.len(), 3, "ожидается дд.мм.гггг: {local}");
        assert_eq!(parts[0].len(), 2);
        assert_eq!(parts[1], "11");
        assert_eq!(parts[2].len(), 4);
        assert!(parts[2].parse::<u32>().unwrap() >= 2023);
        assert_eq!(format_date_ms(0), "-");
    }

    #[test]
    fn snippet_kind_matches_extension_and_category() {
        assert_eq!(snippet_kind("a.xlsx", Category::Office), "Лист");
        assert_eq!(snippet_kind("a.csv", Category::Text), "Лист");
        assert_eq!(snippet_kind("a.docx", Category::Office), "Раздел");
        assert_eq!(snippet_kind("a.pdf", Category::File), "Раздел");
        assert_eq!(snippet_kind("a.txt", Category::Text), "Строка");
        assert_eq!(snippet_kind("a.mpp", Category::Office), "Задача");
        assert_eq!(snippet_kind("a.dwg", Category::File), "Слой / аннотация");
        assert_eq!(snippet_kind("mail.eml", Category::Email), "Письмо");
        assert_eq!(snippet_kind("todo", Category::Task), "Задача");
    }
}
