//! Тема, палитра и визуальная айдентика приложения.

use eframe::egui;

/// Иконка приложения (256×256 RGBA, сгенерирована из `assets/icon.png`).
pub(super) const APP_ICON_RGBA: &[u8] = include_bytes!("../../../assets/icon_rgba.bin");
pub(super) const APP_ICON_SIZE: u32 = 256;

pub(super) fn app_icon_data() -> egui::IconData {
    egui::IconData {
        rgba: APP_ICON_RGBA.to_vec(),
        width: APP_ICON_SIZE,
        height: APP_ICON_SIZE,
    }
}

pub(super) fn make_tray_icon() -> Result<tray_icon::Icon, tray_icon::BadIcon> {
    tray_icon::Icon::from_rgba(APP_ICON_RGBA.to_vec(), APP_ICON_SIZE, APP_ICON_SIZE)
}

/// Чёткий векторный значок приложения для шапки (не зависит от DPI и не мылится
/// при уменьшении растровой иконки): тёмно-синий скруглённый квадрат со светлым
/// бирюзовым контуром, светлый лист документа и яркая бирюзово-голубая лупа.
pub(super) fn draw_app_icon(painter: &egui::Painter, rect: egui::Rect) {
    use egui::{Color32, Pos2, Shape, Stroke};

    let s = rect.width().min(rect.height());
    let origin = rect.min;
    let p = |x: f32, y: f32| -> Pos2 { origin + egui::vec2(x * s, y * s) };
    let px = |v: f32| v * s;

    // Новая иконка: синяя скруглённая плитка, белый документ и лупа.
    let blue = Color32::from_rgb(23, 104, 196);
    let white = Color32::from_rgb(248, 251, 255);
    let fold_bg = Color32::from_rgb(206, 228, 252);
    let line = Color32::from_rgb(164, 201, 236);
    painter.rect_filled(rect, egui::Rounding::same(s * 0.22), blue);

    // Белый лист документа с загнутым верхним правым углом.
    let sheet = vec![
        p(0.25, 0.21),
        p(0.47, 0.21),
        p(0.64, 0.38),
        p(0.64, 0.73),
        p(0.25, 0.73),
    ];
    painter.add(Shape::convex_polygon(sheet, white, Stroke::NONE));
    painter.add(Shape::convex_polygon(
        vec![p(0.47, 0.21), p(0.64, 0.38), p(0.47, 0.38)],
        fold_bg,
        Stroke::NONE,
    ));

    // Голубые строки текста документа.
    let line_stroke = Stroke::new(px(0.032).max(1.1), line);
    painter.line_segment([p(0.32, 0.45), p(0.56, 0.45)], line_stroke);
    painter.line_segment([p(0.32, 0.53), p(0.50, 0.53)], line_stroke);

    // Лупа: синяя линза поверх листа, белое кольцо и белая ручка.
    let center = p(0.64, 0.62);
    let radius = px(0.155);
    let ring_w = px(0.082).max(1.8);
    let dir = std::f32::consts::FRAC_1_SQRT_2;
    let start = center + egui::vec2(radius * dir * 0.78, radius * dir * 0.78);
    let end = p(0.82, 0.82);
    painter.circle_filled(center, radius, blue);
    painter.circle_stroke(center, radius, Stroke::new(ring_w, white));
    painter.line_segment([start, end], Stroke::new(px(0.092).max(2.0), white));
    painter.circle_filled(start, px(0.046).max(1.0), white);
    painter.circle_filled(end, px(0.046).max(1.0), white);
}

/// Подбирает системный шрифт с кириллицей (Windows/иначе — по возможности).
/// Цвета светлой темы (по макету).
/// Цвет заголовка «Поисковик» в шапке: тёмно-графитовый на светлой панели,
/// почти белый на тёмной панели/тёмной теме (высокий контраст).
pub(super) const C_TITLE_ON_LIGHT: egui::Color32 = egui::Color32::from_rgb(30, 41, 59);
pub(super) const C_TITLE_ON_DARK: egui::Color32 = egui::Color32::from_rgb(248, 250, 252);

pub(super) fn title_color_for(dark: bool) -> egui::Color32 {
    if dark {
        C_TITLE_ON_DARK
    } else {
        C_TITLE_ON_LIGHT
    }
}

pub(super) fn c_title() -> egui::Color32 {
    title_color_for(is_dark())
}

