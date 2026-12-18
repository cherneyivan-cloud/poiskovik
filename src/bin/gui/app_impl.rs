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

        if !self.centered {
            self.center_window(ctx);
            self.centered = true;
        }
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if self.was_focused && !focused && !self.show_settings && !self.show_info {
            self.hide_window(ctx);
        }
        self.was_focused = focused;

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
        // Без постоянного фонового таймера: просыпаемся раз в 30 с только если
        // реально ждём простоя для автоиндексации/отложенного задания.
        if !self.indexing && (self.auto_index || self.pending_roots.is_some()) {
            ctx.request_repaint_after(std::time::Duration::from_secs(30));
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
