# Captures the GUI window to docs/gui.png (helper for docs, not part of the build).
param(
    [string]$Corpus = "tests\corpus",
    [string]$Query = "gadmarc",
    [string]$Out = "docs\gui.png",
    # Открыть панель «Папки индексации» (для скриншота настроек).
    [switch]$Settings,
    # Тёмная тема (записывается в settings.json временного индекса).
    [switch]$Dark,
    # Движок: legacy | tantivy (экспортируется как GDESKTOP_ENGINE).
    [string]$Engine,
    # Переопределить список папок в settings.json (для скриншота длинных путей).
    [string[]]$Roots
)
$ErrorActionPreference = "Stop"
if ($Engine) { $env:GDESKTOP_ENGINE = $Engine }
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class GuiShot {
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hh, bool repaint);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
}
"@

# На масштабировании 125/150% без DPI-awareness GetWindowRect/CopyFromScreen
# возвращают логические координаты и обрезают правую/нижнюю часть окна.
[GuiShot]::SetProcessDPIAware() | Out-Null

$idx = Join-Path $env:TEMP "gd_gui_shot_idx"
if (Test-Path $idx) { [System.IO.Directory]::Delete($idx, $true) }
New-Item -ItemType Directory -Force $idx | Out-Null

& "$root\target\release\poiskovik-cli.exe" --index-dir $idx index (Join-Path $root $Corpus) | Out-Null

if ($Dark -or $Roots) {
    $settingsPath = Join-Path $idx 'settings.json'
    $obj = Get-Content -LiteralPath $settingsPath -Raw | ConvertFrom-Json
    if ($Dark) {
        $obj | Add-Member -NotePropertyName dark_theme -NotePropertyValue $true -Force
    }
    if ($Roots) {
        $obj | Add-Member -NotePropertyName roots -NotePropertyValue $Roots -Force
    }
    $json = $obj | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($settingsPath, $json, (New-Object System.Text.UTF8Encoding($false)))
}

$env:GDESKTOP_INDEX_DIR = $idx
$env:GDESKTOP_NO_TRAY = "1"
$guiArgs = @()
if ($Query) { $guiArgs += @("--query", $Query) }
if ($Settings) { $guiArgs += "--settings" }
$gui = Start-Process -FilePath "$root\target\release\poiskovik.exe" `
    -ArgumentList $guiArgs -PassThru
try {
    $hwnd = [IntPtr]::Zero
    for ($i = 0; $i -lt 60; $i++) {
        Start-Sleep -Milliseconds 500
        $p = Get-Process -Id $gui.Id -ErrorAction SilentlyContinue
        if (-not $p) { throw "GUI exited early" }
        $p.Refresh()
        if ($p.MainWindowHandle -ne [IntPtr]::Zero) { $hwnd = $p.MainWindowHandle; break }
    }
    if ($hwnd -eq [IntPtr]::Zero) { throw "GUI window not found" }
    [GuiShot]::ShowWindow($hwnd, 9) | Out-Null
    # Окно полупрозрачное (acrylic blur): снимаем композит с экрана, иначе PrintWindow
    # отдаёт прозрачные пиксели чёрным. Поднимаем окно поверх всех, не забирая фокус.
    $TOPMOST = [IntPtr](-1)
    # Логический размер окна 900x600; при масштабе экрана 125/150% физический
    # размер окна больше — SetWindowPos у DPI-aware процесса задаёт физ. пиксели.
    $dpi = if ([GuiShot]::GetDpiForWindow($hwnd) -gt 0) { [GuiShot]::GetDpiForWindow($hwnd) } else { 96 }
    $scale = $dpi / 96.0
    $winW = [int]([Math]::Round(900 * $scale))
    $winH = [int]([Math]::Round(600 * $scale))
    [GuiShot]::SetWindowPos($hwnd, $TOPMOST, 60, 60, $winW, $winH, 0x0040) | Out-Null
    Start-Sleep -Seconds 3

    $r = New-Object GuiShot+RECT
    [GuiShot]::GetWindowRect($hwnd, [ref]$r) | Out-Null
    $w = $r.Right - $r.Left
    $h = $r.Bottom - $r.Top
    $bmp = New-Object System.Drawing.Bitmap $w, $h
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($r.Left, $r.Top, 0, 0, $bmp.Size)
    $NOTOPMOST = [IntPtr](-2)
    [GuiShot]::SetWindowPos($hwnd, $NOTOPMOST, 0, 0, 0, 0, 0x0013) | Out-Null
    # Обрезаем пару пикселей края окна.
    $inset = 2
    $crop = New-Object System.Drawing.Rectangle $inset, $inset, ($w - 2 * $inset), ($h - 2 * $inset)
    $final = $bmp.Clone($crop, $bmp.PixelFormat)
    $bmp.Dispose()
    $g.Dispose()
    $target = Join-Path $root $Out
    # Документация использует кадры 900x600 независимо от масштаба экрана.
    $outBmp = New-Object System.Drawing.Bitmap 900, 600
    $outG = [System.Drawing.Graphics]::FromImage($outBmp)
    $outG.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $outG.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $outG.DrawImage($final, 0, 0, 900, 600)
    $outBmp.Save($target, [System.Drawing.Imaging.ImageFormat]::Png)
    $size = "$($outBmp.Width) x $($outBmp.Height)"
    $outG.Dispose()
    $outBmp.Dispose()
    $final.Dispose()
    "saved $target ($size)"
}
finally {
    if (Get-Process -Id $gui.Id -ErrorAction SilentlyContinue) {
        Stop-Process -Id $gui.Id -Force
    }
    Remove-Item Env:\GDESKTOP_INDEX_DIR -ErrorAction SilentlyContinue
    Remove-Item Env:\GDESKTOP_NO_TRAY -ErrorAction SilentlyContinue
    Remove-Item Env:\GDESKTOP_ENGINE -ErrorAction SilentlyContinue
}