pub(super) const C_BG: egui::Color32 = egui::Color32::from_rgb(248, 249, 251);
pub(super) const C_WINDOW: egui::Color32 = egui::Color32::from_rgb(255, 255, 255);
pub(super) const C_BORDER: egui::Color32 = egui::Color32::from_rgb(226, 232, 239);
pub(super) const C_TEXT: egui::Color32 = egui::Color32::from_rgb(32, 41, 54);
pub(super) const C_MUTED: egui::Color32 = egui::Color32::from_rgb(107, 119, 135);
/// Спокойный синий акцент нового макета (#176BC1).
pub(super) const C_ACCENT: egui::Color32 = egui::Color32::from_rgb(23, 107, 193);
/// Текст активной вкладки/фильтра (#075EAE).
pub(super) const C_ACCENT_TEXT: egui::Color32 = egui::Color32::from_rgb(7, 94, 174);
/// Активная вкладка «Все»: бело-голубой фон #E3EFFC.
pub(super) const C_CHIP_ACTIVE_BG: egui::Color32 = egui::Color32::from_rgb(227, 239, 252);
/// Мягкая подсветка выбранной карточки.
pub(super) const C_SELECTED: egui::Color32 = egui::Color32::from_rgb(241, 247, 254);
/// Мягкий hover-фон кнопок и фильтров (#E8EEF5).
pub(super) const C_HOVER: egui::Color32 = egui::Color32::from_rgb(232, 238, 245);
/// Фон строки заголовка окна (#F2F5F9).
pub(super) const C_TITLEBAR: egui::Color32 = egui::Color32::from_rgb(242, 245, 249);
pub(super) const C_TITLEBAR_BORDER: egui::Color32 = egui::Color32::from_rgb(228, 233, 239);
pub(super) const C_SEARCH_BORDER: egui::Color32 = egui::Color32::from_rgb(185, 201, 220);
pub(super) const C_EMPTY_BG: egui::Color32 = egui::Color32::from_rgb(238, 245, 253);
pub(super) const C_EMPTY_ICON: egui::Color32 = egui::Color32::from_rgb(82, 137, 189);
/// Мягкая песочно-жёлтая подсветка совпадений #FEF08A.
pub(super) const C_HIGHLIGHT: egui::Color32 = egui::Color32::from_rgb(254, 240, 138);
/// Приглушённый зелёный индикатор сети.
pub(super) const C_ONLINE: egui::Color32 = egui::Color32::from_rgb(53, 141, 91);
/// Естественные приглушённые цвета бейджей типов файлов.
pub(super) const C_PDF: egui::Color32 = egui::Color32::from_rgb(180, 83, 75);
pub(super) const C_XLS: egui::Color32 = egui::Color32::from_rgb(79, 138, 107);
pub(super) const C_DOC: egui::Color32 = egui::Color32::from_rgb(74, 111, 165);

/// Активная тема приложения (переключается кнопкой в шапке).
pub(super) static DARK_THEME: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(super) fn is_dark() -> bool {
    DARK_THEME.load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn set_dark(dark: bool) {
    DARK_THEME.store(dark, std::sync::atomic::Ordering::Relaxed);
}

pub(super) fn c_bg() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(15, 23, 42)
    } else {
        C_BG
    }
}
pub(super) fn c_window() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(30, 41, 59)
    } else {
        C_WINDOW
    }
}
pub(super) fn c_border() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(51, 65, 85)
    } else {
        C_BORDER
    }
}
pub(super) fn c_text() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(226, 232, 240)
    } else {
        C_TEXT
    }
}
pub(super) fn c_muted() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(148, 163, 184)
    } else {
        C_MUTED
    }
}
pub(super) fn c_accent() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(96, 165, 250)
    } else {
        C_ACCENT
    }
}
pub(super) fn c_chip_active_bg() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(30, 58, 95)
    } else {
        C_CHIP_ACTIVE_BG
    }
}
pub(super) fn c_selected() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(29, 43, 69)
    } else {
        C_SELECTED
    }
}
pub(super) fn c_hover() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(51, 65, 85)
    } else {
        C_HOVER
    }
}
pub(super) fn c_accent_text() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(147, 197, 253)
    } else {
        C_ACCENT_TEXT
    }
}
pub(super) fn c_titlebar() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(20, 30, 47)
    } else {
        C_TITLEBAR
    }
}
pub(super) fn c_titlebar_border() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(51, 65, 85)
    } else {
        C_TITLEBAR_BORDER
    }
}
pub(super) fn c_search_border() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(71, 85, 105)
    } else {
        C_SEARCH_BORDER
    }
}
pub(super) fn c_empty_bg() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(30, 58, 95)
    } else {
        C_EMPTY_BG
    }
}
pub(super) fn c_empty_icon() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(147, 197, 253)
    } else {
        C_EMPTY_ICON
    }
}
pub(super) fn c_highlight() -> egui::Color32 {
    C_HIGHLIGHT
}
pub(super) fn c_green() -> egui::Color32 {
    C_ONLINE
}
pub(super) fn c_online() -> egui::Color32 {
    C_ONLINE
}
pub(super) fn c_neutral_text() -> egui::Color32 {
    if is_dark() {
        c_text()
    } else {
        egui::Color32::from_rgb(71, 85, 105)
    }
}
pub(super) fn c_pdf() -> egui::Color32 {
    C_PDF
}
pub(super) fn c_xls() -> egui::Color32 {
    C_XLS
}
pub(super) fn c_doc() -> egui::Color32 {
    C_DOC
}

/// Устанавливает светлую или тёмную тему с мягкими скруглениями.
pub(super) fn install_theme(ctx: &egui::Context, dark: bool) {
    set_dark(dark);
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = c_bg();
    v.window_fill = c_window();
    v.extreme_bg_color = c_window();
    v.faint_bg_color = c_bg();
    v.override_text_color = Some(c_text());
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.bg_fill = c_window();
        w.weak_bg_fill = c_window();
        w.fg_stroke = egui::Stroke::new(1.0_f32, c_text());
        w.rounding = egui::Rounding::same(6.0);
    }
    v.widgets.hovered.weak_bg_fill = c_hover();
    v.widgets.hovered.bg_fill = c_hover();
    v.widgets.active.weak_bg_fill = if dark {
        egui::Color32::from_rgb(71, 85, 105)
    } else {
        egui::Color32::from_rgb(214, 228, 244)
    };
    v.selection.bg_fill = c_chip_active_bg();
    v.selection.stroke = egui::Stroke::new(1.0_f32, c_accent());
    v.window_rounding = egui::Rounding::same(12.0);
    v.menu_rounding = egui::Rounding::same(8.0);
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 7.0);
        s.spacing.interact_size.y = 30.0;
    });
}

pub(super) fn install_fonts(ctx: &egui::Context) {
    let candidates = [
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    let mut fonts = egui::FontDefinitions::default();
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let name = "system-cyrillic".to_owned();
            fonts
                .font_data
                .insert(name.clone(), egui::FontData::from_owned(bytes));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, name.clone());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push(name);
            break;
        }
    }
    ctx.set_fonts(fonts);
}
