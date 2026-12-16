//! Реализация `eframe::App`: обработка событий и отрисовка окна.

use super::*;

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_pending_update(ctx);
        self.check_wake_resume(ctx);
        self.handle_hotkeys(ctx);
        // Окно показано хоткеем Ctrl-Ctrl из скрытого состояния: фокусируем поле поиска.
        #[cfg(windows)]
        if blocking_hook::take_focus_request() {
            self.show_settings = false;
            self.show_info = false;
            self.focus_query = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
        if self.focus_query {
            // Активируем окно и поле поиска после запуска/показа из трея.
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        // Esc всегда закрывает окно (в настройках — тоже), как в оригинальном GDS.
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.close_window(ctx);
            return;
        }

        // Живой прогресс индексации: обновляем строку статуса и просим перерисовку,
        // пока скан идёт (иначе проценты «замирают»).
        if self.indexing {
            self.refresh_status();
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            // Во время индексации проверяем простой чаще: пользователь вернулся —
            // индексацию надо приостановить.
            if self
                .idle_checked
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(2))
            {
                self.idle_checked = Some(std::time::Instant::now());
                self.check_idle_auto_index();
            }
        } else if self
            .idle_checked
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(30))
        {
            self.idle_checked = Some(std::time::Instant::now());
            self.check_idle_auto_index();
        }

        self.handle_palette_keys(ctx);
        // Debounce ввода: поиск не на каждое нажатие, а через 180 мс тишины.
        if self.pending_search
            && self
                .last_edit
                .is_some_and(|t| t.elapsed() >= std::time::Duration::from_millis(180))
        {
            self.run_search();
        }

        // Панель настроек: папки для индексирования.
        if self.show_settings {
            let index_dir = storage::index_dir();
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
                .show(ctx, |ui| {
                    egui::Frame::none()
                        .fill(panel_fill(250))
                        .stroke(egui::Stroke::new(1.0_f32, c_border()))
                        .rounding(egui::Rounding::same(16.0))
                        .shadow(egui::epaint::Shadow {
                            offset: egui::vec2(0.0, 12.0),
                            blur: 34.0,
                            spread: 0.0,
                            color: egui::Color32::from_black_alpha(46),
                        })
                        .outer_margin(egui::Margin::same(16.0))
                        .inner_margin(egui::Margin::same(18.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            // Карточка настроек занимает всё окно, а не только высоту текста.
                            ui.set_min_height(ui.available_height());
                            ui.horizontal(|ui| {
                                if back_button(ui).clicked() {
                                    self.show_settings = false;
                                    self.edit_roots = false;
                                }
                            });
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
                                    "Не переходить в спящий режим до окончания индексации",
                                )
                                .on_hover_text(
                                    "Система не уйдёт в сон, пока идёт индексация; экран может гаснуть",
                                );
                            if prevent_sleep.changed() {
                                let mut settings = storage::load_settings(&index_dir);
                                settings.prevent_sleep = self.prevent_sleep;
                                let _ = storage::save_settings(&index_dir, &settings);
                                self.sync_sleep_guard();
                            }
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(14.0, 14.0),
                                    egui::Sense::hover(),
                                );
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
                            ui.label(
                                egui::RichText::new(
                                    "Папки для индексирования. Добавьте их кнопкой или впишите по одной в строке:",
                                )
                                .color(c_muted())
                                .size(12.5),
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
                                            ui.horizontal(|ui| {
                                                if ui
                                                    .small_button("X")
                                                    .on_hover_text("Убрать папку")
                                                    .clicked()
                                                {
                                                    // Убираем эту строку из текста настроек.
                                                    let mut kept: Vec<String> = Vec::new();
                                                    let mut removed = false;
                                                    for line in self.settings_text.lines() {
                                                        let parsed = parse_roots(line);
                                                        let same =
                                                            parsed.first().is_some_and(|p| {
                                                                p.eq_ignore_ascii_case(root)
                                                            });
                                                        if same && !removed {
                                                            removed = true;
                                                            continue;
                                                        }
                                                        kept.push(line.to_string());
                                                    }
                                                    self.settings_text = kept.join("\n");
                                                }
                                                let max_w =
                                                    (ui.available_width() - 130.0).max(120.0);
                                                ui.add_sized(
                                                    [max_w, 18.0],
                                                    egui::Label::new(
                                                        egui::RichText::new(root).monospace(),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(root);
                                                // Статус индекса по этой папке.
                                                if *count == 0 {
                                                    ui.label(
                                                        egui::RichText::new("нет в индексе").weak(),
                                                    );
                                                } else {
                                                    ui.label(
                                            egui::RichText::new(format!("{count} документов"))
                                                .color(c_green()),
                                        );
                                                }
                                            });
                                        }
                                    });
                            }

                            ui.horizontal(|ui| {
                                if ui.button("+ Добавить папку…").clicked()
                                    && let Some(folder) = rfd::FileDialog::new()
                                        .set_title("Папка для индексирования")
                                        .pick_folder()
                                {
                                    let path = storage::normalize_root_path(
                                        &folder.display().to_string(),
                                    );
                                    let already = path.is_empty()
                                        || roots
                                            .iter()
                                            .any(|r| storage::root_covers(r, &path));
                                    if !already {
                                        if !self.settings_text.trim().is_empty() {
                                            self.settings_text.push('\n');
                                        }
                                        self.settings_text.push_str(&path);
                                    } else {
                                        self.status =
                                            "Папка уже добавлена или входит в уже добавленную"
                                                .to_string();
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
                                "Обновлять индекс при простое компьютера (≥ 10 минут)",
                            );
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
                            // Прогресс индексации: проценты и счётчики файлов.
                            if self.indexing {
                                ui.label("Индексация:");
                                let (fraction, text) = match self.progress.as_ref() {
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
                            ui.horizontal(|ui| {
                                if self.indexing {
                                    ui.add(egui::Button::new("Индексация…"));
                                } else {
                                    if ui.button("Сохранить и проиндексировать").clicked()
                                    {
                                        let roots: Vec<String> = parse_roots(&self.settings_text);
                                        let mut settings = storage::load_settings(&index_dir);
                                        settings.roots = roots.clone();
                                        settings.auto_index = self.auto_index;
                                        settings.advanced_query = self.advanced_query;
                                        settings.prevent_sleep = self.prevent_sleep;
                                        settings.autostart = self.autostart;
                                        if let Err(e) =
                                            storage::save_settings(&index_dir, &settings)
                                        {
                                            self.status =
                                                format!("Не удалось сохранить настройки: {e}");
                                            return;
                                        }
                                        self.restart_watcher();
                                        if roots.is_empty() {
                                            self.status = "Папки не заданы — индексировать нечего."
                                                .to_string();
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
                                        settings.advanced_query = self.advanced_query;
                                        settings.prevent_sleep = self.prevent_sleep;
                                        settings.autostart = self.autostart;
                                        if let Err(e) =
                                            storage::save_settings(&index_dir, &settings)
                                        {
                                            self.status =
                                                format!("Не удалось сохранить настройки: {e}");
                                            return;
                                        }
                                        self.force_index();
                                    }
                                }
                                if self.indexing {
                                    if ui.button("Остановить индексацию").clicked()
                                    {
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
                });
            return;
        }

        // Окно «Индекс»: сколько документов, когда обновлён, папки и их статус.
        if self.show_info {
            let mut open = true;
            let stats = storage::stats(&storage::index_dir()).ok().flatten();
            egui::Window::new("Индекс")
                .open(&mut open)
                .resizable(true)
                .default_width(460.0)
                .show(ctx, |ui| {
                    match &stats {
                        Some(s) if s.index_present => {
                            ui.label(format!("Документов: {}", s.documents));
                            ui.label(format!("Обновлён: {}", human_age(s.saved_at_ms)));
                            ui.label(format!("Размер индекса: {} МБ", s.bytes / (1024 * 1024)));
                        }
                        _ => {
                            ui.label("Индекс не найден — укажите папки в настройках.");
                        }
                    }
                    ui.label(
                        egui::RichText::new(format!("Версия: {APP_VERSION}"))
                            .color(c_muted())
                            .size(12.0),
                    );
                    ui.separator();
                    ui.label("Папки:");
                    for (root, count) in self.folder_counts() {
                        if count == 0 {
                            ui.label(egui::RichText::new(format!("{root} — нет в индексе")).weak());
                        } else {
                            ui.label(format!("{root} — {count} документов"));
                        }
                    }
                    ui.separator();
                    if ui.button("🌐 Открыть результаты в браузере").clicked()
                    {
                        self.open_in_browser();
                    }
                    if ui.button("📁 Настройки папок").clicked() {
                        self.show_info = false;
                        self.open_settings();
                    }
                });
            if !open {
                self.show_info = false;
            }
        }

        self.draw_palette(ctx);
        #[cfg(windows)]
        if !self.glass_ready {
            self.glass_ready = apply_acrylic_blur();
        }
    }

    /// Полностью прозрачный фон окна: углы и тень панели ложатся на рабочий стол,
    /// а не на тёмную подложку eframe.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }
}
