"""UI-тесты «Поисковика» через Windows-Use (без LLM).

Используется только слой автоматизации из https://github.com/Jeomon/Windows-Use:
`windows_use.agent.desktop.service.Desktop` (клики, ввод, окна, скриншоты).
Агент и модели не нужны.

Запуск:
    .venv-winuse\\Scripts\\python.exe scripts\\ui_test_winuse.py

Проверяется:
1. Окно поиска открывается и не падает после ввода 3 символов
   (регрессия: паника в сниппете закрывала процесс).
2. Поиск находит документ по содержимому.
3. «Показать в папке» (`/api/open?mode=folder`) открывает папку файла,
   а не «Документы».
"""

from __future__ import annotations

import io
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "target" / "ui-winuse"
OUT.mkdir(parents=True, exist_ok=True)

# windows-use импортирует все провайдеры; для тестов они не нужны, а mistralai
# в этой среде ставится как namespace-пакет без класса Mistral.
import types as _types  # noqa: E402

if "mistralai" not in sys.modules:
    _stub = _types.ModuleType("mistralai")
    _stub.Mistral = type("Mistral", (), {})
    sys.modules["mistralai"] = _stub

import win32api
import win32con

from windows_use.agent.desktop.service import Desktop  # noqa: E402

PORT = 0  # выбирается свободный перед запуском сервера


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]
failures: list[str] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    status = "PASS" if ok else "FAIL"
    print(f"[{status}] {name}" + (f" — {detail}" if detail else ""))
    if not ok:
        failures.append(name)


def screenshot(desktop: Desktop, name: str) -> Path:
    path = OUT / name
    path.write_bytes(desktop.get_screenshot(as_bytes=True))
    return path


