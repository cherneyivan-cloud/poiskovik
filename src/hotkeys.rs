//! Распознавание глобальных хоткеев: двойное нажатие Ctrl.
//!
//! Нажатия обрабатываются хуком (`src/bin/gui.rs`: `WH_KEYBOARD_LL` на Windows,
//! `rdev` на Linux/macOS). Alt+Space и двойной пробел удалены по требованию:
//! они конфликтуют с обычным вводом и системным меню окна.

use std::time::{Duration, Instant};

/// Клавиша, которую отслеживает детектор.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Ctrl,
}

/// Пауза между нажатиями по умолчанию.
pub const DEFAULT_WINDOW: Duration = Duration::from_millis(400);

/// Детектор двойного Ctrl: `key_down_at` возвращает `true`, когда сработал хоткей.
#[derive(Debug)]
pub struct Detector {
    last_ctrl: Option<Instant>,
    ctrl_down: bool,
    window: Duration,
}

impl Default for Detector {
    fn default() -> Self {
        Self::new()
    }
}

impl Detector {
    /// Детектор с окном по умолчанию (400 мс).
    pub fn new() -> Self {
        Self::with_window(DEFAULT_WINDOW)
    }

    /// Детектор с настраиваемым окном.
    pub fn with_window(window: Duration) -> Self {
        Self {
            last_ctrl: None,
            ctrl_down: false,
            window,
        }
    }

    /// Нажатие клавиши; `true` — сработал хоткей.
    pub fn key_down(&mut self, key: Key) -> bool {
        self.key_down_at(key, Instant::now())
    }

    /// Нажатие с явным временем (для тестов).
    pub fn key_down_at(&mut self, key: Key, now: Instant) -> bool {
        match key {
            Key::Ctrl => {
                if self.ctrl_down {
                    return false;
                }
                self.ctrl_down = true;
                if self.within_window(self.last_ctrl, now) {
                    self.last_ctrl = None;
                    true
                } else {
                    self.last_ctrl = Some(now);
                    false
                }
            }
        }
    }

    /// Отпускание клавиши.
    pub fn key_up(&mut self, key: Key) {
        match key {
            Key::Ctrl => self.ctrl_down = false,
        }
    }

    /// Сбросить незавершённую пару: между двумя Ctrl нажали что-то ещё
    /// (например, Ctrl+C, Ctrl+V) — это не двойной Ctrl, а обычный шорткат.
    pub fn reset(&mut self) {
        self.last_ctrl = None;
    }

    fn within_window(&self, last: Option<Instant>, now: Instant) -> bool {
        last.is_some_and(|t| now.saturating_duration_since(t) <= self.window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn det() -> Detector {
        Detector::with_window(Duration::from_millis(400))
    }

    #[test]
    fn ctrl_ctrl_fires_and_single_ctrl_does_not() {
        let mut d = det();
        let t0 = Instant::now();
        assert!(!d.key_down_at(Key::Ctrl, t0));
        d.key_up(Key::Ctrl);
        assert!(d.key_down_at(Key::Ctrl, t0 + Duration::from_millis(150)));
    }

    #[test]
    fn autorepeat_does_not_fire() {
        let mut d = det();
        let t0 = Instant::now();
        assert!(!d.key_down_at(Key::Ctrl, t0));
        // Автоповтор без key_up не считается вторым нажатием.
        assert!(!d.key_down_at(Key::Ctrl, t0 + Duration::from_millis(40)));
        assert!(!d.key_down_at(Key::Ctrl, t0 + Duration::from_millis(80)));
    }

    #[test]
    fn shortcut_between_ctrl_presses_cancels_hotkey() {
        let mut d = det();
        let t0 = Instant::now();
        assert!(!d.key_down_at(Key::Ctrl, t0));
        d.key_up(Key::Ctrl);
        // Между Ctrl нажали другую клавишу (Ctrl+C) — пара сброшена.
        d.reset();
        assert!(!d.key_down_at(Key::Ctrl, t0 + Duration::from_millis(120)));
        d.key_up(Key::Ctrl);
        d.reset();
        // И следующая пара тоже не срабатывает без сброса окна? Сбрасываем — не
        // должно быть ложного двойного Ctrl при Ctrl+C, Ctrl+V.
        assert!(!d.key_down_at(Key::Ctrl, t0 + Duration::from_millis(240)));
    }

    #[test]
    fn slow_second_ctrl_does_not_fire() {
        let mut d = det();
        let t0 = Instant::now();
        assert!(!d.key_down_at(Key::Ctrl, t0));
        d.key_up(Key::Ctrl);
        assert!(!d.key_down_at(Key::Ctrl, t0 + Duration::from_millis(900)));
    }

    #[test]
    fn state_resets_after_fire() {
        let mut d = det();
        let t0 = Instant::now();
        assert!(!d.key_down_at(Key::Ctrl, t0));
        d.key_up(Key::Ctrl);
        assert!(d.key_down_at(Key::Ctrl, t0 + Duration::from_millis(100)));
        d.key_up(Key::Ctrl);
        // Следующее одиночное нажатие начинает новую пару.
        assert!(!d.key_down_at(Key::Ctrl, t0 + Duration::from_millis(150)));
    }
}
