//! Реализация `eframe::App`: обработка событий и отрисовка окна.

use super::*;

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_pending_update(ctx);
        self.check_wake_resume(ctx);
        self.handle_hotkeys(ctx);
        self.sync_notice(ctx);
        // Окно показано хоткеем Ctrl-Ctrl из скрытого состояния: фокусируем поле поиска.
        #[cfg(windows)]
        if blocking_hook::take_focus_request() {
            self.show_settings = false;
            self.show_info = false;
            self.focus_query = true;
            self.os_focus_pending = true;
            ctx.request_repaint();
        }
        // Фокус OS-окна запрашиваем однократно (раньше повторная отправка
        // ViewportCommand::Focus каждый кадр крутила скрытое окно на 100% CPU).
        if std::mem::take(&mut self.os_focus_pending) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        // Esc закрывает сначала открытое меню/подтверждение/всплывающий список,
        // и только затем скрывает окно (как в оригинальном GDS).
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.row_menu.is_some() || self.confirm_purge.is_some() || self.folder_menu.is_some()
            {
                self.row_menu = None;
                self.confirm_purge = None;
                self.folder_menu = None;
                ctx.request_repaint();
                return;
            }
            if ctx.memory(|m| m.any_popup_open()) {
                ctx.memory_mut(|m| m.close_popup());
                ctx.request_repaint();
                return;
            }
            self.close_window(ctx);
            return;
        }

        if !self.centered {
            self.center_window(ctx);
            self.centered = true;
        }
        #[cfg(windows)]
        let window_visible = blocking_hook::is_os_window_visible();
        #[cfg(not(windows))]
        let window_visible = self.visible;

        // Живой прогресс индексации: перерисовываем только видимое окно;
        // скрытое окно не тратит CPU и не крутит 5 кадров/с в фоне.
        if self.indexing {
            if window_visible {
                self.refresh_status();
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
            } else if self.pause_on_active {
                ctx.request_repaint_after(std::time::Duration::from_secs(2));
            }
            // В режиме «пауза при работе» проверяем простой чаще; в фоновом
            // режиме достаточно редкой проверки, чтобы не будить скрытое окно.
            let check_every = if self.pause_on_active {
                std::time::Duration::from_secs(2)
            } else {
                std::time::Duration::from_secs(30)
            };
            if self.idle_checked.is_none_or(|t| t.elapsed() >= check_every) {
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
        // Без постоянного фонового таймера: просыпаемся раз в 30 с только если
        // реально ждём простоя для автоиндексации/отложенного задания.
        if !self.indexing && (self.auto_index || self.pending_roots.is_some()) {
            ctx.request_repaint_after(std::time::Duration::from_secs(30));
        }

        // Скрытое окно не рисуем (экономим CPU); состояние обновят события
        // Job::Indexed/Job::IndexUpdated/wake_ui при показе из трея.
        if !window_visible {
            return;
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

        // Панель настроек: системные параметры, папки и сведения об индексе.
        if self.show_settings {
            self.draw_settings_panel(ctx);
            return;
        }

        // Панель «Индекс» с главного экрана — в стиле основного приложения.
        if self.show_info {
            self.draw_index_info_panel(ctx);
            return;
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
