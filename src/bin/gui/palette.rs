//! Отрисовка главного окна поиска в стиле нового макета: заголовок окна,
//! тулбар, строка запроса, фильтры, панель результатов и нижняя строка.

use super::*;

impl App {
    /// Главный экран: строка заголовка окна + содержимое с отступами 30px.
    pub(super) fn draw_palette(&mut self, ctx: &egui::Context) {
        panels::show_styled_panel(ctx, "palette", 0.0, |ui| {
            self.draw_titlebar(ctx, ui);
            egui::Frame::none()
                .inner_margin(egui::Margin {
                    left: 30.0,
                    right: 30.0,
                    top: 22.0,
                    bottom: 16.0,
                })
                .show(ui, |ui| {
                    self.palette_content(ctx, ui);
                });
        });
        self.draw_row_menu(ctx);
    }

    /// Строка заголовка: название/иконка/«В сети» слева и стандартные кнопки
    /// управления окном справа. Окно перетаскивается за строку заголовка.
    pub(super) fn draw_titlebar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let maximized = ctx.input(|i| i.viewport().maximized).unwrap_or(false);
        let (rect, bar_resp) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 48.0),
            egui::Sense::click_and_drag(),
        );
        ui.painter()
            .rect_filled(rect, egui::Rounding::same(0.0), c_titlebar());
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            egui::Stroke::new(1.0_f32, c_titlebar_border()),
        );
        if bar_resp.drag_started() {
            begin_window_drag(ctx);
        }
        if bar_resp.double_clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }

        let mut do_minimize = false;
        let mut do_maximize = false;
        let mut do_close = false;
        let mut bar_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        bar_ui.spacing_mut().item_spacing.x = 10.0;
        bar_ui.add_space(22.0);
        let (icon_rect, _) =
            bar_ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::hover());
        draw_app_icon(bar_ui.painter(), icon_rect);
        let brand = bar_ui
            .add(
                egui::Label::new(
                    egui::RichText::new("Поисковик")
                        .size(14.5)
                        .strong()
                        .color(c_title()),
                )
                .sense(egui::Sense::click_and_drag()),
            )
            .on_hover_text("Перетащить окно");
        if brand.drag_started() {
            begin_window_drag(ctx);
        }
        bar_ui.add_space(8.0);
        let (dot_rect, _) = bar_ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
        bar_ui
            .painter()
            .circle_filled(dot_rect.center(), 3.5, c_online());
        bar_ui.add_space(1.0);
        let online_color = if is_dark() {
            c_online()
        } else {
            egui::Color32::from_rgb(82, 113, 93)
        };
        bar_ui.label(egui::RichText::new("В сети").size(12.0).color(online_color));

        bar_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if window_control_button(ui, MenuIcon::Close, "Скрыть в трей (Esc)").clicked()
            {
                do_close = true;
            }
            let max_icon = if maximized {
                MenuIcon::Restore
            } else {
                MenuIcon::Maximize
            };
            let max_hint = if maximized {
                "Восстановить окно"
            } else {
                "Развернуть окно"
            };
            if window_control_button(ui, max_icon, max_hint).clicked() {
                do_maximize = true;
            }
            if window_control_button(ui, MenuIcon::Minimize, "Свернуть окно").clicked()
            {
                do_minimize = true;
            }
        });
        drop(bar_ui);

        if do_minimize {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        if do_maximize {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
        if do_close {
            self.close_window(ctx);
        }
    }

    fn palette_content(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        // Заголовок страницы слева и кнопки «Индексация», «Расширенный поиск»,
        // «Настройки» справа.
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("Поиск файлов")
                        .size(23.0)
                        .strong()
                        .color(c_title()),
                );
                ui.add_space(1.0);
                ui.label(
                    egui::RichText::new("По имени и содержимому документов")
                        .size(13.0)
                        .color(c_muted()),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if toolbar_icon_button(ui, MenuIcon::Gear)
                    .on_hover_text("Настройки: папки, тема, состояние индекса")
                    .clicked()
                {
                    self.open_settings();
                }
                ui.add_space(4.0);
                if toolbar_button(ui, Some(MenuIcon::List), "Расширенный поиск", false)
                    .on_hover_text("Открыть расширенный поиск в браузере")
                    .clicked()
                {
                    self.open_in_browser();
                }
                ui.add_space(4.0);
                if toolbar_button(ui, None, "Индексация", self.show_info)
                    .on_hover_text(if self.indexing {
                        "Идёт индексация — открыть состояние индекса"
                    } else {
                        "Состояние индекса, папки и запуск индексации"
                    })
                    .clicked()
                {
                    self.show_info = !self.show_info;
                }
                if let Some(upd) = self.update.clone() {
                    ui.add_space(4.0);
                    let label = if self.update_downloading {
                        format!("Загрузка {}…", upd.version)
                    } else {
                        format!("Обновление {}", upd.version)
                    };
                    if toolbar_button(ui, None, &label, false)
                        .on_hover_text("Скачать и установить обновление (программа перезапустится)")
                        .clicked()
                    {
                        self.start_update(ctx);
                    }
                }
            });
        });

        ui.add_space(16.0);
        self.draw_search_box(ctx, ui);
        ui.add_space(10.0);
        self.draw_filters_row(ctx, ui);
        ui.add_space(14.0);

        let query = self.query.clone();
        if self.rows_version != self.hits_version || self.rows_query != query {
            self.rows = build_rows(&self.hits, &query);
            self.rows_version = self.hits_version;
            self.rows_query = query.clone();
        }
        let rows = std::mem::take(&mut self.rows);
        let footer_reserve = 32.0_f32;
        let panel_height = (ui.available_height() - footer_reserve).max(160.0);
        let mut pending_action: Option<(FileAction, String)> = None;
        let mut menu_request: Option<RowMenu> = None;
        let mut reload_requested = false;
        let mut settings_requested = false;
        let mut index_requested = false;
        self.selected_row_rect = None;

        let panel = egui::Frame::none()
            .fill(c_window())
            .stroke(egui::Stroke::new(1.0_f32, c_border()))
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin::same(0.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(panel_height);
                ui.set_max_height(panel_height);

                // Шапка панели результатов: заголовок и выбор сортировки.
                let (head_rect, _) =
                    ui.allocate_exact_size(egui::vec2(ui.available_width(), 53.0), egui::Sense::hover());
                ui.painter().hline(
                    head_rect.x_range(),
                    head_rect.bottom() - 0.5,
                    egui::Stroke::new(1.0_f32, c_border()),
                );
                let mut head_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(head_rect.shrink2(egui::vec2(20.0, 0.0)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                head_ui.label(
                    egui::RichText::new("Результаты поиска")
                        .size(13.0)
                        .strong()
                        .color(c_title()),
                );
                head_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let sort_color = if is_dark() {
                        c_muted()
                    } else {
                        egui::Color32::from_rgb(100, 117, 138)
                    };
                    let sort_resp = egui::menu::menu_custom_button(
                        ui,
                        egui::Button::new(
                            egui::RichText::new(format!("{}    ", self.sort.label()))
                                .size(12.0)
                                .color(sort_color),
                        )
                        .frame(false),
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
                    let cr = sort_resp.rect.center();
                    let arrow_c = egui::pos2(sort_resp.rect.right() - 6.0, cr.y + 0.5);
                    let stroke = egui::Stroke::new(1.25_f32, sort_color);
                    ui.painter().line_segment(
                        [
                            arrow_c + egui::vec2(-3.2, -1.7),
                            arrow_c + egui::vec2(0.0, 1.6),
                        ],
                        stroke,
                    );
                    ui.painter().line_segment(
                        [
                            arrow_c + egui::vec2(0.0, 1.6),
                            arrow_c + egui::vec2(3.2, -1.7),
                        ],
                        stroke,
                    );
                });
                drop(head_ui);

                let body_height = (panel_height - 54.0).max(80.0);
                egui::ScrollArea::vertical()
                    .id_salt("results_scroll")
                    .max_height(body_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.index_error {
                            let msg = if self.status.trim().is_empty() {
                                "Индекс повреждён или недоступен. Проверьте настройки и перезапустите индексацию.".to_string()
                            } else {
                                self.status.clone()
                            };
                            draw_state_block(
                                ui,
                                body_height,
                                StateIcon::Error,
                                "Ошибка индексации",
                                &msg,
                            );
                            ui.add_space(10.0);
                            ui.vertical_centered(|ui| {
                                ui.horizontal(|ui| {
                                    let w = 250.0_f32;
                                    ui.add_space((ui.available_width() - w).max(0.0) / 2.0);
                                    if ui.button("Повторить загрузку").clicked() {
                                        reload_requested = true;
                                    }
                                    if ui.button("Открыть настройки").clicked() {
                                        settings_requested = true;
                                    }
                                });
                            });
                            return;
                        }
                        if self.loading && self.index.is_none() {
                            draw_state_block(
                                ui,
                                body_height,
                                StateIcon::Search,
                                "Загрузка индекса…",
                                "Подождите немного — поиск станет доступен сразу после загрузки.",
                            );
                            return;
                        }
                        if self.index.is_none() {
                            let msg = if self.status.trim().is_empty() {
                                "Укажите папки в настройках и запустите индексацию.".to_string()
                            } else {
                                self.status.clone()
                            };
                            draw_state_block(
                                ui,
                                body_height,
                                StateIcon::Search,
                                "Индекс ещё не создан",
                                &msg,
                            );
                            ui.add_space(10.0);
                            ui.vertical_centered(|ui| {
                                ui.horizontal(|ui| {
                                    let w = 250.0_f32;
                                    ui.add_space((ui.available_width() - w).max(0.0) / 2.0);
                                    if ui.button("Индексировать").clicked() {
                                        index_requested = true;
                                    }
                                    if ui.button("Открыть настройки").clicked() {
                                        settings_requested = true;
                                    }
                                });
                            });
                            return;
                        }
                        if self.query.trim().is_empty() {
                            draw_state_block(
                                ui,
                                body_height,
                                StateIcon::Search,
                                "Всё начинается с поиска",
                                "Введите название файла или слово из документа,\nчтобы увидеть результаты.",
                            );
                            return;
                        }
                        if !query_ready(&self.query) {
                            draw_state_block(
                                ui,
                                body_height,
                                StateIcon::Search,
                                "Введите ещё немного символов",
                                "Для поиска нужно минимум 3 символа.",
                            );
                            return;
                        }
                        if self.searching {
                            draw_state_block(
                                ui,
                                body_height,
                                StateIcon::Spinner,
                                "Идёт поиск…",
                                &format!("Запрос: «{}»", self.query.trim()),
                            );
                            return;
                        }
                        if rows.is_empty() {
                            draw_state_block(
                                ui,
                                body_height,
                                StateIcon::Search,
                                "Ничего не найдено",
                                "Попробуйте изменить запрос или снять фильтры.",
                            );
                            return;
                        }

                        ui.set_min_height((body_height - 6.0).max(60.0));
                        for (i, row) in rows.iter().enumerate() {
                            let selected = i == self.selected;
                            let fill = if selected {
                                c_selected()
                            } else {
                                c_window()
                            };
                            let card_stroke = if selected {
                                if is_dark() {
                                    egui::Color32::from_rgb(59, 130, 246)
                                } else {
                                    egui::Color32::from_rgb(191, 219, 254)
                                }
                            } else {
                                c_border()
                            };
                            let mut child_clicked = false;
                            let card = egui::Frame::none()
                                .fill(fill)
                                .stroke(egui::Stroke::new(1.0_f32, card_stroke))
                                .rounding(egui::Rounding::same(8.0))
                                .inner_margin(egui::Margin::symmetric(14.0, 11.0))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        file_badge(ui, &row.name);
                                        ui.add_space(8.0);
                                        ui.vertical(|ui| {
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
                                                ui.add_space(5.0);
                                                ui.horizontal_wrapped(|ui| {
                                                    let actions = [
                                                        ("Открыть", FileAction::Open),
                                                        ("Открыть каталог", FileAction::OpenFolder),
                                                        ("Копировать путь", FileAction::CopyPath),
                                                        ("Копировать файл", FileAction::CopyFile),
                                                    ];
                                                    for (label, action) in actions {
                                                        if ui.small_button(label).clicked() {
                                                            child_clicked = true;
                                                            pending_action =
                                                                Some((action, row.path.clone()));
                                                        }
                                                    }
                                                });
                                            }
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Min),
                                            |ui| {
                                                let more_resp = more_button(ui, selected);
                                                let more_rect = more_resp.rect;
                                                let more_activated =
                                                    more_resp.clicked() || key_activated(ui, &more_resp);
                                                let _ = more_resp.on_hover_text(
                                                    "Действия с файлом: открыть, открыть каталог, \
                                                     копировать путь, копировать файл (Shift+F10)",
                                                );
                                                if more_activated {
                                                    child_clicked = true;
                                                    menu_request = Some(RowMenu {
                                                        path: row.path.clone(),
                                                        anchor: egui::pos2(
                                                            more_rect.right() - 236.0,
                                                            more_rect.bottom() + 2.0,
                                                        ),
                                                        selected: 0,
                                                        opened_time: ui.input(|i| i.time),
                                                    });
                                                }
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
                            let card_rect = card.response.rect;
                            let (primary_click, secondary_click, double_click, click_pos, now) =
                                ui.ctx().input(|i| {
                                    (
                                        i.pointer.primary_clicked(),
                                        i.pointer.secondary_clicked(),
                                        i.pointer
                                            .button_double_clicked(egui::PointerButton::Primary),
                                        i.pointer.interact_pos(),
                                        i.time,
                                    )
                                });
                            let over_card =
                                click_pos.is_some_and(|pos| card_rect.contains(pos));
                            let hovered = ui
                                .ctx()
                                .input(|i| i.pointer.hover_pos())
                                .is_some_and(|pos| card_rect.contains(pos));
                            if !selected && hovered {
                                ui.painter().rect_stroke(
                                    card_rect,
                                    egui::Rounding::same(8.0),
                                    egui::Stroke::new(1.0_f32, c_search_border()),
                                );
                            }
                            if secondary_click && over_card {
                                menu_request = Some(RowMenu {
                                    path: row.path.clone(),
                                    anchor: click_pos.unwrap_or(card_rect.left_top()),
                                    selected: 0,
                                    opened_time: now,
                                });
                            }
                            if selected {
                                self.selected_row_rect = Some(card_rect);
                                ui.painter().rect_filled(
                                    egui::Rect::from_min_size(
                                        card_rect.left_top() + egui::vec2(0.0, 7.0),
                                        egui::vec2(3.0, (card_rect.height() - 14.0).max(8.0)),
                                    ),
                                    egui::Rounding::same(2.0),
                                    c_accent(),
                                );
                            }
                            if !child_clicked && over_card {
                                if double_click {
                                    pending_action =
                                        Some((FileAction::Open, row.path.clone()));
                                } else if primary_click {
                                    self.selected = i;
                                }
                            }
                            if selected && self.scroll_to_selected {
                                ui.scroll_to_rect(card_rect, Some(egui::Align::Center));
                            }
                            ui.add_space(6.0);
                        }
                    });
            });
        let panel_rect = panel.response.rect;
        let _ = panel_rect;
        self.rows = rows;
        self.scroll_to_selected = false;
        if let Some(menu) = menu_request {
            self.row_menu = Some(menu);
        }
        if reload_requested {
            self.reload_async(ctx, None);
        }
        if settings_requested {
            self.open_settings();
        }
        if index_requested {
            self.force_index();
        }
        if let Some((action, path)) = pending_action {
            self.perform_file_action(action, &path, ctx);
        }

        // Нижняя строка: число найденных файлов слева и подсказки клавиатуры справа.
        ui.add_space(10.0);
        // Низкая строка не должна утверждать «Найдено: 0 файлов», пока поиск ещё
        // не выполнялся: пустой/короткий запрос или идущий поиск подписываются явно.
        let mut left = if self.loading && self.index.is_none() {
            "Загрузка индекса…".to_string()
        } else if self.index_error {
            "Индекс недоступен".to_string()
        } else {
            footer_summary(&self.query, self.hits_total, self.searching)
        };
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
        } else if self.loading && self.index.is_some() {
            left.push_str(" · загрузка индекса…");
        }
        let (left_text, left_color) = if let Some(notice) = &self.notice {
            (
                notice.text.clone(),
                if notice.error {
                    c_pdf()
                } else {
                    c_accent_text()
                },
            )
        } else {
            (left, c_muted())
        };
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new("Esc — скрыть в трей")
                        .color(c_muted())
                        .size(11.5),
                )
                .on_hover_text("Esc скрывает окно в трей; приложение продолжает работу");
                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new("Enter — открыть")
                        .color(c_muted())
                        .size(11.5),
                );
                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new("Shift+F10 — действия")
                        .color(c_muted())
                        .size(11.5),
                )
                .on_hover_text(
                    "Меню действий выбранного результата: открыть, открыть каталог, \
                     копировать путь, копировать файл, открыть с помощью, свойства",
                );
                ui.add_space(12.0);
                ui.label(egui::RichText::new("выбор").color(c_muted()).size(11.5));
                ui.add_space(4.0);
                draw_arrows(ui);
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let label = egui::Label::new(
                        egui::RichText::new(&left_text).color(left_color).size(11.5),
                    )
                    .truncate();
                    let resp = ui.add(label);
                    if self.notice.is_some() {
                        resp.on_hover_text(&left_text);
                    }
                });
            });
        });
    }

    /// Всплывающее меню действий строки результата: открывается кнопкой «•••»,
    /// правым кликом по карточке или Shift+F10; закрывается Esc/кликом вне.
    fn draw_row_menu(&mut self, ctx: &egui::Context) {
        let Some(menu) = self.row_menu.clone() else {
            return;
        };
        let width = 236.0_f32;
        let item_h = 32.0_f32;
        let sep_h = 9.0_f32;
        let padding = 6.0_f32;
        let height = padding * 2.0 + item_h * FileAction::MENU.len() as f32 + sep_h;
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
        let mut activated: Option<FileAction> = None;
        let area = egui::Area::new(egui::Id::new("poiskovik_row_menu"))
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
                        for (idx, action) in FileAction::MENU.iter().enumerate() {
                            if idx == FileAction::SEPARATOR_AT {
                                ui.add_space(3.0);
                                let (line, _) = ui.allocate_exact_size(
                                    egui::vec2(ui.available_width(), 1.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    line,
                                    egui::Rounding::same(0.0),
                                    c_border(),
                                );
                                let (gap, _) = ui.allocate_exact_size(
                                    egui::vec2(ui.available_width(), 2.0),
                                    egui::Sense::hover(),
                                );
                                let _ = gap;
                            }
                            let selected = idx == menu.selected;
                            let resp = row_menu_item(ui, *action, selected);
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
            self.row_menu = None;
            self.perform_file_action(action, &menu.path, ctx);
        } else if clicked_outside {
            self.row_menu = None;
        }
    }

    fn draw_search_box(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let frame = egui::Frame::none()
            .fill(c_window())
            .stroke(egui::Stroke::new(1.0_f32, c_search_border()))
            .rounding(egui::Rounding::same(7.0))
            .shadow(egui::epaint::Shadow {
                offset: egui::vec2(0.0, 3.0),
                blur: 12.0,
                spread: 0.0,
                color: egui::Color32::from_black_alpha(16),
            })
            .inner_margin(egui::Margin::symmetric(14.0, 0.0))
            .show(ui, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 56.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        draw_magnifier(ui);
                        ui.add_space(10.0);
                        let resp = ui
                            .add(
                                egui::TextEdit::singleline(&mut self.query)
                                    .hint_text(
                                        egui::RichText::new("Найти файл или фразу в документе")
                                            .color(egui::Color32::from_rgb(138, 152, 168)),
                                    )
                                    .font(egui::FontId::proportional(16.0))
                                    .text_color(c_text())
                                    .frame(false)
                                    .desired_width((ui.available_width() - 54.0).max(120.0)),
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
                        let esc = esc_badge(ui);
                        esc.on_hover_text("Esc — скрыть окно в трей");
                    },
                );
            });
        let r = frame.response.rect;
        ui.painter().hline(
            r.left() + 2.0..=r.right() - 2.0,
            r.bottom() - 1.0,
            egui::Stroke::new(2.0_f32, c_accent()),
        );
    }

    fn draw_filters_row(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for filter in [
                Filter::All,
                Filter::Pdf,
                Filter::Sheets,
                Filter::Docs,
                Filter::Dwg,
                Filter::Outlook,
            ] {
                if chip(ui, filter.label(), self.filter == filter).clicked() {
                    self.filter = filter;
                    self.run_search();
                }
            }
            ui.add_space(4.0);
            let (divider, _) =
                ui.allocate_exact_size(egui::vec2(1.0, 24.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(divider, egui::Rounding::same(0.0), c_border());
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Папка")
                    .color(c_muted())
                    .size(12.5),
            );
            ui.add_space(2.0);
            let edit = ui
                .add(
                    egui::TextEdit::singleline(&mut self.dir_filter)
                        .hint_text(
                            egui::RichText::new("Имя или часть пути")
                                .color(egui::Color32::from_rgb(137, 150, 165)),
                        )
                        .font(egui::FontId::proportional(13.0))
                        .desired_width(220.0)
                        .frame(false)
                        .text_color(c_text()),
                )
                .on_hover_text(
                    "Фильтр по имени папки (без учёта регистра). Можно несколько слов — все должны встречаться в пути каталога; имя файла не учитывается.",
                );
            if edit.changed() {
                self.pending_search = true;
                self.last_edit = Some(std::time::Instant::now());
                ctx.request_repaint_after(std::time::Duration::from_millis(180));
            }
            if edit.has_focus() {
                let r = edit.rect;
                ui.painter().hline(
                    r.x_range(),
                    r.bottom() + 2.0,
                    egui::Stroke::new(1.5_f32, c_accent()),
                );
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
        });
    }
}

