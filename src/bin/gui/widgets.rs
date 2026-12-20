//! Мелкие egui-виджеты и векторные иконки шапки/настроек.

use eframe::egui;

use super::theme::*;

/// Активирован ли сфокусированный виджет с клавиатуры (Enter/Пробел).
pub(super) fn key_activated(ui: &egui::Ui, resp: &egui::Response) -> bool {
    resp.has_focus()
        && ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space))
}

/// Кнопка «⋯» у результата: три точки, фокус с клавиатуры (Tab + Enter/Пробел).
pub(super) fn more_button(ui: &mut egui::Ui, active: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(32.0, 28.0), egui::Sense::click());
    if resp.hovered() || active {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(6.0), c_hover());
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect,
            egui::Rounding::same(6.0),
            egui::Stroke::new(1.0_f32, c_accent()),
        );
    }
    let c = rect.center();
    let color = if active { c_accent_text() } else { c_muted() };
    for dx in [-4.5_f32, 0.0, 4.5] {
        ui.painter()
            .circle_filled(egui::pos2(c.x + dx, c.y), 1.35, color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Переключатель-«свитч» в стиле макета. Возвращает `true`, если значение изменилось.
pub(super) fn toggle_switch(ui: &mut egui::Ui, value: &mut bool) -> bool {
    let old = *value;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(38.0, 22.0), egui::Sense::click());
    let track = if old {
        c_accent()
    } else if is_dark() {
        egui::Color32::from_rgb(71, 85, 105)
    } else {
        egui::Color32::from_rgb(203, 213, 225)
    };
    ui.painter()
        .rect_filled(rect, egui::Rounding::same(11.0), track);
    let knob_r = 8.0_f32;
    let knob_x = if old {
        rect.right() - knob_r - 3.0
    } else {
        rect.left() + knob_r + 3.0
    };
    ui.painter().circle_filled(
        egui::pos2(knob_x, rect.center().y),
        knob_r,
        egui::Color32::WHITE,
    );
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            egui::Rounding::same(13.0),
            egui::Stroke::new(1.0_f32, c_accent()),
        );
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() || key_activated(ui, &resp) {
        *value = !old;
    }
    *value != old
}