def find_window(desktop: Desktop, title: str, timeout: float = 20.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        windows, _ = desktop.get_windows()
        for window in windows:
            if window.name.strip() == title:
                return window
        time.sleep(0.4)
    return None


def find_window_like(desktop: Desktop, needle: str, timeout: float = 15.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        windows, _ = desktop.get_windows()
        for window in windows:
            if needle.lower() in window.name.lower():
                return window
        time.sleep(0.4)
    return None


def prepare_corpus() -> tuple[Path, Path]:
    base = Path(tempfile.mkdtemp(prefix="winuse_ui_"))
    corpus = base / "winuse_corpus"
    corpus.mkdir()
    (corpus / "plan-doma.txt").write_text(
        "План дома, смета и пояснительная записка.", encoding="utf-8"
    )
    (corpus / "note.txt").write_text("abc abc abc тестовый документ", encoding="utf-8")
    index = base / "index"
    return corpus, index


def build_index(exe: Path, index: Path, corpus: Path) -> None:
    subprocess.run(
        [str(exe), "--index-dir", str(index), "index", str(corpus)],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=120,
    )


def wait_http(url: str, timeout: float = 15.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=2) as response:
                if response.status == 200:
                    return True
        except Exception:
            pass
        time.sleep(0.3)
    return False


def close_window(desktop: Desktop, handle: int) -> None:
    try:
        desktop.bring_window_to_top(handle)
        time.sleep(0.3)
        desktop.shortcut("alt+f4")
    except Exception:
        pass


def press_key(vk: int, ctrl: bool = False) -> None:
    """Нажатие клавиши через Win32 keybd_event (SendKeys в этой среде не держит Ctrl)."""
    if ctrl:
        win32api.keybd_event(win32con.VK_CONTROL, 0, 0, 0)
        time.sleep(0.04)
    win32api.keybd_event(vk, 0, 0, 0)
    time.sleep(0.04)
    win32api.keybd_event(vk, 0, win32con.KEYEVENTF_KEYUP, 0)
    time.sleep(0.04)
    if ctrl:
        win32api.keybd_event(win32con.VK_CONTROL, 0, win32con.KEYEVENTF_KEYUP, 0)


def set_query(desktop: Desktop, field: tuple[int, int], text: str) -> None:
    """Очищает поле (Ctrl+A, Backspace) и вводит текст через SendKeys."""
    desktop.click(field, clicks=1)
    time.sleep(0.2)
    press_key(ord("A"), ctrl=True)
    time.sleep(0.1)
    press_key(win32con.VK_BACK)
    time.sleep(0.1)
    desktop.type(field, text=text)
    time.sleep(0.2)


def main() -> int:
    override_gui = os.environ.get("POISKOVIK_GUI_EXE", "").strip()
    if override_gui:
        gui_exe = Path(override_gui)
    else:
        dist_bins = sorted((ROOT / "dist").glob("poiskovik-*/poiskovik.exe"), key=lambda p: p.stat().st_mtime)
        gui_exe = dist_bins[-1] if dist_bins else None
        if gui_exe is None or not gui_exe.exists():
            for candidate in (
                ROOT / "target" / "release" / "poiskovik.exe",
                ROOT / "target" / "debug" / "poiskovik.exe",
            ):
                if candidate.exists():
                    gui_exe = candidate
                    break
    cli_exe = Path(os.environ.get("GDESKTOP_CLI_EXE", str(ROOT / "target" / "release" / "poiskovik-cli.exe")))
    if gui_exe is None or not gui_exe.exists():
        print("Нет dist\\poiskovik-*\\poiskovik.exe — соберите пакет (scripts/package.ps1).")
        return 2
    if not cli_exe.exists():
        print("Нет target\\release\\poiskovik-cli.exe - соберите: cargo build --release --bin poiskovik-cli")
        return 2
    print(f"GUI: {gui_exe}")
    print(f"CLI: {cli_exe}")

    corpus, index = prepare_corpus()
    try:
        build_index(cli_exe, index, corpus)
        check("индекс тестового корпуса собран", (index / "meta.json").exists())

        env = os.environ.copy()
        env["GDESKTOP_INDEX_DIR"] = str(index)
        env["GDESKTOP_NO_TRAY"] = "1"
        env["GDESKTOP_ACTIVE_SECONDS"] = "0"
        env["GDESKTOP_IDLE_MINUTES"] = "0.001"

        desktop = Desktop(use_vision=False, use_accessibility=False)

        # --- 1. Окно открывается, ввод 3 символов не закрывает программу ---
        app = subprocess.Popen([str(gui_exe)], env=env)
        try:
            window = find_window(desktop, "Поисковик", timeout=25)
            check("окно «Поисковик» появилось", window is not None)
            if window is None:
                return 1
            desktop.bring_window_to_top(window.handle)
            time.sleep(0.8)
            box = window.bounding_box
            # Перетаскивание окна за свободную часть шапки (без рамки ОС),
            # причём повторное — после первого отпускания кнопки мыши.
            desktop.move((box.left + 400, box.top + 47))
            time.sleep(0.2)
            desktop.drag((box.left + 480, box.top + 85))
            time.sleep(0.6)
            moved_window = find_window(desktop, "Поисковик", timeout=5) or window
            moved_box = moved_window.bounding_box
            check(
                "окно перетаскивается за шапку",
                (moved_box.left, moved_box.top) != (box.left, box.top),
                f"{box.left},{box.top} -> {moved_box.left},{moved_box.top}",
            )
            desktop.move((moved_box.left + 60, moved_box.top + 47))
            time.sleep(0.2)
            desktop.drag((moved_box.left + 140, moved_box.top + 85))
            time.sleep(0.6)
            moved_window = find_window(desktop, "Поисковик", timeout=5) or moved_window
            again_box = moved_window.bounding_box
            check(
                "повторное перетаскивание за название работает",
                (again_box.left, again_box.top) != (moved_box.left, moved_box.top),
                f"{moved_box.left},{moved_box.top} -> {again_box.left},{again_box.top}",
            )
            box = again_box
            # Поле поиска — в верхней трети окна, под заголовком «Поиск файлов».
            field = (box.left + box.width // 2, box.top + int(box.height * 0.315))
            set_query(desktop, field, "abc")
            time.sleep(1.5)
            alive = app.poll() is None
            check("после ввода 3 символов программа жива", alive)
            screenshot(desktop, "01_after_3_chars.png")
            if not alive:
                return 1
            # Кириллица (тот самый сценарий, где падал сниппет).
            set_query(desktop, field, "план")
            time.sleep(1.5)
            check("кириллический запрос не закрывает программу", app.poll() is None)
            screenshot(desktop, "02_cyrillic_query.png")
        finally:
            if app.poll() is None:
                app.terminate()
                try:
                    app.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    app.kill()

        # --- 2. «Показать в папке» открывает папку файла, а не «Документы» ---
        port = free_port()
        server = subprocess.Popen(
            [str(gui_exe), "--serve", "--port", str(port)],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        try:
            ok = wait_http(f"http://127.0.0.1:{port}/health")
            check("веб-сервер отвечает", ok)
            if ok:
                with urllib.request.urlopen(
                    f"http://127.0.0.1:{port}/?q=" + urllib.parse.quote("план"),
                    timeout=15,
                ) as response:
                    page = response.read().decode("utf-8", "replace")
                check("поиск находит документ по содержимому", "plan-doma.txt" in page)

                target = corpus / "note.txt"
                url = (
                    f"http://127.0.0.1:{port}/api/open?mode=folder&path="
                    + urllib.parse.quote(str(target))
                )
                req = urllib.request.Request(
                    url,
                    method="POST",
                    headers={"X-Requested-With": "poiskovik-open"},
                )
                with urllib.request.urlopen(req, timeout=10) as response:
                    body = response.read().decode("utf-8", "replace")
                check("API «Показать в папке» вернул ok", body.strip() == "ok", body.strip())
                explorer = find_window_like(desktop, corpus.name, timeout=12)
                check(
                    "открылась папка файла",
                    explorer is not None,
                    explorer.name if explorer else "окно с именем папки не найдено",
                )
                if explorer is not None:
                    close_window(desktop, explorer.handle)
        finally:
            if server.poll() is None:
                server.terminate()
                try:
                    server.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    server.kill()

        screenshot(desktop, "03_final.png")
    finally:
        shutil.rmtree(corpus.parent, ignore_errors=True)

    print()
    if failures:
        print("ПРОВАЛЕНО:", ", ".join(failures))
        return 1
    print("Все проверки пройдены.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
