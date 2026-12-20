//! Панели «Настройки» и «Индекс» в едином стиле с главным окном.
//!
//! Все три экрана используют одну рамку (`show_styled_panel`): скруглённые углы,
//! фон/границы/тень, перетаскивание окна за свободную область и кнопку скрытия
//! в трей. Раньше настройки рисовались отдельной копией рамки без drag, а
//! сведения об индексе — стандартным `egui::Window` с чужим оформлением.

use super::*;

/// Окно-панель без внешней рамки: фон на всё окно, перетаскивание за
/// свободную область и невидимые ручки изменения размера по краям.
pub(super) fn show_styled_panel(
    ctx: &egui::Context,
    id_salt: &str,
    pad: f32,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    egui::CentralPanel::default()
        .frame(egui::Frame::none().fill(c_bg()))
        .show(ctx, |ui| {
            let maximized = ctx.input(|i| i.viewport().maximized).unwrap_or(false);
            let rect = ui.available_rect_before_wrap();
            // Фон регистрируется до содержимого: кнопки, поля и прокрутка
            // получают клики первыми, а пустая область/заголовок двигают окно.
            let window_bg = ui.interact(
                rect,
                ui.id().with(("window_bg_drag", id_salt)),
                egui::Sense::click_and_drag(),
            );
            let frame = egui::Frame::none().inner_margin(egui::Margin::same(pad));
            frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                add_contents(ui);
            });
            if window_bg.drag_started() {
                begin_window_drag(ctx);
            }
            if !maximized {
                // Ручки изменения размера регистрируются после содержимого,
                // чтобы край окна оставался доступен для ресайза.
                let wr = rect;
                let edge = 6.0_f32;
                let corner = 12.0_f32;
                let zones = [
                    (
                        "resize-w",
                        egui::Rect::from_min_max(
                            egui::pos2(wr.left(), wr.top() + corner),
                            egui::pos2(wr.left() + edge, wr.bottom() - corner),
                        ),
                        egui::viewport::ResizeDirection::West,
                    ),
                    (
                        "resize-e",
                        egui::Rect::from_min_max(
                            egui::pos2(wr.right() - edge, wr.top() + corner),
                            egui::pos2(wr.right(), wr.bottom() - corner),
                        ),
                        egui::viewport::ResizeDirection::East,
                    ),
                    (
                        "resize-n",
                        egui::Rect::from_min_max(
                            egui::pos2(wr.left() + corner, wr.top()),
                            egui::pos2(wr.right() - corner, wr.top() + edge),
                        ),
                        egui::viewport::ResizeDirection::North,
                    ),
                    (
                        "resize-s",
                        egui::Rect::from_min_max(
                            egui::pos2(wr.left() + corner, wr.bottom() - edge),
                            egui::pos2(wr.right() - corner, wr.bottom()),
                        ),
                        egui::viewport::ResizeDirection::South,
                    ),
                    (
                        "resize-nw",
                        egui::Rect::from_min_max(
                            egui::pos2(wr.left(), wr.top()),
                            egui::pos2(wr.left() + corner, wr.top() + corner),
                        ),
                        egui::viewport::ResizeDirection::NorthWest,
                    ),
                    (
                        "resize-ne",
                        egui::Rect::from_min_max(
                            egui::pos2(wr.right() - corner, wr.top()),
                            egui::pos2(wr.right(), wr.top() + corner),
                        ),
                        egui::viewport::ResizeDirection::NorthEast,
                    ),
                    (
                        "resize-sw",
                        egui::Rect::from_min_max(
                            egui::pos2(wr.left(), wr.bottom() - corner),
                            egui::pos2(wr.left() + corner, wr.bottom()),
                        ),
                        egui::viewport::ResizeDirection::SouthWest,
                    ),
                    (
                        "resize-se",
                        egui::Rect::from_min_max(
                            egui::pos2(wr.right() - corner, wr.bottom() - corner),
                            egui::pos2(wr.right(), wr.bottom()),
                        ),
                        egui::viewport::ResizeDirection::SouthEast,
                    ),
                ];
                for (tag, zone, dir) in zones {
                    let resp = ui.interact(zone, ui.id().with((tag, id_salt)), egui::Sense::drag());
                    if resp.drag_started() || resp.clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
                    }
                }
            }
        });
}

/// Верхняя строка служебной панели: «Назад» слева, скрытие в трей справа.
/// Возвращает `(нажата_назад, запрошено_скрытие)`.
fn panel_header(ui: &mut egui::Ui, back_hint: &str) -> (bool, bool) {
    let mut back = false;
    let mut hide = false;
    ui.horizontal(|ui| {
        if back_button(ui).on_hover_text(back_hint).clicked() {
            back = true;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if close_button(ui)
                .on_hover_text("Скрыть в трей (Esc)")
                .clicked()
            {
                // Как у главного окна: приложение сворачивается в трей.
                hide = true;
            }
        });
    });
    (back, hide)
}

fn format_count(n: usize) -> String {
    let raw = n.to_string();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (i, ch) in raw.chars().enumerate() {
        if i > 0 && (raw.len() - i).is_multiple_of(3) {
            out.push('\u{2009}');
        }
        out.push(ch);
    }
    out
}

fn stat_tile(ui: &mut egui::Ui, width: f32, title: &str, value: &str, note: &str) {
    let inner_w = (width - 24.0).max(90.0);
    egui::Frame::none()
        .fill(c_window())
        .stroke(egui::Stroke::new(1.0_f32, c_border()))
        .rounding(egui::Rounding::same(14.0))
        .inner_margin(egui::Margin::symmetric(12.0, 10.0))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_min_width(inner_w);
                ui.set_max_width(inner_w);
                ui.set_min_height(54.0);
                ui.label(egui::RichText::new(title).color(c_muted()).size(11.5));
                ui.add_space(1.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(value)
                            .color(c_text())
                            .size(18.0)
                            .strong(),
                    )
                    .truncate(),
                );
                ui.add_space(1.0);
                ui.add(
                    egui::Label::new(egui::RichText::new(note).color(c_muted()).size(10.5))
                        .truncate(),
                );
            });
        });
}