/// Кнопка в стиле макета: основная (синяя) или белая с тонкой обводкой.
pub(super) fn outline_button(
    ui: &mut egui::Ui,
    text: &str,
    primary: bool,
    enabled: bool,
) -> egui::Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(12.5), c_text());
    let w = galley.size().x + 24.0;
    let h = 32.0_f32;
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), sense);
    let (fill, border, color) = if !enabled {
        (c_window(), c_border(), c_muted())
    } else if primary {
        let fill = if resp.hovered() {
            egui::Color32::from_rgb(17, 92, 168)
        } else {
            c_accent()
        };
        (fill, fill, egui::Color32::WHITE)
    } else if resp.hovered() {
        (c_hover(), c_search_border(), c_text())
    } else {
        (c_window(), c_border(), c_text())
    };
    ui.painter().rect(
        rect,
        egui::Rounding::same(6.0),
        fill,
        egui::Stroke::new(1.0_f32, border),
    );
    if enabled && resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.5),
            egui::Rounding::same(7.0),
            egui::Stroke::new(1.0_f32, c_accent()),
        );
    }
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(12.5), color);
    ui.painter().galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color,
    );
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Пункт левой навигации настроек.
pub(super) fn nav_item(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 34.0), egui::Sense::click());
    if active {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(6.0), c_chip_active_bg());
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(6.0), c_hover());
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect,
            egui::Rounding::same(6.0),
            egui::Stroke::new(1.0_f32, c_accent()),
        );
    }
    let color = if active { c_accent_text() } else { c_text() };
    ui.painter().text(
        egui::pos2(rect.left() + 12.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.5),
        color,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Текстовая ссылка-кнопка (например, «Подробнее» / «Сбросить»).
pub(super) fn link_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(12.5),
        c_accent_text(),
    );
    let size = egui::vec2(galley.size().x + 4.0, galley.size().y + 4.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let color = if resp.hovered() {
        c_accent()
    } else {
        c_accent_text()
    };
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(12.5), color);
    ui.painter().galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color,
    );
    if resp.hovered() {
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 1.0,
            egui::Stroke::new(1.0_f32, color),
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Рисует иконку лупы (в системном шрифте нет эмодзи-глифа).
pub(super) fn draw_magnifier_at(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    color: egui::Color32,
    stroke: f32,
) {
    let c = center + egui::vec2(-radius * 0.12, -radius * 0.12);
    painter.circle_stroke(c, radius * 0.66, egui::Stroke::new(stroke, color));
    let dir = 0.72_f32;
    painter.line_segment(
        [
            c + egui::vec2(radius * 0.66 * dir, radius * 0.66 * dir),
            c + egui::vec2(radius * 1.02, radius * 1.02),
        ],
        egui::Stroke::new(stroke * 1.15, color),
    );
}

pub(super) fn draw_magnifier(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
    draw_magnifier_at(ui.painter(), rect.center(), 11.0, c_accent(), 2.0);
}

/// Иконка кнопки/пункта меню.
#[derive(Clone, Copy)]
pub(super) enum MenuIcon {
    List,
    Gear,
    Minimize,
    Maximize,
    Restore,
    Close,
}

pub(super) fn draw_list_at(p: &egui::Painter, c: egui::Pos2) {
    let color = c_neutral_text();
    let stroke = egui::Stroke::new(1.35_f32, color);
    for dy in [-4.0_f32, 0.0, 4.0] {
        p.circle_filled(egui::pos2(c.x - 5.5, c.y + dy), 1.05, color);
        p.line_segment(
            [
                egui::pos2(c.x - 2.3, c.y + dy),
                egui::pos2(c.x + 5.5, c.y + dy),
            ],
            stroke,
        );
    }
}

/// Кнопка панели инструментов в стиле нового макета: белая, тонкая рамка,
/// скругление 6px, синий hover; опциональная иконка слева.
pub(super) fn toolbar_button(
    ui: &mut egui::Ui,
    icon: Option<MenuIcon>,
    text: &str,
    active: bool,
) -> egui::Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(13.0), c_text());
    let icon_w = if icon.is_some() { 18.0 } else { 0.0 };
    let gap = if icon.is_some() { 7.0 } else { 0.0 };
    let h = 36.0_f32;
    let w = 26.0 + icon_w + gap + galley.size().x;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
    let fill = if active {
        c_chip_active_bg()
    } else if resp.hovered() {
        egui::Color32::from_rgb(237, 244, 252)
    } else {
        c_window()
    };
    let border = if active || resp.hovered() {
        c_search_border()
    } else {
        c_border()
    };
    ui.painter().rect(
        rect,
        egui::Rounding::same(6.0),
        fill,
        egui::Stroke::new(1.0_f32, border),
    );
    let p = ui.painter();
    let cy = rect.center().y;
    if let Some(icon) = icon {
        let ic = egui::pos2(rect.left() + 13.0 + 7.0, cy);
        match icon {
            MenuIcon::List => draw_list_at(p, ic),
            MenuIcon::Gear => draw_gear_at(p, ic),
            _ => {}
        }
    }
    let text_color = if active { c_accent_text() } else { c_text() };
    p.galley(
        egui::pos2(
            rect.left() + 13.0 + icon_w + gap,
            cy - galley.size().y / 2.0,
        ),
        galley,
        text_color,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Компактная квадратная кнопка-иконка (шестерёнка настроек).
pub(super) fn toolbar_icon_button(ui: &mut egui::Ui, icon: MenuIcon) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(40.0, 36.0), egui::Sense::click());
    let fill = if resp.hovered() {
        egui::Color32::from_rgb(237, 244, 252)
    } else {
        c_window()
    };
    let border = if resp.hovered() {
        c_search_border()
    } else {
        c_border()
    };
    ui.painter().rect(
        rect,
        egui::Rounding::same(6.0),
        fill,
        egui::Stroke::new(1.0_f32, border),
    );
    match icon {
        MenuIcon::Gear => draw_gear_at(ui.painter(), rect.center()),
        MenuIcon::List => draw_list_at(ui.painter(), rect.center()),
        _ => {}
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Стандартная кнопка управления окном (46×48, как в Windows 11): свернуть,
/// развернуть/восстановить, закрыть (красный hover у закрытия).
pub(super) fn window_control_button(
    ui: &mut egui::Ui,
    icon: MenuIcon,
    tooltip: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(46.0, 48.0), egui::Sense::click());
    let is_close = matches!(icon, MenuIcon::Close);
    let hovered = resp.hovered();
    let fill = if hovered {
        if is_close {
            egui::Color32::from_rgb(232, 17, 35)
        } else {
            egui::Color32::from_rgb(228, 234, 241)
        }
    } else {
        egui::Color32::TRANSPARENT
    };
    let color = if hovered && is_close {
        egui::Color32::WHITE
    } else {
        egui::Color32::from_rgb(86, 98, 112)
    };
    let p = ui.painter();
    p.rect_filled(rect, egui::Rounding::same(0.0), fill);
    let c = rect.center();
    let stroke = egui::Stroke::new(1.35_f32, color);
    match icon {
        MenuIcon::Minimize => {
            p.line_segment(
                [
                    egui::pos2(c.x - 5.0, c.y + 0.5),
                    egui::pos2(c.x + 5.0, c.y + 0.5),
                ],
                stroke,
            );
        }
        MenuIcon::Maximize => {
            p.rect_stroke(
                egui::Rect::from_min_max(
                    egui::pos2(c.x - 5.0, c.y - 5.0),
                    egui::pos2(c.x + 5.0, c.y + 5.0),
                ),
                egui::Rounding::same(1.0),
                stroke,
            );
        }
        MenuIcon::Restore => {
            let front = egui::Rect::from_min_max(
                egui::pos2(c.x - 4.0, c.y - 3.0),
                egui::pos2(c.x + 5.0, c.y + 5.0),
            );
            let back = egui::Rect::from_min_max(
                egui::pos2(c.x - 5.0, c.y - 5.0),
                egui::pos2(c.x + 3.0, c.y + 3.0),
            );
            p.rect_stroke(front, egui::Rounding::same(1.0), stroke);
            p.line_segment(
                [
                    egui::pos2(back.left(), back.bottom()),
                    egui::pos2(back.left(), back.top()),
                ],
                stroke,
            );
            p.line_segment(
                [
                    egui::pos2(back.left(), back.top()),
                    egui::pos2(back.right(), back.top()),
                ],
                stroke,
            );
        }
        MenuIcon::Close => {
            let s = 4.8;
            p.line_segment([c + egui::vec2(-s, -s), c + egui::vec2(s, s)], stroke);
            p.line_segment([c + egui::vec2(-s, s), c + egui::vec2(s, -s)], stroke);
        }
        _ => {}
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip)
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
    let font = egui::FontId::proportional(13.0);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, c_text());
    let size = egui::vec2(galley.size().x + 26.0, 34.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let fill = if active {
        c_chip_active_bg()
    } else if resp.hovered() {
        c_hover()
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter()
        .rect_filled(rect, egui::Rounding::same(6.0), fill);
    let color = if active {
        c_accent_text()
    } else {
        c_neutral_text()
    };
    let pos = egui::pos2(
        rect.center().x - galley.size().x / 2.0,
        rect.center().y - galley.size().y / 2.0,
    );
    if active {
        ui.painter().galley(pos, galley.clone(), color);
    }
    ui.painter().galley(pos, galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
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
    let galley = ui.painter().layout_no_wrap(
        "Esc".to_owned(),
        egui::FontId::proportional(10.5),
        c_muted(),
    );
    let size = egui::vec2(galley.size().x + 12.0, galley.size().y + 6.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect(
        rect,
        egui::Rounding::same(4.0),
        fill,
        egui::Stroke::new(1.0_f32, c_border()),
    );
    ui.painter().galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        c_muted(),
    );
    resp
}

/// Кнопка-пилюля (обновление индекса): белая с обводкой.
pub(super) fn pill_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(12.5), c_text());
    let size = egui::vec2(galley.size().x + 24.0, 30.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let fill = if resp.hovered() {
        egui::Color32::from_rgb(237, 244, 252)
    } else {
        c_window()
    };
    ui.painter().rect(
        rect,
        egui::Rounding::same(6.0),
        fill,
        egui::Stroke::new(1.0_f32, c_border()),
    );
    ui.painter().galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        c_text(),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
