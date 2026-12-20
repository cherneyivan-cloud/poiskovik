//! Панели «Настройки» и «Индекс» в едином стиле с главным окном.
//!
//! Все три экрана используют одну рамку (`show_styled_panel`): скруглённые углы,
//! фон/границы/тень, перетаскивание окна за свободную область и кнопку скрытия
//! в трей. Раньше настройки рисовались отдельной копией рамки без drag, а
//! сведения об индексе — стандартным `egui::Window` с чужим оформлением.

use super::*;

/// Окно-панель в стиле основного приложения с перетаскиванием за фон.
pub(super) fn show_styled_panel(
    ctx: &egui::Context,
    id_salt: &str,
    pad: f32,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    egui::CentralPanel::default()
        .frame(egui::Frame::none())
        .show(ctx, |ui| {
            let maximized = ctx.input(|i| i.viewport().maximized).unwrap_or(false);
            let outer = if maximized { 0.0 } else { 12.0 };
            let radius = if maximized { 0.0 } else { 12.0 };
            let rect = ui.available_rect_before_wrap();
            if !maximized {
                // Ручки изменения размера по краям прозрачного поля: окно без
                // системной рамки остаётся resizable при любом DPI.
                let wr = rect.shrink(outer);
                let edge = 7.0_f32;
                let corner = 14.0_f32;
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
            // Фон регистрируется до содержимого: кнопки, поля и прокрутка
            // получают клики первыми, а пустая область/заголовок двигают окно.
            let window_bg = ui.interact(
                rect,
                ui.id().with(("window_bg_drag", id_salt)),
                egui::Sense::click_and_drag(),
            );
            let frame = egui::Frame::none()
                .fill(c_bg())
                .stroke(egui::Stroke::new(1.0_f32, c_border()))
                .rounding(egui::Rounding::same(radius))
                .shadow(egui::epaint::Shadow {
                    offset: egui::vec2(0.0, 10.0),
                    blur: 36.0,
                    spread: 0.0,
                    color: egui::Color32::from_black_alpha(36),
                })
                .outer_margin(egui::Margin::same(outer))
                .inner_margin(egui::Margin::same(pad));
            frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                add_contents(ui);
            });
            if window_bg.drag_started() {
                begin_window_drag(ctx);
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

    /// Сведения об индексе внутри окна настроек.
    fn settings_index_info_ui(&mut self, ui: &mut egui::Ui) {
        self.index_summary_ui(ui, false);
        ui.add_space(6.0);
        if self.indexing {
            draw_index_progress(self, ui);
        } else if let Some(pending) = self.pending_roots.as_ref().filter(|v| !v.is_empty()) {
            ui.label(
                egui::RichText::new(format!(
                    "Отложена индексация {} папк(и) до простоя.",
                    pending.len()
                ))
                .color(c_muted())
                .size(12.0),
            );
        }
    }

    /// Окно настроек: системные параметры, папки поиска и сведения об индексе.
    pub(super) fn draw_settings_panel(&mut self, ctx: &egui::Context) {
        let index_dir = storage::index_dir();
        show_styled_panel(ctx, "settings", 22.0, |ui| {
            ui.set_min_height(ui.available_height());
            let (back, hide) = panel_header(ui, "Вернуться к поиску");
            if back {
                self.show_settings = false;
                self.edit_roots = false;
            }
            if hide {
                self.close_window(ctx);
            }
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Настройки")
                    .size(20.0)
                    .strong()
                    .color(c_text()),
            );
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("settings_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // ==== Системные ====
                    settings_section(ui, "Системные");
                    let autostart = ui
                        .checkbox(
                            &mut self.autostart,
                            "Запускать при входе в Windows (автозапуск)",
                        )
                        .on_hover_text(
                            "Автоматически запускать Поисковик после входа в систему",
                        );
                    if autostart.changed() {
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
                                self.status =
                                    format!("Не удалось изменить автозапуск: {e}");
                            }
                        }
                    }
                    let prevent_sleep = ui
                        .checkbox(
                            &mut self.prevent_sleep,
                            "Не переходить в спящий режим при полной индексации",
                        )
                        .on_hover_text(
                            "Не даёт Windows уйти в автоматический сон (включая Modern Standby), пока идёт индексация. Ручной сон из меню «Пуск» Windows не блокируется. Сохраняется кнопкой «Сохранить».",
                        );
                    if prevent_sleep.changed() {
                        let mut settings = storage::load_settings(&index_dir);
                        settings.prevent_sleep = self.prevent_sleep;
                        let _ = storage::save_settings(&index_dir, &settings);
                        self.sync_sleep_guard();
                    }
                    ui.horizontal(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        draw_theme_at(ui.painter(), rect.center(), self.dark);
                        let mut dark = self.dark;
                        if ui.checkbox(&mut dark, "Тёмная тема").changed() {
                            self.set_theme(ctx, dark);
                        }
                    });

                    ui.add_space(6.0);
                    ui.separator();

                    // ==== Настройки поиска ====
                    settings_section(ui, "Настройки поиска");
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                "Папки для индексирования. Галочка «обновлять» включает/выключает папку из обновления; найденное остаётся в поиске.",
                            )
                            .color(c_muted())
                            .size(12.5),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);

                    // Список выбранных папок с удалением и статусом индекса.
                    let roots = parse_roots(&self.settings_text);
                    let counts = self.folder_counts();
                    if roots.is_empty() {
                        ui.label(egui::RichText::new("Пока ни одной папки.").weak());
                    } else {
                        egui::ScrollArea::vertical()
                            .max_height(160.0)
                            .id_salt("roots_list")
                            .show(ui, |ui| {
                                for (root, count) in &counts {
                                    let mut enabled =
                                        !storage::root_is_disabled(&self.disabled_roots, root);
                                    let row_w = ui.available_width();
                                    ui.horizontal(|ui| {
                                        ui.set_max_width(row_w);
                                        let row_left = ui.cursor().min.x;
                                        if ui
                                            .small_button("X")
                                            .on_hover_text("Убрать папку")
                                            .clicked()
                                        {
                                            let mut kept: Vec<String> = Vec::new();
                                            let mut removed = false;
                                            for line in self.settings_text.lines() {
                                                let parsed = parse_roots(line);
                                                let same = parsed
                                                    .first()
                                                    .is_some_and(|p| p.eq_ignore_ascii_case(root));
                                                if same && !removed {
                                                    removed = true;
                                                    continue;
                                                }
                                                kept.push(line.to_string());
                                            }
                                            self.settings_text = kept.join("\n");
                                            let key = storage::root_key(root);
                                            self.disabled_roots.retain(|r| {
                                                storage::root_key(r) != key
                                            });
                                        }
                                        let toggle = ui
                                            .checkbox(&mut enabled, "обновлять")
                                            .on_hover_text(
                                                "Обновлять папку при индексации и слежении; снимите — папка выключится из обновления, найденные документы останутся в поиске",
                                            );
                                        if toggle.changed() {
                                            let norm = storage::normalize_root_path(root);
                                            let key = storage::root_key(&norm);
                                            if enabled {
                                                self.disabled_roots.retain(|r| {
                                                    storage::root_key(r) != key
                                                });
                                            } else if !storage::root_is_disabled(
                                                &self.disabled_roots,
                                                &norm,
                                            ) {
                                                self.disabled_roots.push(norm.clone());
                                            }
                                            self.disabled_roots =
                                                storage::dedupe_roots(&self.disabled_roots);
                                            let mut settings =
                                                storage::load_settings(&index_dir);
                                            settings.disabled_roots =
                                                self.disabled_roots.clone();
                                            let _ = storage::save_settings(&index_dir, &settings);
                                            self.status = if enabled {
                                                format!("Папка включена в обновление: {norm}")
                                            } else {
                                                format!("Папка выключена из обновления: {norm}")
                                            };
                                            self.restart_watcher();
                                        }
                                        let right_w = if enabled { 150.0 } else { 230.0 };
                                        let used = (ui.cursor().min.x - row_left).max(0.0);
                                        let path_w = (row_w - used - right_w - 16.0).max(80.0);
                                        ui.add_sized(
                                            [path_w, 18.0],
                                            egui::Label::new(
                                                egui::RichText::new(root)
                                                    .monospace()
                                                    .color(if enabled { c_text() } else { c_muted() }),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(root);
                                        ui.allocate_ui_with_layout(
                                            egui::vec2(right_w, 18.0),
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                match count {
                                                    None => {
                                                        ui.label(
                                                            egui::RichText::new("подсчёт…")
                                                                .color(c_muted()),
                                                        );
                                                    }
                                                    Some(0) => {
                                                        ui.label(
                                                            egui::RichText::new("нет в индексе")
                                                                .weak(),
                                                        );
                                                    }
                                                    Some(n) => {
                                                        ui.label(
                                                            egui::RichText::new(format!(
                                                                "{} документов",
                                                                format_count(*n)
                                                            ))
                                                            .color(if enabled {
                                                                c_green()
                                                            } else {
                                                                c_muted()
                                                            }),
                                                        );
                                                    }
                                                }
                                                if !enabled {
                                                    ui.label(
                                                        egui::RichText::new("выключена")
                                                            .color(c_muted()),
                                                    );
                                                }
                                            },
                                        );
                                    });
                                }
                            });
                    }

                    ui.horizontal(|ui| {
                        if ui.button("+ Добавить папку…").clicked() {
                            // Окно приложения всегда поверх всех окон; на время
                            // системного диалога выбора папки снимаем topmost,
                            // иначе диалог оказывается под окном настроек.
                            #[cfg(windows)]
                            blocking_hook::set_topmost(false);
                            let picked = rfd::FileDialog::new()
                                .set_title("Папка для индексирования")
                                .pick_folder();
                            #[cfg(windows)]
                            blocking_hook::set_topmost(true);
                            if let Some(folder) = picked {
                                let path = storage::normalize_root_path(
                                    &folder.display().to_string(),
                                );
                                let path_key = storage::root_key(&path);
                                let already = path.is_empty()
                                    || roots.iter().any(|r| storage::root_key(r) == path_key);
                                if !already {
                                    if !self.settings_text.trim().is_empty() {
                                        self.settings_text.push('\n');
                                    }
                                    self.settings_text.push_str(&path);
                                } else {
                                    self.status =
                                        "Папка уже добавлена в список.".to_string();
                                }
                            }
                        }
                        if ui.button("Изменить список").clicked() {
                            self.edit_roots = !self.edit_roots;
                        }
                    });

                    if self.edit_roots {
                        egui::ScrollArea::vertical()
                            .max_height(140.0)
                            .id_salt("roots_edit")
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.settings_text)
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(8)
                                        .code_editor(),
                                );
                            });
                    }

                    ui.add_space(8.0);
                    ui.checkbox(
                        &mut self.auto_index,
                        "Обновлять папки: следить за изменениями и обновлять при простое (≥ 10 минут)",
                    )
                    .on_hover_text(
                        "Снимите галочку, чтобы полностью выключить обновление папок (и слежение, и автоиндексацию). Сохраняется кнопкой «Сохранить».",
                    );
                    ui.add_space(4.0);
                    let pause_on_active = ui
                        .checkbox(
                            &mut self.pause_on_active,
                            "Приостанавливать индексацию, когда вы работаете (возобновлять на простое)",
                        )
                        .on_hover_text(
                            "По умолчанию индексация идёт в фоне и не отменяется при активности. Включите, чтобы останавливать скан при вводе и продолжать после 10 минут простоя.",
                        );
                    if pause_on_active.changed() {
                        let mut settings = storage::load_settings(&index_dir);
                        settings.pause_on_active = self.pause_on_active;
                        let _ = storage::save_settings(&index_dir, &settings);
                    }
                    let advanced = ui
                        .checkbox(
                            &mut self.advanced_query,
                            "Расширенный запрос: И, ИЛИ, НЕ, кавычки, операторы",
                        )
                        .on_hover_text(
                            "Например: смета И (ГИП ИЛИ СП) -черновик · \
                             filetype:dwg intitle:\"план 1\" · \
                             \"кино\" AROUND(3) \"Москва\" · «нестрогая фраза»",
                        );
                    if advanced.changed() {
                        let mut settings = storage::load_settings(&index_dir);
                        settings.advanced_query = self.advanced_query;
                        let _ = storage::save_settings(&index_dir, &settings);
                        self.run_search();
                    }

                    ui.add_space(6.0);
                    ui.separator();
                    settings_section(ui, "Сведения об индексе");
                    self.settings_index_info_ui(ui);

                    ui.add_space(6.0);
                    ui.separator();
                    // Прогресс индексации: проценты и счётчики файлов.
                    if self.indexing {
                        ui.label("Индексация:");
                        draw_index_progress(self, ui);
                    }
                    ui.horizontal(|ui| {
                        if self.indexing {
                            ui.add(egui::Button::new("Индексация…"));
                        } else {
                            if ui.button("Сохранить и проиндексировать").clicked() {
                                let roots: Vec<String> = parse_roots(&self.settings_text);
                                let mut settings = storage::load_settings(&index_dir);
                                settings.roots = roots.clone();
                                settings.auto_index = self.auto_index;
                                settings.pause_on_active = self.pause_on_active;
                                settings.advanced_query = self.advanced_query;
                                settings.prevent_sleep = self.prevent_sleep;
                                settings.autostart = self.autostart;
                                settings.disabled_roots = self.disabled_roots.clone();
                                if let Err(e) = storage::save_settings(&index_dir, &settings) {
                                    self.status =
                                        format!("Не удалось сохранить настройки: {e}");
                                    return;
                                }
                                self.restart_watcher();
                                if roots.is_empty() {
                                    self.status =
                                        "Папки не заданы — индексировать нечего.".to_string();
                                    return;
                                }
                                self.request_index(roots);
                            }
                            if ui
                                .button("▶ Проиндексировать сейчас")
                                .on_hover_text("Запустить сразу, не дожидаясь простоя")
                                .clicked()
                            {
                                let roots: Vec<String> = parse_roots(&self.settings_text);
                                let mut settings = storage::load_settings(&index_dir);
                                settings.roots = roots.clone();
                                settings.auto_index = self.auto_index;
                                settings.pause_on_active = self.pause_on_active;
                                settings.advanced_query = self.advanced_query;
                                settings.prevent_sleep = self.prevent_sleep;
                                settings.autostart = self.autostart;
                                settings.disabled_roots = self.disabled_roots.clone();
                                if let Err(e) = storage::save_settings(&index_dir, &settings) {
                                    self.status =
                                        format!("Не удалось сохранить настройки: {e}");
                                    return;
                                }
                                self.force_index();
                            }
                        }
                        if self.indexing {
                            if ui.button("Остановить индексацию").clicked() {
                                self.user_cancel_index();
                            }
                        } else if ui.button("Отмена").clicked() {
                            self.show_settings = false;
                        }
                    });
                    ui.add_space(6.0);
                    if ui.button("Подробнее об индексе").clicked() {
                        self.show_settings = false;
                        self.edit_roots = false;
                        self.show_info = true;
                    }
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&self.status).color(c_muted()).size(12.0),
                        )
                        .wrap(),
                    );
                    ui.label(
                        egui::RichText::new(format!("Поисковик {APP_VERSION}"))
                            .color(c_muted())
                            .size(11.0),
                    );
                    if let Some(upd) = self.update.clone() {
                        let label = if self.update_downloading {
                            format!("Загрузка обновления {}…", upd.version)
                        } else {
                            format!("Скачать обновление {}", upd.version)
                        };
                        if ui
                            .add_enabled(
                                !self.update_downloading,
                                egui::Button::new(label),
                            )
                            .on_hover_text(
                                "Скачать и установить обновление (программа перезапустится)",
                            )
                            .clicked()
                        {
                            self.start_update(ctx);
                        }
                        if ui
                            .small_button("Страница релиза")
                            .on_hover_text(&upd.url)
                            .clicked()
                        {
                            open_url(&upd.url);
                        }
                    }
                });
        });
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