fn info_row(ui: &mut egui::Ui, label: &str, value: &str, color: Option<egui::Color32>) {
    ui.label(egui::RichText::new(label).color(c_muted()).size(12.0));
    let mut text = egui::RichText::new(value).size(12.5);
    text = match color {
        Some(color) => text.color(color),
        None => text.color(c_text()),
    };
    let resp = ui.add(egui::Label::new(text).wrap());
    if value.chars().count() > 56 {
        resp.on_hover_text(value);
    }
    ui.end_row();
}

fn draw_index_progress(app: &App, ui: &mut egui::Ui) {
    let (fraction, text) = match app.progress.as_ref() {
        Some(p) => match p.fraction() {
            Some(f) => {
                let mut text = format!(
                    "{} из {} файлов ({}%)",
                    p.done(),
                    p.total(),
                    (f * 100.0).round() as u32
                );
                let reused = p.reused();
                if reused > 0 {
                    text.push_str(&format!(" · переиспользовано {reused}"));
                }
                (f, text)
            }
            None => (
                0.0,
                match p.discovered() {
                    0 => "обход папок…".to_string(),
                    n => format!("обход папок… найдено {n} файлов"),
                },
            ),
        },
        None => (0.0, "подготовка…".to_string()),
    };
    ui.add(
        egui::ProgressBar::new(fraction)
            .show_percentage()
            .text(text),
    );
}

fn roots_card(counts: &[(String, Option<usize>)], disabled: &[String], ui: &mut egui::Ui) {
    if counts.is_empty() {
        ui.label(
            egui::RichText::new("Папки не заданы. Добавьте их в настройках.")
                .color(c_muted())
                .size(12.5),
        );
        return;
    }
    egui::Frame::none()
        .fill(c_window())
        .stroke(egui::Stroke::new(1.0_f32, c_border()))
        .rounding(egui::Rounding::same(14.0))
        .inner_margin(egui::Margin::symmetric(12.0, 8.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (idx, (root, count)) in counts.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    let is_disabled = storage::root_is_disabled(disabled, root);
                    let reserve = if is_disabled { 330.0 } else { 150.0 };
                    let path_w = (ui.available_width() - reserve).max(80.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(path_w, 20.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(root)
                                        .monospace()
                                        .size(12.0)
                                        .color(c_text()),
                                )
                                .truncate(),
                            )
                            .on_hover_text(root);
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        match count {
                            None => {
                                ui.label(
                                    egui::RichText::new("подсчёт…").color(c_muted()).size(11.5),
                                );
                            }
                            Some(0) => {
                                ui.label(
                                    egui::RichText::new("нет в индексе")
                                        .color(c_muted())
                                        .size(11.5),
                                );
                            }
                            Some(n) => {
                                ui.label(
                                    egui::RichText::new(format!("{} документов", format_count(*n)))
                                        .color(if is_disabled { c_muted() } else { c_green() })
                                        .size(11.5),
                                );
                                if is_disabled {
                                    ui.label(
                                        egui::RichText::new("выключена из обновления")
                                            .color(c_muted())
                                            .size(11.0),
                                    );
                                }
                            }
                        }
                    });
                });
            }
        });
}

fn settings_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(
        egui::RichText::new(title)
            .size(15.5)
            .strong()
            .color(c_title()),
    );
    if !subtitle.is_empty() {
        ui.add_space(2.0);
        ui.add(egui::Label::new(egui::RichText::new(subtitle).size(12.5).color(c_muted())).wrap());
    }
    ui.add_space(8.0);
}

fn settings_subtitle(ui: &mut egui::Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .size(13.5)
            .strong()
            .color(c_text()),
    );
    ui.add_space(5.0);
}

/// Строка настройки: заголовок и пояснение слева, переключатель справа.
/// Возвращает `true`, если переключатель изменился.
fn setting_toggle_row(ui: &mut egui::Ui, title: &str, subtitle: &str, value: &mut bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let sw_w = 46.0_f32;
        let text_w = (ui.available_width() - sw_w - 6.0).max(120.0);
        ui.allocate_ui_with_layout(
            egui::vec2(text_w, 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_max_width(text_w);
                ui.add(
                    egui::Label::new(egui::RichText::new(title).size(13.0).color(c_text())).wrap(),
                );
                if !subtitle.is_empty() {
                    ui.add(
                        egui::Label::new(egui::RichText::new(subtitle).size(11.5).color(c_muted()))
                            .wrap(),
                    );
                }
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if toggle_switch(ui, value) {
                changed = true;
            }
        });
    });
    changed
}

fn plural_documents(n: usize) -> &'static str {
    let n = n % 100;
    if (11..=14).contains(&n) {
        return "документов";
    }
    match n % 10 {
        1 => "документ",
        2..=4 => "документа",
        _ => "документов",
    }
}

fn slim_progress(ui: &mut egui::Ui, fraction: f32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 6.0), egui::Sense::hover());
    let track = if is_dark() {
        egui::Color32::from_rgb(51, 65, 85)
    } else {
        egui::Color32::from_rgb(229, 238, 249)
    };
    ui.painter()
        .rect_filled(rect, egui::Rounding::same(3.0), track);
    let f = fraction.clamp(0.0, 1.0);
    if f > 0.0 {
        let fill =
            egui::Rect::from_min_size(rect.min, egui::vec2((width * f).max(6.0), rect.height()));
        ui.painter()
            .rect_filled(fill, egui::Rounding::same(3.0), c_accent());
    }
}

