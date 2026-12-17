//! Мелкие egui-виджеты и векторные иконки шапки/настроек.

use eframe::egui;

use super::theme::*;

/// Рисует иконку лупы (в системном шрифте нет эмодзи-глифа).
pub(super) fn draw_magnifier(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
    let color = egui::Color32::from_rgb(148, 163, 184);
    let center = rect.center() + egui::vec2(-1.5, -1.5);
    ui.painter()
        .circle_stroke(center, 6.0, egui::Stroke::new(1.7_f32, color));
    ui.painter().line_segment(
        [center + egui::vec2(4.4, 4.4), center + egui::vec2(8.5, 8.5)],
        egui::Stroke::new(1.9_f32, color),
    );
}

/// Иконка пункта меню в шапке.
#[derive(Clone, Copy)]
pub(super) enum MenuIcon {
    Globe,
    Gear,
}

/// Пункт меню с векторной иконкой: вся область (иконка + текст) кликабельна.
pub(super) fn menu_item(ui: &mut egui::Ui, icon: MenuIcon, text: &str) -> egui::Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.0), c_text());
    let icon_w = 14.0;
    let gap = 4.0;
    let pad_x = 6.0;
    let w = pad_x * 2.0 + icon_w + gap + galley.size().x;
    let h = (galley.size().y + 12.0).max(26.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(8.0), c_hover());
    }
    let cy = rect.center().y;
    let icon_center = egui::pos2(rect.left() + pad_x + icon_w / 2.0, cy);
    let p = ui.painter();
    match icon {
        MenuIcon::Globe => draw_globe_at(p, icon_center),
        MenuIcon::Gear => draw_gear_at(p, icon_center),
    }
    p.galley(
        egui::pos2(
            rect.left() + pad_x + icon_w + gap,
            cy - galley.size().y / 2.0,
        ),
        galley,
        c_text(),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Глобус: окружность с меридианом и экватором.
pub(super) fn draw_globe_at(p: &egui::Painter, c: egui::Pos2) {
    let stroke = egui::Stroke::new(1.2_f32, c_muted());
    p.circle_stroke(c, 5.8, stroke);
    p.line_segment(
        [egui::pos2(c.x, c.y - 5.8), egui::pos2(c.x, c.y + 5.8)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(c.x - 5.8, c.y), egui::pos2(c.x + 5.8, c.y)],
        stroke,
    );
    p.add(egui::Shape::line(
        (0..=16)
            .map(|i| {
                let a = std::f32::consts::TAU * i as f32 / 16.0;
                egui::pos2(c.x + 3.2 * a.sin(), c.y - 5.8 * a.cos())
            })
            .collect(),
        stroke,
    ));
}

/// Шестерёнка: окружность с зубцами.
pub(super) fn draw_gear_at(p: &egui::Painter, c: egui::Pos2) {
    let stroke = egui::Stroke::new(1.2_f32, c_muted());
    p.circle_stroke(c, 4.6, stroke);
    p.circle_stroke(c, 1.6, stroke);
    for i in 0..8 {
        let a = std::f32::consts::TAU * i as f32 / 8.0;
        let (s, co) = a.sin_cos();
        p.line_segment(
            [
                egui::pos2(c.x + 5.4 * co, c.y + 5.4 * s),
                egui::pos2(c.x + 6.8 * co, c.y + 6.8 * s),
            ],
            stroke,
        );
    }
}

/// Солнце (светлая тема) или месяц (тёмная).
pub(super) fn draw_theme_at(p: &egui::Painter, c: egui::Pos2, dark: bool) {
    let color = c_muted();
    let stroke = egui::Stroke::new(1.2_f32, color);
    if dark {
        // Месяц: дуга + смещённая дуга внутри.
        p.circle_stroke(c, 5.6, stroke);
        p.circle_filled(c + egui::vec2(2.4, -1.6), 4.4, c_window());
    } else {
        p.circle_stroke(c, 3.4, stroke);
        for i in 0..8 {
            let a = std::f32::consts::TAU * i as f32 / 8.0;
            let (s, co) = a.sin_cos();
            p.line_segment(
                [
                    egui::pos2(c.x + 5.2 * co, c.y + 5.2 * s),
                    egui::pos2(c.x + 7.0 * co, c.y + 7.0 * s),
                ],
                stroke,
            );
        }
    }
}

/// Пара стрелок ↑↓ для подсказки клавиш (глифов в шрифте нет — рисуем).
pub(super) fn draw_arrows(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(13.0, 12.0), egui::Sense::hover());
    let p = ui.painter();
    let stroke = egui::Stroke::new(1.2_f32, c_muted());
    let c = rect.center();
    let (x1, x2) = (c.x - 3.0, c.x + 3.0);
    // ↑
    p.line_segment(
        [egui::pos2(x1, c.y + 3.2), egui::pos2(x1, c.y - 3.2)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(x1, c.y - 3.2), egui::pos2(x1 - 2.0, c.y - 1.0)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(x1, c.y - 3.2), egui::pos2(x1 + 2.0, c.y - 1.0)],
        stroke,
    );
    // ↓
    p.line_segment(
        [egui::pos2(x2, c.y - 3.2), egui::pos2(x2, c.y + 3.2)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(x2, c.y + 3.2), egui::pos2(x2 - 2.0, c.y + 1.0)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(x2, c.y + 3.2), egui::pos2(x2 + 2.0, c.y + 1.0)],
        stroke,
    );
}

