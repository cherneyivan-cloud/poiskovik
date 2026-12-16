//! Отрисовка окна поиска: шапка, строка запроса, фильтры, карточки и статус.

use super::*;

impl App {
    /// Палитра команд: поиск, фильтры, список результатов и строка статуса.
    pub(super) fn draw_palette(&mut self, ctx: &egui::Context) {
        if !self.centered {
            self.center_window(ctx);
            self.centered = true;
        }
        // Скрытие при потере фокуса (не мешаем настройкам и диалогам выбора папок).
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if self.was_focused && !focused && !self.show_settings && !self.show_info {
            self.hide_window(ctx);
        }
        self.was_focused = focused;

        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                // Фон окна: плавающая полупрозрачная панель с обводкой и тенью.
                // Светлая тема: мягкая поверхность #F8FAFC, белые карточки и поля.
                let frame = egui::Frame::none()
                    .fill(c_bg())
                    .stroke(egui::Stroke::new(1.0_f32, c_border()))
                    .rounding(egui::Rounding::same(16.0))
                    .shadow(egui::epaint::Shadow {
                        offset: egui::vec2(0.0, 10.0),
                        blur: 28.0,
                        spread: 0.0,
                        color: egui::Color32::from_black_alpha(30),
                    })
                    .outer_margin(egui::Margin::same(16.0))
                    .inner_margin(egui::Margin::same(16.0));
                // Кнопка «✕», «Настройки» и остальные элементы шапки рисуются
                // поверх фона и обрабатывают клики сами; на пустом месте шапки
                // срабатывает drag фона, и окно можно тянуть за всю шапку.
                let window_bg = ui.interact(
                    ui.available_rect_before_wrap(),
                    ui.id().with("window_bg_drag"),
                    egui::Sense::click_and_drag(),
                );
                frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.palette_content(ctx, ui);
                });
                if window_bg.drag_started() {
                    begin_window_drag(ctx);
                }
            });
    }

    /// Содержимое палитры (без фона).
    fn palette_content(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        // Шапка: иконка приложения, название и меню справа.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let brand = ui
                .horizontal(|ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::hover());
                    // Векторная отрисовка вместо уменьшения 256px-текстуры:
                    // на 30px и при любом DPI иконка остаётся чёткой, без мыла.
                    draw_app_icon(ui.painter(), rect);
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("Поисковик")
                            .size(19.0)
                            .strong()
                            .color(c_title()),
                    );
                })
                .response
                .interact(egui::Sense::click_and_drag());
            // Отступ от названия до соседних элементов управления (в т.ч. в компактной шапке).
            ui.add_space(8.0);
            // Окно можно двигать, потянув за иконку/название в шапке.
            // Тянем окно только при настоящем перетаскивании: клик по названию
            // не должен уходить в нативный цикл перемещения (он «съедал» мышь,
            // и следующие клики попадали мимо кнопок).
            if brand.drag_started() {
                begin_window_drag(ctx);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if menu_text(ui, "✕")
                    .on_hover_text("Скрыть в трей (Esc)")
                    .clicked()
                {
                    self.close_window(ctx);
                }
                ui.add_space(4.0);
                if menu_item(ui, MenuIcon::Gear, "Настройки")
                    .on_hover_text("Папки, тема, индекс")
                    .clicked()
                {
                    self.open_settings();
                }
                ui.add_space(4.0);
                if menu_item(ui, MenuIcon::Globe, "Расширенный поиск")
                    .on_hover_text("Результаты в браузере")
                    .clicked()
                {
                    self.open_in_browser();
                }
                ui.add_space(4.0);
                if pill_button(ui, "Индекс")
                    .on_hover_text("Состояние индекса и папки")
                    .clicked()
                {
                    self.show_info = !self.show_info;
                }
                if let Some(upd) = self.update.clone() {
                    ui.add_space(4.0);
                    let label = if self.update_downloading {
                        format!("Загрузка обновления {}…", upd.version)
                    } else {
                        format!("Обновление {}", upd.version)
                    };
                    if menu_text(ui, &label)
                        .on_hover_text("Скачать и установить обновление (программа перезапустится)")
                        .clicked()
                    {
                        self.start_update(ctx);
                    }
                }
                ui.add_space(8.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(78.0, 20.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let (dot, _) =
                            ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot.center(), 3.5, c_online());
                        ui.add_space(2.0);
                        ui.label(egui::RichText::new("В сети").color(c_online()).size(13.0));
                    },
                );
            });
        });

        ui.add_space(12.0);

        // Поле поиска: белая карточка со скруглением 14px, мягкой лупой и клавишей Esc.
        egui::Frame::none()
            .fill(c_window())
            .stroke(egui::Stroke::new(1.0_f32, c_border()))
            .rounding(egui::Rounding::same(14.0))
            .shadow(egui::epaint::Shadow {
                offset: egui::vec2(0.0, 2.0),
                blur: 8.0,
                spread: 0.0,
                color: egui::Color32::from_black_alpha(10),
            })
            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    draw_magnifier(ui);
                    let resp = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.query)
                                .hint_text(
                                    egui::RichText::new("Поиск файлов")
                                        .color(egui::Color32::from_rgb(148, 163, 184)),
                                )
                                .font(egui::TextStyle::Heading)
                                .text_color(c_text())
                                .frame(false)
                                .desired_width((ui.available_width() - 60.0).max(120.0)),
                        )
                        .on_hover_text(if self.advanced_query {
                            "Операторы: И/AND, ИЛИ/OR, НЕ/NOT или -слово, \"точная фраза\", \
                             «нестрогая фраза», filetype:dwg, intitle:слово, inurl:папка, \
                             AROUND(5)"
                        } else {
                            "Фразы в кавычках, -слово и filetype: работают и без расширенного синтаксиса"
                        });
                    if resp.changed() {
                        self.pending_search = true;
                        self.last_edit = Some(std::time::Instant::now());
                        ctx.request_repaint_after(std::time::Duration::from_millis(180));
                    }
                    if !resp.has_focus() && self.focus_query {
                        resp.request_focus();
                    }
                    if resp.has_focus() && ctx.input(|i| i.focused) {
                        self.focus_query = false;
                    }
                    let _ = esc_badge(ui);
                });
            });

        ui.add_space(8.0);
        // Фильтры слева, обновление индекса справа.
        ui.horizontal(|ui| {
            for filter in [
                Filter::All,
                Filter::Pdf,
                Filter::Sheets,
                Filter::Docs,
                Filter::Dwg,
            ] {
                if chip(ui, filter.label(), self.filter == filter).clicked() {
                    self.filter = filter;
                    self.run_search();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = "Индексация…";
                if pill_button(ui, label)
                    .on_hover_text(if self.indexing {
                        "Идёт индексация"
                    } else {
                        "Запустить переиндексацию сейчас"
                    })
                    .clicked()
                    && !self.indexing
                {
                    self.force_index();
                }
            });
        });

        ui.add_space(6.0);
        // Фильтр по каталогу и сортировка по дате изменения.
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Папка:").color(c_muted()).size(11.5));
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.dir_filter)
                    .hint_text(
                        egui::RichText::new("часть пути...")
                            .color(egui::Color32::from_rgb(148, 163, 184)),
                    )
                    .desired_width(250.0)
                    .text_color(c_text()),
            );
            if edit.changed() {
                self.run_search();
            }
            if !self.dir_filter.is_empty()
                && ui
                    .small_button("×")
                    .on_hover_text("Очистить фильтр по папке")
                    .clicked()
            {
                self.dir_filter.clear();
                self.run_search();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = format!("Сортировка: {}", self.sort.short_label());
                let sort_color = if is_dark() {
                    c_text()
                } else {
                    egui::Color32::from_rgb(71, 85, 105)
                };
                ui.menu_button(
                    egui::RichText::new(label).color(sort_color).size(12.0),
                    |ui| {
                        for mode in SortMode::ALL {
                            if ui
                                .selectable_label(self.sort == mode, mode.label())
                                .clicked()
                            {
                                self.sort = mode;
                                self.run_search();
                                ui.close_menu();
                            }
                        }
                    },
                )
                .response
                .on_hover_text("Порядок результатов и период по дате изменения");
            });
        });

        ui.add_space(8.0);
        ui.painter().hline(
            ui.max_rect().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0_f32, c_border()),
        );
        ui.add_space(6.0);

        // Данные строк (сниппеты содержимого для каждой карточки). Пересобираются
        // только при смене результатов или запроса, а не на каждом кадре.
        let query = self.query.clone();
        if self.rows_version != self.hits_version || self.rows_query != query {
            self.rows = build_rows(&self.hits, &query);
            self.rows_version = self.hits_version;
            self.rows_query = query.clone();
        }
        let rows = std::mem::take(&mut self.rows);

        let list_height = (ui.available_height() - 30.0).max(80.0);
        let mut open_selected: Option<String> = None;
        egui::ScrollArea::vertical()
            .max_height(list_height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if rows.is_empty() {
                    ui.add_space(14.0);
                    let hint = if self.query.trim().is_empty() {
                        "Начните вводить — поиск по имени и содержимому файлов."
                    } else if !query_ready(&self.query) {
                        "Введите минимум 3 символа."
                    } else {
                        "Ничего не найдено."
                    };
                    ui.label(egui::RichText::new(hint).color(c_muted()));
                    return;
                }
                for (i, row) in rows.iter().enumerate() {
                    let selected = i == self.selected;
                    let fill = if selected { c_selected() } else { c_window() };
                    let card_stroke = if selected {
                        if is_dark() {
                            egui::Color32::from_rgb(59, 130, 246)
                        } else {
                            egui::Color32::from_rgb(191, 219, 254)
                        }
                    } else {
                        c_border()
                    };
                    let card = egui::Frame::none()
                        .fill(fill)
                        .stroke(egui::Stroke::new(1.0_f32, card_stroke))
                        .rounding(egui::Rounding::same(14.0))
                        .inner_margin(egui::Margin::symmetric(14.0, 12.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                file_badge(ui, &row.name);
                                ui.add_space(8.0);
                                ui.vertical(|ui| {
                                    // Колонка текста не должна заезжать под размер/дату/меню.
                                    ui.set_max_width((ui.available_width() - 280.0).max(160.0));
                                    ui.add(egui::Label::new(row.title_job.clone()).truncate())
                                        .on_hover_text(&row.path);
                                    let mut subtitle = row.dir.clone();
                                    if row.copies > 1 {
                                        subtitle.push_str(&format!(" · копий: {}", row.copies));
                                    }
                                    if row.versions > 1 {
                                        subtitle.push_str(&format!(" · версий: {}", row.versions));
                                    }
                                    if row.thread > 1 {
                                        subtitle.push_str(&format!(" · писем: {}", row.thread));
                                    }
                                    // Путь: полный, с обрезкой по ширине («…» в конце);
                                    // полный путь — во всплывающей подсказке.
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(subtitle)
                                                .color(c_muted())
                                                .size(12.0),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&row.path);
                                    if let Some(job) = row.snippet_job.clone() {
                                        ui.add_space(4.0);
                                        ui.label(job);
                                    }
                                    if selected {
                                        // Команды файла кнопками у выбранного результата.
                                        ui.add_space(5.0);
                                        ui.horizontal(|ui| {
                                            if ui.small_button("Открыть").clicked() {
                                                open_selected = Some(row.path.clone());
                                            }
                                            if ui.small_button("С помощью").clicked() {
                                                open_with(&row.path);
                                            }
                                            if ui.small_button("В папке").clicked() {
                                                reveal_in_folder(&row.path);
                                            }
                                            if ui.small_button("Копировать путь").clicked()
                                            {
                                                ui.ctx().copy_text(row.path.clone());
                                            }
                                            if ui.small_button("Свойства").clicked() {
                                                show_properties(&row.path);
                                            }
                                        });
                                    }
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Min),
                                    |ui| {
                                        // Кнопка команд файла (как контекстное меню Проводника).
                                        ui.menu_button(
                                            egui::RichText::new("...").color(c_muted()).size(12.0),
                                            |ui| {
                                                hit_actions(ui, &row.path, &mut open_selected);
                                            },
                                        )
                                        .response
                                        .on_hover_text(
                                            "Открыть, «с помощью», показать в папке, \
                                             копировать путь, свойства",
                                        );
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{} · {} · {}",
                                                human_size(row.size),
                                                format_date_ms(row.mtime),
                                                human_age(row.mtime)
                                            ))
                                            .color(c_muted())
                                            .size(11.0),
                                        );
                                        if selected {
                                            ui.add(egui::Label::new(
                                                egui::RichText::new("Enter")
                                                    .color(c_muted())
                                                    .size(10.5),
                                            ));
                                        }
                                    },
                                );
                            });
                        });
                    // Правый клик по карточке — те же команды.
                    card.response
                        .context_menu(|ui| hit_actions(ui, &row.path, &mut open_selected));
                    let card_rect = card.response.rect;
                    if selected {
                        // Акцентная полоса у левого края выбранной карточки.
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(
                                card_rect.left_top() + egui::vec2(0.0, 7.0),
                                egui::vec2(3.0, (card_rect.height() - 14.0).max(8.0)),
                            ),
                            egui::Rounding::same(2.0),
                            c_accent(),
                        );
                    }
                    let frame_resp = card.response.interact(egui::Sense::click());
                    if frame_resp.clicked() {
                        self.selected = i;
                    }
                    if frame_resp.double_clicked() {
                        open_selected = Some(row.path.clone());
                    }
                    if selected && self.scroll_to_selected {
                        frame_resp.scroll_to_me(Some(egui::Align::Center));
                    }
                    ui.add_space(10.0);
                }
            });
        self.rows = rows;
        self.scroll_to_selected = false;
        if let Some(path) = open_selected {
            open_path(&path);
        }

        ui.add_space(4.0);
        ui.painter().hline(
            ui.max_rect().x_range(),
            ui.cursor().top(),
            egui::Stroke::new(1.0_f32, c_border()),
        );
        ui.add_space(4.0);
        // Левая и правая части строки не должны наезжать друг на друга: сначала
        // рисуем подсказку справа, затем левую часть в оставшемся месте с обрезкой
        // (длинное имя файла иначе перекрывает «Стрелки — выбор…»).
        let total = if self.query.trim().is_empty() || !query_ready(&self.query) {
            0
        } else {
            self.hits_total
        };
        let mut left = format!("Найдено {total} файлов");
        if self.indexing {
            left.push(' ');
            left.push_str(&match self.progress.as_ref() {
                Some(p) => match p.fraction() {
                    Some(f) => {
                        let mut text = format!(
                            "· индексация {:.0}% ({} из {})",
                            f * 100.0,
                            p.done(),
                            p.total()
                        );
                        let reused = p.reused();
                        if reused > 0 {
                            text.push_str(&format!(" · переиспользовано {reused}"));
                        }
                        if f < 1.0
                            && let Some(current) = p.current()
                        {
                            text.push_str(&format!(" · {}", short_name(&current)));
                        }
                        text
                    }
                    None => match p.discovered() {
                        0 => "· индексация: обход папок…".to_string(),
                        n => format!("· индексация: найдено {n} файлов"),
                    },
                },
                None => "· индексация: подготовка…".to_string(),
            });
        } else if self.loading {
            left.push_str(" · загрузка индекса…");
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new("Стрелки — выбор   Enter — открыть   Esc — закрыть")
                    .color(c_muted())
                    .size(11.5),
            );
            ui.add_space(4.0);
            draw_arrows(ui);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(left).color(c_muted()).size(11.5))
                        .truncate(),
                );
            });
        });
    }
}