fn menu_item_label(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 32.0), egui::Sense::click());
    let active = resp.hovered() || selected;
    if active {
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(5.0), c_chip_active_bg());
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect,
            egui::Rounding::same(5.0),
            egui::Stroke::new(1.0_f32, c_accent()),
        );
    }
    ui.painter().text(
        egui::pos2(rect.left() + 12.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.0),
        if active { c_accent_text() } else { c_text() },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

impl App {
    /// Встроенная сводка об индексе (карточки + состояние/движок/версия).
    fn index_summary_ui(&self, ui: &mut egui::Ui, detailed: bool) {
        let index_dir = storage::index_dir();
        let stats = storage::stats(&index_dir).ok().flatten();
        let present = stats.as_ref().is_some_and(|s| s.index_present);
        let docs = stats
            .as_ref()
            .filter(|_| present)
            .map(|s| s.documents)
            .unwrap_or(0);
        let bytes = stats
            .as_ref()
            .filter(|_| present)
            .map(|s| s.bytes)
            .unwrap_or(0);
        let saved_at = stats
            .as_ref()
            .filter(|_| present)
            .map(|s| s.saved_at_ms)
            .unwrap_or(0);

        let size_text = if present && bytes > 0 {
            human_size(bytes)
        } else {
            "—".to_string()
        };
        let date_text = if present && saved_at > 0 {
            format_date_ms(saved_at)
        } else {
            "—".to_string()
        };
        let age_text = if present && saved_at > 0 {
            human_age(saved_at)
        } else {
            "нет данных".to_string()
        };
        let docs_note = if present {
            "в индексе"
        } else {
            "индекс не найден"
        };

        ui.spacing_mut().item_spacing.x = 8.0;
        let width = ((ui.available_width() - 16.0) / 3.0).max(140.0);
        ui.horizontal(|ui| {
            stat_tile(ui, width, "Документов", &format_count(docs), docs_note);
            stat_tile(ui, width, "Размер индекса", &size_text, "на диске");
            stat_tile(ui, width, "Обновлён", &date_text, &age_text);
        });
        ui.add_space(8.0);

        let (state, state_color) = if self.indexing {
            ("Идёт индексация", c_accent())
        } else if self.loading {
            ("Индекс загружается", c_accent())
        } else if self.index_error {
            ("Ошибка загрузки индекса", c_pdf())
        } else if present {
            ("Готов к поиску", c_green())
        } else {
            ("Индекс не найден", c_muted())
        };
        let engine = if poiskovik::search::tantivy_engine::enabled() {
            "Tantivy (дисковый)"
        } else {
            "Локальный (legacy)"
        };
        egui::Frame::none()
            .fill(c_window())
            .stroke(egui::Stroke::new(1.0_f32, c_border()))
            .rounding(egui::Rounding::same(14.0))
            .inner_margin(egui::Margin::symmetric(12.0, 10.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::Grid::new(("index_info_grid", detailed))
                    .num_columns(2)
                    .spacing([18.0, 4.0])
                    .show(ui, |ui| {
                        info_row(ui, "Состояние", state, Some(state_color));
                        info_row(ui, "Движок", engine, None);
                        info_row(ui, "Версия", APP_VERSION, None);
                        if detailed {
                            let schema = stats
                                .as_ref()
                                .filter(|_| present)
                                .map(|s| format!("v{}", s.schema))
                                .unwrap_or_else(|| "—".to_string());
                            info_row(ui, "Схема индекса", &schema, None);
                            info_row(
                                ui,
                                "Каталог индекса",
                                &index_dir.display().to_string(),
                                None,
                            );
                        }
                    });
            });
    }

    /// Состояние индекса для верхней строки раздела «Папки и индексация».
    fn settings_index_state(&self) -> (String, egui::Color32, Option<f32>) {
        if self.indexing {
            let (line, fraction) = match self.progress.as_ref() {
                Some(p) => match p.fraction() {
                    Some(f) => {
                        let mut text = format!(
                            "Идёт индексация · {:.0}% · Обработано {} из {} файлов",
                            f * 100.0,
                            p.done(),
                            p.total()
                        );
                        let reused = p.reused();
                        if reused > 0 {
                            text.push_str(&format!(" · переиспользовано {reused}"));
                        }
                        (text, Some(f))
                    }
                    None => {
                        let text = match p.discovered() {
                            0 => "Идёт индексация · обход папок…".to_string(),
                            n => format!("Идёт индексация · найдено {n} файлов"),
                        };
                        (text, None)
                    }
                },
                None => ("Идёт индексация · подготовка…".to_string(), None),
            };
            return (line, c_accent_text(), Some(fraction.unwrap_or(0.0)));
        }
        if self.purge_running {
            return (
                "Удаление документов папки из индекса…".to_string(),
                c_accent_text(),
                None,
            );
        }
        if self.loading {
            return ("Загрузка индекса…".to_string(), c_accent_text(), None);
        }
        if self.index_error {
            return ("Ошибка загрузки индекса".to_string(), c_pdf(), None);
        }
        let pending = self
            .pending_roots
            .as_ref()
            .is_some_and(|roots| !roots.is_empty());
        if pending {
            return (
                "Индексация отложена до простоя (≥ 10 минут)".to_string(),
                c_muted(),
                None,
            );
        }
        let present = storage::stats(&storage::index_dir())
            .ok()
            .flatten()
            .is_some_and(|s| s.index_present);
        if present {
            ("Готов к поиску".to_string(), c_green(), None)
        } else {
            ("Индекс не найден".to_string(), c_muted(), None)
        }
    }

    /// Переключает обновление папки (disabled_roots) и сразу сохраняет настройку.
    fn set_root_update_enabled(&mut self, root: &str, enabled: bool) {
        let norm = storage::normalize_root_path(root);
        let key = storage::root_key(&norm);
        if enabled {
            self.disabled_roots.retain(|r| storage::root_key(r) != key);
        } else if !storage::root_is_disabled(&self.disabled_roots, &norm) {
            self.disabled_roots.push(norm.clone());
        }
        self.disabled_roots = storage::dedupe_roots(&self.disabled_roots);
        let index_dir = storage::index_dir();
        let mut settings = storage::load_settings(&index_dir);
        settings.disabled_roots = self.disabled_roots.clone();
        let _ = storage::save_settings(&index_dir, &settings);
        self.status = if enabled {
            format!("Папка включена в обновление: {norm}")
        } else {
            format!("Папка выключена из обновления (документы остаются в поиске): {norm}")
        };
        self.restart_watcher();
    }

    /// Нативный диалог выбора папки; временно снимает topmost, чтобы диалог
    /// не оказался под окном приложения.
    fn pick_add_folder(&mut self) {
        #[cfg(windows)]
        blocking_hook::set_topmost(false);
        let picked = rfd::FileDialog::new()
            .set_title("Папка для индексирования")
            .pick_folder();
        #[cfg(windows)]
        blocking_hook::set_topmost(true);
        let Some(folder) = picked else {
            return;
        };
        let path = storage::normalize_root_path(&folder.display().to_string());
        let key = storage::root_key(&path);
        let roots = parse_roots(&self.settings_text);
        if path.is_empty() || roots.iter().any(|r| storage::root_key(r) == key) {
            self.status = "Папка уже добавлена в список.".to_string();
            return;
        }
        if !self.settings_text.trim().is_empty() {
            self.settings_text.push('\n');
        }
        self.settings_text.push_str(&path);
        self.invalidate_folder_counts();
        self.status =
            "Папка добавлена в список — нажмите «Сохранить» или «Сохранить и проиндексировать»."
                .to_string();
    }

    /// Окно настроек: единая строка заголовка приложения, левая навигация по
    /// разделам и содержимое активного раздела.
    pub(super) fn draw_settings_panel(&mut self, ctx: &egui::Context) {
        show_styled_panel(ctx, "settings", 0.0, |ui| {
            self.draw_titlebar(ctx, ui);
            egui::Frame::none()
                .inner_margin(egui::Margin {
                    left: 30.0,
                    right: 30.0,
                    top: 20.0,
                    bottom: 16.0,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("Настройки")
                                    .size(23.0)
                                    .strong()
                                    .color(c_title()),
                            );
                            ui.add_space(1.0);
                            ui.label(
                                egui::RichText::new("Управление поиском и работой приложения")
                                    .size(13.0)
                                    .color(c_muted()),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let back = outline_button(ui, "← Назад к поиску", false, true);
                            if back.clicked() || key_activated(ui, &back) {
                                self.show_settings = false;
                                self.edit_roots = false;
                                self.folder_menu = None;
                                self.confirm_purge = None;
                                self.focus_query = true;
                            }
                        });
                    });
                    ui.add_space(14.0);

                    let body_height = ui.available_height().max(140.0);
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(190.0, body_height),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_width(190.0);
                                ui.spacing_mut().item_spacing.y = 4.0;
                                for tab in SettingsTab::ALL {
                                    let active = self.settings_tab == tab;
                                    let resp = nav_item(ui, tab.label(), active);
                                    if resp.clicked() || key_activated(ui, &resp) {
                                        self.settings_tab = tab;
                                        self.edit_roots = false;
                                        self.folder_menu = None;
                                        self.confirm_purge = None;
                                    }
                                }
                            },
                        );
                        ui.add_space(14.0);
                        let (divider, _) = ui.allocate_exact_size(
                            egui::vec2(1.0, body_height),
                            egui::Sense::hover(),
                        );
                        ui.painter()
                            .rect_filled(divider, egui::Rounding::same(0.0), c_border());
                        ui.add_space(20.0);
                        egui::ScrollArea::vertical()
                            .id_salt(("settings_content", self.settings_tab as u8))
                            .max_height((body_height - 2.0).max(100.0))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(ui.available_width());
                                    match self.settings_tab {
                                        SettingsTab::General => self.settings_general_ui(ui),
                                        SettingsTab::Folders => self.settings_folders_ui(ui),
                                        SettingsTab::Search => self.settings_search_ui(ui),
                                        SettingsTab::Appearance => {
                                            self.settings_appearance_ui(ctx, ui)
                                        }
                                        SettingsTab::About => self.settings_about_ui(ctx, ui),
                                    }
                                });
                            });
                    });
                });
        });
        self.draw_folder_menu(ctx);
        if let Some(root) = self.confirm_purge.clone() {
            self.draw_purge_confirm(ctx, &root);
        }
    }

    fn settings_general_ui(&mut self, ui: &mut egui::Ui) {
        let index_dir = storage::index_dir();
        settings_title(
            ui,
            "Общие",
            "Запуск приложения, сон системы и поведение окна.",
        );

        let mut autostart = self.autostart;
        if setting_toggle_row(
            ui,
            "Запускать при входе в Windows (автозапуск)",
            "Автоматически открывать Поисковик после входа в систему",
            &mut autostart,
        ) {
            self.autostart = autostart;
            match poiskovik::autostart::set_enabled(self.autostart) {
                Ok(()) => {
                    let mut settings = storage::load_settings(&index_dir);
                    settings.autostart = self.autostart;
                    let _ = storage::save_settings(&index_dir, &settings);
                    self.status = if self.autostart {
                        "Автозапуск при входе в Windows включён".to_string()
                    } else {
                        "Автозапуск при входе в Windows выключен".to_string()
                    };
                }
                Err(e) => {
                    self.autostart = !self.autostart;
                    self.status = format!("Не удалось изменить автозапуск: {e}");
                }
            }
        }
        ui.add_space(8.0);
        let mut prevent_sleep = self.prevent_sleep;
        if setting_toggle_row(
            ui,
            "Не переходить в спящий режим при полной индексации",
            "Удерживать систему в рабочем состоянии, пока идёт индексация; ручной сон из меню «Пуск» доступен",
            &mut prevent_sleep,
        ) {
            self.prevent_sleep = prevent_sleep;
            let mut settings = storage::load_settings(&index_dir);
            settings.prevent_sleep = self.prevent_sleep;
            let _ = storage::save_settings(&index_dir, &settings);
            self.sync_sleep_guard();
            self.status = if self.prevent_sleep {
                "Запрет сна во время индексации включён".to_string()
            } else {
                "Запрет сна во время индексации выключен".to_string()
            };
        }
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);
        settings_subtitle(ui, "Окно и трей");
        ui.add(
            egui::Label::new(
                egui::RichText::new(
                    "Esc или кнопка закрытия скрывают окно в трей — поиск и индексация продолжают работать. \
                     Показать окно: Ctrl-Ctrl, левый клик по иконке в трее или пункт меню «Поиск». \
                     Переключатели на этой вкладке применяются сразу.",
                )
                .size(12.5)
                .color(c_muted()),
            )
            .wrap(),
        );
    }

    fn settings_folders_ui(&mut self, ui: &mut egui::Ui) {
        let index_dir = storage::index_dir();
        settings_title(
            ui,
            "Папки и индексация",
            "Выберите папки для поиска и настройте обновление индекса.",
        );

        let (state_line, state_color, progress) = self.settings_index_state();
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                settings_subtitle(ui, "Состояние индекса");
                ui.label(
                    egui::RichText::new(&state_line)
                        .size(12.0)
                        .color(state_color),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_stop = self.indexing
                    || self
                        .pending_roots
                        .as_ref()
                        .is_some_and(|roots| !roots.is_empty());
                if can_stop {
                    let stop = outline_button(ui, "Остановить", false, true);
                    if stop.clicked() || key_activated(ui, &stop) {
                        self.user_cancel_index();
                    }
                }
            });
        });
        if let Some(fraction) = progress {
            ui.add_space(6.0);
            slim_progress(ui, fraction);
        }
        ui.add_space(8.0);
        let stats = storage::stats(&index_dir).ok().flatten();
        let present = stats.as_ref().is_some_and(|s| s.index_present);
        ui.horizontal_wrapped(|ui| {
            if let Some(stats) = stats.as_ref().filter(|_| present) {
                let size_text = if stats.bytes > 0 {
                    human_size(stats.bytes)
                } else {
                    "—".to_string()
                };
                let date_text = if stats.saved_at_ms > 0 {
                    format_date_ms(stats.saved_at_ms)
                } else {
                    "—".to_string()
                };
                let text = format!(
                    "В индексе: {} {} · Размер: {} · Обновлён: {}",
                    format_count(stats.documents),
                    plural_documents(stats.documents),
                    size_text,
                    date_text
                );
                ui.label(egui::RichText::new(text).size(12.0).color(c_muted()));
                ui.label(egui::RichText::new("·").size(12.0).color(c_muted()));
            } else if self.index_error {
                ui.label(
                    egui::RichText::new("Индекс повреждён или недоступен.")
                        .size(12.0)
                        .color(c_pdf()),
                );
                ui.label(egui::RichText::new("·").size(12.0).color(c_muted()));
            } else {
                ui.label(
                    egui::RichText::new("Индекс ещё не создан.")
                        .size(12.0)
                        .color(c_muted()),
                );
                ui.label(egui::RichText::new("·").size(12.0).color(c_muted()));
            }
            let more = link_button(ui, "Подробнее");
            if more.clicked() || key_activated(ui, &more) {
                self.show_settings = false;
                self.show_info = true;
                self.edit_roots = false;
                self.folder_menu = None;
                self.confirm_purge = None;
            }
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(10.0);

        let mut open_menu: Option<FolderMenu> = None;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                settings_subtitle(ui, "Папки для поиска");
                ui.add(
                    egui::Label::new(
                        egui::RichText::new("Отключение обновления не удаляет файлы из поиска.")
                            .size(12.0)
                            .color(c_muted()),
                    )
                    .wrap(),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let add = outline_button(ui, "+ Добавить папку", false, true);
                if add.clicked() || key_activated(ui, &add) {
                    self.pick_add_folder();
                }
            });
        });
        ui.add_space(6.0);

        let counts = self.folder_counts();
        if counts.is_empty() {
            ui.add(
                egui::Label::new(
                    egui::RichText::new("Папки не заданы. Добавьте папку для индексации.")
                        .size(12.5)
                        .color(c_muted()),
                )
                .wrap(),
            );
        } else {
            let total_rows = counts.len();
            for (idx, (root, count)) in counts.into_iter().enumerate() {
                let enabled = !storage::root_is_disabled(&self.disabled_roots, &root);
                let mut fresh_enabled = enabled;
                let mut changed = false;
                let mut menu_clicked = false;
                let mut menu_anchor = egui::pos2(0.0, 0.0);
                let mut open_time = 0.0;
                ui.horizontal(|ui| {
                    let controls_w = 250.0_f32;
                    let left_w = (ui.available_width() - controls_w).max(130.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(left_w, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_max_width(left_w);
                            let path_resp = ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&root)
                                        .size(13.0)
                                        .strong()
                                        .color(if enabled { c_text() } else { c_muted() }),
                                )
                                .truncate(),
                            );
                            path_resp.on_hover_text(&root);
                            let count_text = match count {
                                None => "подсчёт…".to_string(),
                                Some(0) => "нет в индексе".to_string(),
                                Some(n) => {
                                    format!("{} {}", format_count(n), plural_documents(n))
                                }
                            };
                            let note = if enabled {
                                count_text
                            } else {
                                format!("{count_text} · документы остаются в поиске")
                            };
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(note).size(11.5).color(c_muted()),
                                )
                                .truncate(),
                            );
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let active_menu = self
                            .folder_menu
                            .as_ref()
                            .is_some_and(|menu| menu.root == root);
                        let mb = more_button(ui, active_menu);
                        if mb.clicked() || key_activated(ui, &mb) {
                            menu_clicked = true;
                            menu_anchor =
                                egui::pos2(mb.rect.right() - 286.0, mb.rect.bottom() + 2.0);
                            open_time = ui.input(|i| i.time);
                        }
                        if toggle_switch(ui, &mut fresh_enabled) {
                            changed = true;
                        }
                        ui.label(
                            egui::RichText::new(if fresh_enabled {
                                "Обновление включено"
                            } else {
                                "Обновление выключено"
                            })
                            .size(11.5)
                            .color(c_muted()),
                        );
                    });
                });
                if changed {
                    self.set_root_update_enabled(&root, fresh_enabled);
                }
                if menu_clicked {
                    open_menu = Some(FolderMenu {
                        root: root.clone(),
                        anchor: menu_anchor,
                        selected: 0,
                        opened_time: open_time,
                    });
                }
                if idx + 1 < total_rows {
                    ui.add_space(3.0);
                    ui.separator();
                    ui.add_space(3.0);
                }
            }
        }
        if let Some(menu) = open_menu {
            self.folder_menu = Some(menu);
        }
        ui.add_space(4.0);
        let edit_label = if self.edit_roots {
            "Скрыть текстовый список"
        } else {
            "Изменить список вручную"
        };
        let edit_toggle = link_button(ui, edit_label);
        if edit_toggle.clicked() || key_activated(ui, &edit_toggle) {
            self.edit_roots = !self.edit_roots;
        }
        if self.edit_roots {
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "Одна папка в строке. Изменения применяются кнопками сохранения ниже.",
                    )
                    .size(11.5)
                    .color(c_muted()),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("roots_edit")
                .max_height(130.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.settings_text)
                            .desired_width(f32::INFINITY)
                            .desired_rows(6)
                            .code_editor(),
                    );
                });
        }

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(8.0);
        settings_subtitle(ui, "Автоматическое обновление");
        let mut auto_index = self.auto_index;
        if setting_toggle_row(
            ui,
            "Следить за изменениями в папках",
            "Обновлять индекс при простое от 10 минут и при изменениях файлов. Сохраняется кнопкой «Сохранить».",
            &mut auto_index,
        ) {
            self.auto_index = auto_index;
            self.status = if self.auto_index {
                "Автообновление включено — сохраните настройки".to_string()
            } else {
                "Автообновление выключено — сохраните настройки".to_string()
            };
        }
        ui.add_space(4.0);
        let mut pause = self.pause_on_active;
        if setting_toggle_row(
            ui,
            "Приостанавливать индексацию во время работы",
            "Возобновлять, когда компьютер простаивает. По умолчанию индексация идёт в фоне.",
            &mut pause,
        ) {
            self.pause_on_active = pause;
            let mut settings = storage::load_settings(&index_dir);
            settings.pause_on_active = self.pause_on_active;
            let _ = storage::save_settings(&index_dir, &settings);
            self.status = if self.pause_on_active {
                "Индексация будет приостанавливаться при активности".to_string()
            } else {
                "Индексация идёт в фоне независимо от активности".to_string()
            };
        }

        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            let idle = self.indexing || self.purge_running;
            let save = outline_button(ui, "Сохранить", false, !idle);
            if (save.clicked() || key_activated(ui, &save)) && self.save_all_settings_ui() {
                self.restart_watcher();
                self.invalidate_folder_counts();
                self.status = "Настройки сохранены".to_string();
            }
            let save_index = outline_button(ui, "Сохранить и проиндексировать", true, !idle);
            if save_index.clicked() || key_activated(ui, &save_index) {
                self.save_and_index_ui(false);
            }
            let now = outline_button(ui, "▶ Проиндексировать сейчас", false, !idle);
            if now.clicked() || key_activated(ui, &now) {
                self.save_and_index_ui(true);
            }
            if self.indexing {
                ui.label(
                    egui::RichText::new("Индексация выполняется…")
                        .size(11.5)
                        .color(c_muted()),
                );
            }
        });
        ui.add_space(8.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new(&self.status)
                    .size(12.0)
                    .color(c_muted()),
            )
            .wrap(),
        );
    }

    fn settings_search_ui(&mut self, ui: &mut egui::Ui) {
        let index_dir = storage::index_dir();
        settings_title(
            ui,
            "Поиск",
            "Параметры запроса, движок и веб-страница расширенного поиска.",
        );
        let mut advanced = self.advanced_query;
        if setting_toggle_row(
            ui,
            "Расширенный запрос",
            "Операторы И/ИЛИ/НЕ, -слово, \"точная фраза\", «нестрогая фраза», AROUND(N), filetype:, intitle:, inurl:",
            &mut advanced,
        ) {
            self.advanced_query = advanced;
            let mut settings = storage::load_settings(&index_dir);
            settings.advanced_query = self.advanced_query;
            let _ = storage::save_settings(&index_dir, &settings);
            self.run_search();
            self.status = if self.advanced_query {
                "Расширенный синтаксис запроса включён".to_string()
            } else {
                "Расширенный синтаксис запроса выключен".to_string()
            };
        }
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);
        settings_subtitle(ui, "Поисковый движок");
        let engine = if poiskovik::search::tantivy_engine::enabled() {
            "Tantivy (дисковый)"
        } else {
            "Локальный (legacy)"
        };
        ui.label(egui::RichText::new(engine).size(12.5).color(c_text()));
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new(
                    "Документы и постинги хранятся на диске; индекс открывается без загрузки всех текстов в память.",
                )
                .size(11.5)
                .color(c_muted()),
            )
            .wrap(),
        );
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);
        settings_subtitle(ui, "Расширенный поиск в браузере");
        ui.add(
            egui::Label::new(
                egui::RichText::new(
                    "Локальная страница с поиском по компьютеру, фильтрами по типу файла, дате и папке, сортировкой и действиями с результатами через приложение.",
                )
                .size(12.0)
                .color(c_muted()),
            )
            .wrap(),
        );
        ui.add_space(6.0);
        let open = outline_button(ui, "Открыть в браузере", false, true);
        if open.clicked() || key_activated(ui, &open) {
            self.open_in_browser();
        }
    }

    fn settings_appearance_ui(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        settings_title(ui, "Внешний вид", "Тема оформления окон приложения.");
        let mut dark = self.dark;
        if setting_toggle_row(
            ui,
            "Тёмная тема",
            "Тёмная палитра для главного окна, настроек и панели индекса. Применяется сразу и сохраняется.",
            &mut dark,
        ) {
            self.set_theme(ctx, dark);
            self.status = if dark {
                "Включена тёмная тема".to_string()
            } else {
                "Включена светлая тема".to_string()
            };
        }
    }

    fn settings_about_ui(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        settings_title(
            ui,
            "О программе",
            "Поисковик — быстрый поиск по имени и содержимому документов.",
        );
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::hover());
            draw_app_icon(ui.painter(), rect);
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("Поисковик")
                        .size(18.0)
                        .strong()
                        .color(c_title()),
                );
                ui.label(
                    egui::RichText::new(format!(
                        "Версия {APP_VERSION} · {}",
                        if cfg!(windows) {
                            "Windows"
                        } else {
                            "настольное приложение"
                        }
                    ))
                    .size(12.5)
                    .color(c_muted()),
                );
            });
        });
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);
        settings_subtitle(ui, "Обновления");
        if let Some(upd) = self.update.clone() {
            ui.label(
                egui::RichText::new(format!("Доступно обновление {}", upd.version))
                    .size(13.0)
                    .color(c_accent_text()),
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let label = if self.update_downloading {
                    format!("Загрузка обновления {}…", upd.version)
                } else {
                    format!("Скачать обновление {}", upd.version)
                };
                let download = outline_button(ui, &label, true, !self.update_downloading);
                if download.clicked() || key_activated(ui, &download) {
                    self.start_update(ctx);
                }
                let release = outline_button(ui, "Страница релиза", false, true);
                if release.clicked() || key_activated(ui, &release) {
                    open_url(&upd.url);
                }
            });
        } else {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "Новых версий не найдено. Проверка обновлений выполняется при запуске приложения.",
                    )
                    .size(12.5)
                    .color(c_muted()),
                )
                .wrap(),
            );
        }
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);
        settings_subtitle(ui, "Данные");
        let index_dir = storage::index_dir();
        let engine = if poiskovik::search::tantivy_engine::enabled() {
            "Tantivy (дисковый)"
        } else {
            "Локальный (legacy)"
        };
        egui::Grid::new("about_data_grid")
            .num_columns(2)
            .spacing([18.0, 6.0])
            .show(ui, |ui| {
                info_row(
                    ui,
                    "Каталог индекса",
                    &index_dir.display().to_string(),
                    None,
                );
                info_row(ui, "Движок", engine, None);
                info_row(
                    ui,
                    "Настройки",
                    &index_dir.join("settings.json").display().to_string(),
                    None,
                );
            });
        ui.add_space(8.0);
        let open_dir = outline_button(ui, "Открыть папку индекса", false, true);
        if open_dir.clicked() || key_activated(ui, &open_dir) {
            let path = index_dir.display().to_string();
            if let Err(e) = open_path(&path) {
                self.status = format!("Не удалось открыть папку индекса: {e}");
            }
        }
    }

    /// Меню «⋯» у папки в настройках: открыть папку / удалить из списка и индекса.
    pub(super) fn draw_folder_menu(&mut self, ctx: &egui::Context) {
        let Some(menu) = self.folder_menu.clone() else {
            return;
        };
        let count = FolderAction::MENU.len();
        let mut selected = menu.selected.min(count - 1);
        let (up, down, home, end, enter, now) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
                i.key_pressed(egui::Key::Enter),
                i.time,
            )
        });
        // В кадре открытия Enter/стрелки могли быть нажатием на кнопку «•••»:
        // не активируем пункт меню тем же самым нажатием.
        let just_opened = now <= menu.opened_time + 0.0001;
        if !just_opened {
            if down {
                selected = (selected + 1) % count;
            }
            if up {
                selected = (selected + count - 1) % count;
            }
            if home {
                selected = 0;
            }
            if end {
                selected = count - 1;
            }
        }
        if let Some(menu) = self.folder_menu.as_mut() {
            menu.selected = selected;
        }
        let mut activated: Option<FolderAction> = if enter && !just_opened {
            Some(FolderAction::MENU[selected])
        } else {
            None
        };
        let width = 286.0_f32;
        let item_h = 32.0_f32;
        let padding = 6.0_f32;
        let height = padding * 2.0 + item_h * count as f32;
        let screen = ctx.screen_rect();
        let pos = egui::pos2(
            menu.anchor.x.clamp(
                screen.left() + 6.0,
                (screen.right() - width - 6.0).max(screen.left() + 6.0),
            ),
            menu.anchor.y.clamp(
                screen.top() + 6.0,
                (screen.bottom() - height - 6.0).max(screen.top() + 6.0),
            ),
        );
        let area = egui::Area::new(egui::Id::new("poiskovik_folder_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .interactable(true)
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(c_window())
                    .stroke(egui::Stroke::new(1.0_f32, c_border()))
                    .rounding(egui::Rounding::same(8.0))
                    .shadow(egui::epaint::Shadow {
                        offset: egui::vec2(0.0, 6.0),
                        blur: 18.0,
                        spread: 0.0,
                        color: egui::Color32::from_black_alpha(38),
                    })
                    .inner_margin(egui::Margin::same(padding))
                    .show(ui, |ui| {
                        ui.set_width(width - padding * 2.0);
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                        for (idx, action) in FolderAction::MENU.iter().enumerate() {
                            let resp = menu_item_label(ui, action.label(), idx == selected);
                            if resp.clicked() {
                                activated = Some(*action);
                            }
                        }
                    });
            });
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_click()
                && i.time > menu.opened_time + 0.0001
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !area.response.rect.contains(p))
        });
        if let Some(action) = activated {
            self.folder_menu = None;
            match action {
                FolderAction::OpenFolder => {
                    if let Err(e) = open_path(&menu.root) {
                        self.status = format!("Не удалось открыть папку: {e}");
                    }
                }
                FolderAction::PurgeFolder => {
                    if self.indexing {
                        self.status =
                            "Дождитесь окончания индексации, затем удалите папку из индекса."
                                .to_string();
                    } else if self.purge_running {
                        self.status = "Удаление документов уже выполняется…".to_string();
                    } else {
                        self.confirm_purge = Some(menu.root.clone());
                    }
                }
            }
        } else if clicked_outside {
            self.folder_menu = None;
        }
    }

    /// Подтверждение удаления папки из списка и документов из индекса.
    pub(super) fn draw_purge_confirm(&mut self, ctx: &egui::Context, root: &str) {
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("poiskovik_purge_dim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    rect,
                    egui::Rounding::same(0.0),
                    egui::Color32::from_black_alpha(72),
                );
            });
        let mut action: Option<bool> = None;
        egui::Area::new(egui::Id::new("poiskovik_purge_confirm"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(c_window())
                    .stroke(egui::Stroke::new(1.0_f32, c_border()))
                    .rounding(egui::Rounding::same(10.0))
                    .shadow(egui::epaint::Shadow {
                        offset: egui::vec2(0.0, 8.0),
                        blur: 24.0,
                        spread: 0.0,
                        color: egui::Color32::from_black_alpha(48),
                    })
                    .inner_margin(egui::Margin::same(20.0))
                    .show(ui, |ui| {
                        ui.set_width(440.0);
                        ui.label(
                            egui::RichText::new("Удалить папку из списка и индекса?")
                                .size(16.0)
                                .strong()
                                .color(c_title()),
                        );
                        ui.add_space(8.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("Папка: {root}"))
                                    .monospace()
                                    .size(12.0)
                                    .color(c_text()),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "Документы этой папки будут удалены из поискового индекса, а папка — из списка поиска. Файлы на диске останутся без изменений.",
                                )
                                .size(12.5)
                                .color(c_muted()),
                            )
                            .wrap(),
                        );
                        ui.add_space(14.0);
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                let delete = outline_button(
                                    ui,
                                    "Удалить из индекса",
                                    true,
                                    !self.purge_running,
                                );
                                if delete.clicked() || key_activated(ui, &delete) {
                                    action = Some(true);
                                }
                                let cancel = outline_button(ui, "Отмена", false, true);
                                if cancel.clicked() || key_activated(ui, &cancel) {
                                    action = Some(false);
                                }
                            },
                        );
                    });
            });
        if let Some(confirmed) = action {
            self.confirm_purge = None;
            if confirmed {
                self.request_purge_folder(root.to_string());
            }
        }
    }

    /// Панель «Индекс» с главного экрана — в том же стиле, что и основное окно.
    pub(super) fn draw_index_info_panel(&mut self, ctx: &egui::Context) {
        show_styled_panel(ctx, "index-info", 22.0, |ui| {
            ui.set_min_height(ui.available_height());
            let (back, hide) = panel_header(ui, "Вернуться к поиску");
            if back {
                self.show_info = false;
            }
            if hide {
                self.close_window(ctx);
            }
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Индекс")
                    .size(20.0)
                    .strong()
                    .color(c_text()),
            );
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("index_info_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.index_summary_ui(ui, true);
                    if self.indexing {
                        ui.add_space(6.0);
                        draw_index_progress(self, ui);
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    settings_section(ui, "Папки в индексе");
                    let counts = self.folder_counts();
                    roots_card(&counts, &self.disabled_roots, ui);
                    ui.add_space(8.0);
                    ui.separator();
                    ui.horizontal(|ui| {
                        if pill_button(ui, "Открыть результаты в браузере").clicked()
                        {
                            self.open_in_browser();
                        }
                        if pill_button(ui, "Настройки папок").clicked() {
                            self.show_info = false;
                            self.open_settings();
                        }
                    });
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&self.status)
                                .color(c_muted())
                                .size(12.0),
                        )
                        .wrap(),
                    );
                    ui.label(
                        egui::RichText::new(format!("Поисковик {APP_VERSION}"))
                            .color(c_muted())
                            .size(11.0),
                    );
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_counts_are_grouped() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1\u{2009}000");
        assert_eq!(format_count(1_032_691), "1\u{2009}032\u{2009}691");
    }
}