/// Пункт меню в шапке — плоский текст с мягким hover; кликабельна вся строка.
pub(super) fn menu_text(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.0), c_text());
    let pad_x = 8.0;
    let size = egui::vec2(
        galley.size().x + pad_x * 2.0,
        (galley.size().y + 12.0).max(26.0),
    );
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(10.0), c_hover());
    }
    ui.painter().galley(
        egui::pos2(rect.left() + pad_x, rect.center().y - galley.size().y / 2.0),
        galley,
        c_text(),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Векторная кнопка закрытия/скрытия в трей: «✕» в системном шрифте
/// отображался квадратом (тофу), поэтому рисуем две линии сами.
pub(super) fn close_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(28.0, 26.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(8.0), c_hover());
    }
    let c = rect.center();
    let s = 4.6;
    let stroke = egui::Stroke::new(1.45_f32, if resp.hovered() { c_text() } else { c_muted() });
    let p = ui.painter();
    p.line_segment([c + egui::vec2(-s, -s), c + egui::vec2(s, s)], stroke);
    p.line_segment([c + egui::vec2(-s, s), c + egui::vec2(s, -s)], stroke);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Кнопка-фильтр (чип): активная — нежно-голубая #EFF6FF с текстом #1E40AF,
/// нейтральные — белые с мягкой обводкой; скругление 10px.
pub(super) fn chip(ui: &mut egui::Ui, text: &str, active: bool) -> egui::Response {
    let (fill, color, border) = if active {
        (c_chip_active_bg(), c_accent(), c_chip_active_border())
    } else {
        (c_window(), c_neutral_text(), c_border())
    };
    let label = egui::RichText::new(text).color(color).size(12.5);
    let label = if active { label.strong() } else { label };
    egui::Frame::none()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, border))
        .rounding(egui::Rounding::same(10.0))
        .inner_margin(egui::Margin::symmetric(12.0, 6.0))
        .show(ui, |ui| ui.label(label))
        .response
        .interact(egui::Sense::click())
}

/// Заголовок логического блока настроек («Системные», «Настройки поиска»).
pub(super) fn settings_section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(2.0);
    ui.label(
        egui::RichText::new(title)
            .size(14.5)
            .strong()
            .color(c_text()),
    );
    ui.add_space(4.0);
}

/// Кнопка «Назад» для панели настроек.
pub(super) fn back_button(ui: &mut egui::Ui) -> egui::Response {
    egui::Frame::none()
        .fill(c_window())
        .stroke(egui::Stroke::new(1.0_f32, c_border()))
        .rounding(egui::Rounding::same(8.0))
        .inner_margin(egui::Margin::symmetric(10.0, 5.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                draw_left_arrow(ui);
                ui.add_space(3.0);
                ui.label(egui::RichText::new("Назад").color(c_text()).size(12.5));
            });
        })
        .response
        .interact(egui::Sense::click())
}

/// Стрелка ← (в шрифте нет — рисуем).
pub(super) fn draw_left_arrow(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 12.0), egui::Sense::hover());
    let c = rect.center();
    let p = ui.painter();
    let stroke = egui::Stroke::new(1.3_f32, c_text());
    p.line_segment(
        [egui::pos2(c.x + 3.4, c.y), egui::pos2(c.x - 3.4, c.y)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(c.x - 3.4, c.y), egui::pos2(c.x - 1.0, c.y - 2.4)],
        stroke,
    );
    p.line_segment(
        [egui::pos2(c.x - 3.4, c.y), egui::pos2(c.x - 1.0, c.y + 2.4)],
        stroke,
    );
}

/// Клавиша `Esc` в поле поиска: мягкая скруглённая плашка.
pub(super) fn esc_badge(ui: &mut egui::Ui) -> egui::Response {
    let fill = if is_dark() {
        egui::Color32::from_rgb(30, 41, 59)
    } else {
        egui::Color32::from_rgb(248, 250, 252)
    };
    egui::Frame::none()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, c_border()))
        .rounding(egui::Rounding::same(7.0))
        .inner_margin(egui::Margin::symmetric(7.0, 3.0))
        .show(ui, |ui| {
            ui.label(egui::RichText::new("Esc").color(c_muted()).size(10.5))
        })
        .response
}

/// Кнопка-пилюля (обновление индекса): белая с обводкой.
pub(super) fn pill_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    egui::Frame::none()
        .fill(c_window())
        .stroke(egui::Stroke::new(1.0_f32, c_border()))
        .rounding(egui::Rounding::same(10.0))
        .inner_margin(egui::Margin::symmetric(12.0, 6.0))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(c_text()).size(12.5))
        })
        .response
        .interact(egui::Sense::click())
}