#[derive(Clone, Copy)]
enum StateIcon {
    Search,
    Spinner,
    Error,
}

/// Пустое/служебное состояние панели результатов: иконка в мягком квадрате,
/// заголовок и пояснение. Результаты поиска остаются реальными — здесь только
/// состояния до запроса, загрузки, выполнения и отсутствия результатов.
/// Пункт меню действий результата: строка во всю ширину меню, подсветка при
/// наведении и при выборе с клавиатуры (↑/↓).
fn row_menu_item(ui: &mut egui::Ui, action: FileAction, selected: bool) -> egui::Response {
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
    let color = if active { c_accent_text() } else { c_text() };
    ui.painter().text(
        egui::pos2(rect.left() + 12.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        action.label(),
        egui::FontId::proportional(13.0),
        color,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Подпись счётчика в нижней строке главного окна.
pub(super) fn footer_summary(query: &str, total: usize, searching: bool) -> String {
    if query.trim().is_empty() {
        "Введите запрос для поиска".to_string()
    } else if !query_ready(query) {
        "Введите минимум 3 символа".to_string()
    } else if searching {
        "Идёт поиск…".to_string()
    } else {
        format!("Найдено: {total} {}", plural_files(total))
    }
}

fn plural_files(n: usize) -> &'static str {
    let n = n % 100;
    if (11..=14).contains(&n) {
        return "файлов";
    }
    match n % 10 {
        1 => "файл",
        2..=4 => "файла",
        _ => "файлов",
    }
}

fn draw_state_block(
    ui: &mut egui::Ui,
    area_height: f32,
    icon: StateIcon,
    title: &str,
    message: &str,
) {
    let compact = area_height < 200.0;
    let top = if compact {
        6.0
    } else {
        (area_height * 0.20).clamp(16.0, 110.0)
    };
    let icon_box = if compact { 54.0 } else { 66.0 };
    let icon_radius = if compact { 12.5 } else { 15.0 };
    let title_size = if compact { 16.0 } else { 17.0 };
    let msg_size = if compact { 12.5 } else { 13.0 };
    ui.add_space(top);
    ui.vertical_centered(|ui| {
        match icon {
            StateIcon::Search => {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(icon_box, icon_box), egui::Sense::hover());
                ui.painter().rect_filled(
                    rect,
                    egui::Rounding::same(if compact { 14.0 } else { 18.0 }),
                    c_empty_bg(),
                );
                draw_magnifier_at(
                    ui.painter(),
                    rect.center(),
                    icon_radius,
                    c_empty_icon(),
                    if compact { 2.0 } else { 2.4 },
                );
            }
            StateIcon::Spinner => {
                ui.add_space(if compact { 4.0 } else { 12.0 });
                ui.add(
                    egui::Spinner::new()
                        .size(if compact { 28.0 } else { 36.0 })
                        .color(c_accent()),
                );
                ui.add_space(if compact { 4.0 } else { 12.0 });
            }
            StateIcon::Error => {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(icon_box, icon_box), egui::Sense::hover());
                ui.painter().rect_filled(
                    rect,
                    egui::Rounding::same(if compact { 14.0 } else { 18.0 }),
                    egui::Color32::from_rgb(253, 236, 236),
                );
                let c = rect.center();
                ui.painter()
                    .circle_stroke(c, icon_radius, egui::Stroke::new(2.2_f32, c_pdf()));
                ui.painter().line_segment(
                    [
                        c + egui::vec2(0.0, -icon_radius * 0.47),
                        c + egui::vec2(0.0, 2.0),
                    ],
                    egui::Stroke::new(2.2_f32, c_pdf()),
                );
                ui.painter()
                    .circle_filled(c + egui::vec2(0.0, icon_radius * 0.47), 1.4, c_pdf());
            }
        }
        ui.add_space(if compact { 8.0 } else { 16.0 });
        ui.label(
            egui::RichText::new(title)
                .size(title_size)
                .strong()
                .color(c_title()),
        );
        ui.add_space(if compact { 3.0 } else { 5.0 });
        for line in message.lines() {
            ui.label(egui::RichText::new(line).size(msg_size).color(c_muted()));
        }
    });
}
