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

    // Сдержанная тёмно-синяя скруглённая плашка с мягким стальным контуром.
    let rounding = egui::Rounding::same(s * 0.22);
    painter.rect_filled(rect, rounding, Color32::from_rgb(32, 56, 90));
    painter.rect_stroke(
        rect.shrink(px(0.015)),
        egui::Rounding::same(s * 0.205),
        Stroke::new(px(0.05).max(1.3), Color32::from_rgb(203, 213, 225)),
    );

    // Мягкий белый лист документа со сгибом.
    let sheet = vec![
        p(0.23, 0.17),
        p(0.45, 0.17),
        p(0.61, 0.33),
        p(0.61, 0.83),
        p(0.23, 0.83),
    ];
    painter.add(Shape::convex_polygon(
        sheet,
        Color32::from_rgb(248, 250, 252),
        Stroke::new(px(0.032).max(0.7), Color32::from_rgb(203, 213, 225)),
    ));
    painter.add(Shape::convex_polygon(
        vec![p(0.45, 0.17), p(0.61, 0.33), p(0.45, 0.33)],
        Color32::from_rgb(226, 232, 240),
        Stroke::new(px(0.028).max(0.6), Color32::from_rgb(203, 213, 225)),
    ));

    // Спокойные серо-стальные строки на листе.
    let line_stroke = Stroke::new(px(0.055).max(1.1), Color32::from_rgb(182, 196, 214));
    for (y, x1) in [(0.39, 0.43), (0.50, 0.40), (0.61, 0.43)] {
        painter.line_segment([p(0.29, y), p(x1, y)], line_stroke);
    }

    // Ручка лупы: тёмно-синяя со стальным оттенком, без неона.
    let center = p(0.61, 0.55);
    let radius = px(0.20);
    let dir = std::f32::consts::FRAC_1_SQRT_2;
    let start = center + egui::vec2(radius * dir * 0.72, radius * dir * 0.72);
    let end = center + egui::vec2(px(0.295), px(0.295));
    let outline = Color32::from_rgb(30, 41, 59);
    let steel_navy = Color32::from_rgb(71, 93, 124);
    let outline_w = px(0.15).max(2.8);
    let handle_w = px(0.095).max(1.8);
    painter.line_segment([start, end], Stroke::new(outline_w, outline));
    painter.circle_filled(start, outline_w * 0.5, outline);
    painter.circle_filled(end, outline_w * 0.5, outline);
    painter.line_segment([start, end], Stroke::new(handle_w, steel_navy));
    painter.circle_filled(start, handle_w * 0.5, steel_navy);
    painter.circle_filled(end, handle_w * 0.5, steel_navy);

    // Классическая сине-стальная линза и серебристый ободок.
    painter.circle_filled(
        center,
        radius,
        Color32::from_rgba_unmultiplied(74, 127, 183, 120),
    );
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(px(0.105).max(2.0), Color32::from_rgb(148, 163, 184)),
    );
    let mut arc = Vec::with_capacity(17);
    for i in 0..=16 {
        let angle = 3.49 + (i as f32 / 16.0) * 1.10; // ~200°..263°
        arc.push(center + egui::vec2(angle.cos() * radius, angle.sin() * radius));
    }
    painter.add(Shape::line(
        arc,
        Stroke::new(px(0.038).max(0.7), Color32::from_rgb(226, 232, 240)),
    ));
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

pub(super) const C_BG: egui::Color32 = egui::Color32::from_rgb(248, 250, 252);
pub(super) const C_WINDOW: egui::Color32 = egui::Color32::from_rgb(255, 255, 255);
pub(super) const C_BORDER: egui::Color32 = egui::Color32::from_rgb(226, 232, 240);
pub(super) const C_TEXT: egui::Color32 = egui::Color32::from_rgb(30, 41, 59);
pub(super) const C_MUTED: egui::Color32 = egui::Color32::from_rgb(100, 116, 139);
/// Спокойный сине-стальной акцент (активная вкладка, ссылки).
pub(super) const C_ACCENT: egui::Color32 = egui::Color32::from_rgb(30, 64, 175);
/// Активная вкладка «Все»: нежно-голубая плашка #EFF6FF.
pub(super) const C_CHIP_ACTIVE_BG: egui::Color32 = egui::Color32::from_rgb(239, 246, 255);
/// Мягкая подсветка выбранной карточки (не спорит с активной вкладкой).
pub(super) const C_SELECTED: egui::Color32 = egui::Color32::from_rgb(241, 245, 249);
/// Мягкая песочно-жёлтая подсветка совпадений #FEF08A.
pub(super) const C_HIGHLIGHT: egui::Color32 = egui::Color32::from_rgb(254, 240, 138);
/// Приглушённый зелёный индикатор сети.
pub(super) const C_ONLINE: egui::Color32 = egui::Color32::from_rgb(74, 124, 94);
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
        egui::Color32::from_rgb(241, 245, 249)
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
pub(super) fn c_chip_active_border() -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgb(59, 130, 246)
    } else {
        egui::Color32::from_rgb(191, 219, 254)
    }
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

/// Фон панели с заданной прозрачностью (стеклянный эффект) под текущую тему.
pub(super) fn panel_fill(alpha: u8) -> egui::Color32 {
    if is_dark() {
        egui::Color32::from_rgba_unmultiplied(30, 41, 59, alpha)
    } else {
        egui::Color32::from_rgba_unmultiplied(255, 255, 255, alpha)
    }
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
        w.rounding = egui::Rounding::same(10.0);
    }
    v.widgets.hovered.weak_bg_fill = c_hover();
    v.widgets.active.weak_bg_fill = if dark {
        egui::Color32::from_rgb(71, 85, 105)
    } else {
        egui::Color32::from_rgb(226, 232, 240)
    };
    v.selection.bg_fill = c_chip_active_bg();
    v.window_rounding = egui::Rounding::same(16.0);
    ctx.set_visuals(v);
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
