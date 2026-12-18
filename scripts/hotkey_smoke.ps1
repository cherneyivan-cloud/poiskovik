# Живая проверка глобального хоткея (Windows): Ctrl-Ctrl.
# Запуск: powershell -NoProfile -ExecutionPolicy Bypass -File scripts\hotkey_smoke.ps1
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class GdHotkeys {
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(IntPtr cls, string title);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern void keybd_event(byte bVk, byte bScan, uint dwFlags, UIntPtr dwExtraInfo);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
    public static void Tap(byte vk) { keybd_event(vk, 0, 0, UIntPtr.Zero); keybd_event(vk, 0, 2, UIntPtr.Zero); }
    public static void Down(byte vk) { keybd_event(vk, 0, 0, UIntPtr.Zero); }
    public static void Up(byte vk) { keybd_event(vk, 0, 2, UIntPtr.Zero); }
    public static void ForceForeground(IntPtr h) {
        uint pid; uint fg = GetWindowThreadProcessId(GetForegroundWindow(), out pid);
        uint me = GetCurrentThreadId();
        AttachThreadInput(me, fg, true);
        SetForegroundWindow(h);
        AttachThreadInput(me, fg, false);
    }
}
"@

$ErrorActionPreference = 'Stop'
# Смоук-тест принудительно завершает GUI, поэтому трей-иконку не создаём.
$env:GDESKTOP_NO_TRAY = '1'
$exe = (Resolve-Path (Join-Path $PSScriptRoot '..\target\release\poiskovik.exe')).Path
$title = 'poiskovik — поиск'

function Stop-Gui {
    Get-Process poiskovik -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Seconds 1
}

function Start-Gui {
    Stop-Gui
    $p = Start-Process -FilePath $exe -PassThru
    Start-Sleep -Seconds 5
    $h = [GdHotkeys]::FindWindowW([IntPtr]::Zero, $title)
    if ($h -eq [IntPtr]::Zero) { throw 'окно poiskovik не найдено' }
    [GdHotkeys]::ForceForeground($h)
    Start-Sleep -Milliseconds 400
    return @{ Process = $p; Handle = $h }
}

try {
    # «Прогрев»: в автоматизированной сессии самый первый процесс после завершения
    # предыдущего может не получать синтетический ввод; реальные клавиши идут другим путём.
    $warm = Start-Gui
    Stop-Process -Id $warm.Process.Id -Force -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 1

    $gui = Start-Gui
    $h = $gui.Handle

    function Check($name, [scriptblock]$send) {
        $before = [GdHotkeys]::IsWindowVisible($h)
        & $send
        Start-Sleep -Seconds 2
        $after = [GdHotkeys]::IsWindowVisible($h)
        if ($before -eq $after) { throw "$name не сработал (видимость не изменилась)" }
        Write-Host "${name}: OK"
    }

    Check 'Ctrl-Ctrl' {
        [GdHotkeys]::Tap(0x11); Start-Sleep -Milliseconds 120; [GdHotkeys]::Tap(0x11)
    }

    Write-Host 'hotkeys: OK'
}
finally {
    Stop-Process -Id $gui.Process.Id -Force -ErrorAction SilentlyContinue
    if ($warm -and $warm.Process -and -not $warm.Process.HasExited) {
        Stop-Process -Id $warm.Process.Id -Force -ErrorAction SilentlyContinue
    }
}
