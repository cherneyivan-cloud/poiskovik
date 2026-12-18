"""Быстрая проверка попадания по кнопкам настроек (Windows-Use, без LLM)."""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import time
import types
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "target" / "ui-winuse"
OUT.mkdir(parents=True, exist_ok=True)

if "mistralai" not in sys.modules:
    stub = types.ModuleType("mistralai")
    stub.Mistral = type("Mistral", (), {})
    sys.modules["mistralai"] = stub

from windows_use.agent.desktop.service import Desktop  # noqa: E402


def wait_window(desktop: Desktop, title: str, pid: int, timeout: float = 20.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        windows, _ = desktop.get_windows()
        for window in windows:
            if window.name.strip() == title and window.process_id == pid:
                return window
        time.sleep(0.4)
    # Диагностика: что вообще видно.
    windows, _ = desktop.get_windows()
    for window in windows:
        print(f"  окно: {window.name!r} pid={window.process_id}")
    for window in windows:
        if window.name.strip() == title:
            return window
    return None


def shot(desktop: Desktop, name: str) -> None:
    (OUT / name).write_bytes(desktop.get_screenshot(as_bytes=True))


def main() -> int:
    gui = sorted((ROOT / "dist").glob("poiskovik-*/poiskovik.exe"))[-1]
    cli = ROOT / "target" / "release" / "poiskovik-cli.exe"
    base = Path(tempfile.mkdtemp(prefix="winuse_probe_"))
    corpus = base / "probe_corpus"
    corpus.mkdir()
    (corpus / "plan-doma.txt").write_text("План дома и смета.", encoding="utf-8")
    index = base / "index"
    subprocess.run(
        [str(cli), "--index-dir", str(index), "index", str(corpus)],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=120,
    )
    env = os.environ.copy()
    env["GDESKTOP_INDEX_DIR"] = str(index)
    env["GDESKTOP_NO_TRAY"] = "1"
    env["GDESKTOP_ACTIVE_SECONDS"] = "0"
    env["GDESKTOP_IDLE_MINUTES"] = "0.001"

    desktop = Desktop(use_vision=False, use_accessibility=False)
    app = subprocess.Popen([str(gui)], env=env)
    try:
        window = wait_window(desktop, "Поисковик", app.pid)
        if window is None:
            print("окно не найдено")
            return 1
        desktop.bring_window_to_top(window.handle)
        time.sleep(1.0)
        box = window.bounding_box
        print(f"окно: {box.left},{box.top} {box.width}x{box.height}")
        # Первый клик только активирует окно (Windows не отдаёт его приложению).
        desktop.click((box.left + box.width // 2, box.top + box.height // 2), clicks=1)
        time.sleep(0.6)

        # «Настройки» в шапке палитры.
        settings = (box.right - 150, box.top + 24)
        desktop.click(settings, clicks=1)
        time.sleep(1.0)
        shot(desktop, "10_settings.png")

        # «Назад» на странице настроек.
        back = (box.left + 55, box.top + 31)
        desktop.click(back, clicks=1)
        time.sleep(1.0)
        shot(desktop, "11_after_back.png")

        # Снова настройки и чекбокс «Расширенный запрос».
        desktop.click(settings, clicks=1)
        time.sleep(1.0)
        checkbox = (box.left + 70, box.top + 205)
        desktop.click(checkbox, clicks=1)
        time.sleep(0.8)
        shot(desktop, "12_checkbox_after_click.png")
        print("скриншоты: target/ui-winuse/10..12")
        return 0
    finally:
        if app.poll() is None:
            app.terminate()

        try:
            app.wait(timeout=10)
        except subprocess.TimeoutExpired:
            app.kill()


if __name__ == "__main__":
    raise SystemExit(main())
