# Generates assets/icon.png, icon64.png, icon_rgba.bin and poiskovik.ico.
# The icon is drawn as a crisp vector-style artwork matching the in-app header
# icon (draw_app_icon in src/bin/gui.rs): restrained navy rounded plaque with a
# silver outline, soft white document with fold and text lines, classic
# steel-blue magnifier (no neon glow). It stays readable at 16-32 px in Explorer,
# Start menu, taskbar and tray.
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File scripts/make_icon.ps1
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$root = Split-Path -Parent $PSScriptRoot
$assets = Join-Path $root 'assets'
$S = 1024

function New-RoundRectPath([float]$x, [float]$y, [float]$w, [float]$h, [float]$r) {
    $p = New-Object System.Drawing.Drawing2D.GraphicsPath
    $d = $r * 2
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $p.CloseFigure()
    return $p
}

function Resize-Icon([System.Drawing.Image]$src, [int]$size) {
    $b = New-Object System.Drawing.Bitmap($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $gr = [System.Drawing.Graphics]::FromImage($b)
    $gr.InterpolationMode = 'HighQualityBicubic'
    $gr.PixelOffsetMode = 'HighQuality'
    $gr.SmoothingMode = 'AntiAlias'
    $gr.CompositingQuality = 'HighQuality'
    $gr.Clear([System.Drawing.Color]::Transparent)
    $gr.DrawImage($src, 0, 0, $size, $size)
    $gr.Dispose()
    return $b
}

$white = [System.Drawing.Color]::FromArgb(255, 248, 250, 252)
$steelLight = [System.Drawing.Color]::FromArgb(255, 203, 213, 225)
$steelMid = [System.Drawing.Color]::FromArgb(255, 182, 196, 214)
$steelRing = [System.Drawing.Color]::FromArgb(255, 148, 163, 184)
$steelBlue = [System.Drawing.Color]::FromArgb(255, 74, 111, 165)
$navy = [System.Drawing.Color]::FromArgb(255, 32, 56, 90)
$navyDark = [System.Drawing.Color]::FromArgb(255, 30, 41, 59)
$navyMid = [System.Drawing.Color]::FromArgb(255, 71, 93, 124)
$fold = [System.Drawing.Color]::FromArgb(255, 226, 232, 240)

$bmp = New-Object System.Drawing.Bitmap($S, $S, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode = 'AntiAlias'
$g.PixelOffsetMode = 'HighQuality'
$g.CompositingQuality = 'HighQuality'
$g.InterpolationMode = 'HighQualityBicubic'
$g.Clear([System.Drawing.Color]::Transparent)

# --- Plaque + silver outline ---------------------------------------------------
$plaque = New-RoundRectPath 0 0 1024 1024 225
$plaqueBrush = New-Object System.Drawing.SolidBrush($navy)
$g.FillPath($plaqueBrush, $plaque)
$plaqueBrush.Dispose()

$borderPath = New-RoundRectPath 30 30 964 964 195
$borderPen = New-Object System.Drawing.Pen($steelLight, 52)
$borderPen.LineJoin = 'Round'
$g.DrawPath($borderPen, $borderPath)
$borderPen.Dispose()
$borderPath.Dispose()

# --- Soft white document with folded corner -----------------------------------
$sheet = New-Object System.Drawing.Drawing2D.GraphicsPath
$sheet.AddLine(236, 174, 461, 174)
$sheet.AddLine(461, 174, 625, 338)
$sheet.AddLine(625, 338, 625, 850)
$sheet.AddLine(625, 850, 236, 850)
$sheet.CloseFigure()
$sheetBrush = New-Object System.Drawing.SolidBrush($white)
$g.FillPath($sheetBrush, $sheet)
$sheetBrush.Dispose()
$sheetPen = New-Object System.Drawing.Pen($steelLight, 33)
$sheetPen.LineJoin = 'Round'
$g.DrawPath($sheetPen, $sheet)
$sheetPen.Dispose()
$sheet.Dispose()

$foldPath = New-Object System.Drawing.Drawing2D.GraphicsPath
$foldPath.AddLine(461, 174, 625, 338)
$foldPath.AddLine(625, 338, 461, 338)
$foldPath.CloseFigure()
$foldBrush = New-Object System.Drawing.SolidBrush($fold)
$g.FillPath($foldBrush, $foldPath)
$foldBrush.Dispose()
$foldPen = New-Object System.Drawing.Pen($steelLight, 29)
$foldPen.LineJoin = 'Round'
$g.DrawPath($foldPen, $foldPath)
$foldPen.Dispose()
$foldPath.Dispose()

# --- Text lines -----------------------------------------------------------------
$linePen = New-Object System.Drawing.Pen($steelMid, 56)
$linePen.StartCap = 'Round'
$linePen.EndCap = 'Round'
$g.DrawLine($linePen, 297, 399, 440, 399)
$g.DrawLine($linePen, 297, 512, 410, 512)
$g.DrawLine($linePen, 297, 625, 440, 625)
$linePen.Dispose()

# --- Magnifier handle -----------------------------------------------------------
$cx = 625.0; $cy = 563.0; $r = 205.0
$startX = $cx + $r * 0.7071 * 0.72
$startY = $cy + $r * 0.7071 * 0.72
$endX = $cx + 302.0
$endY = $cy + 302.0
$handleEdge = New-Object System.Drawing.Pen($navyDark, 154)
$handleEdge.StartCap = 'Round'
$handleEdge.EndCap = 'Round'
$g.DrawLine($handleEdge, [float]$startX, [float]$startY, [float]$endX, [float]$endY)
$handleEdge.Dispose()
$handleInk = New-Object System.Drawing.Pen($navyMid, 97)
$handleInk.StartCap = 'Round'
$handleInk.EndCap = 'Round'
$g.DrawLine($handleInk, [float]$startX, [float]$startY, [float]$endX, [float]$endY)
$handleInk.Dispose()

# --- Steel-blue lens, silver rim and highlight ---------------------------------
$glassBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(130, 74, 127, 183))
$g.FillEllipse($glassBrush, [float]($cx - $r), [float]($cy - $r), [float]($r * 2), [float]($r * 2))
$glassBrush.Dispose()

$rimPen = New-Object System.Drawing.Pen($steelRing, 108)
$g.DrawEllipse($rimPen, [float]($cx - $r), [float]($cy - $r), [float]($r * 2), [float]($r * 2))
$rimPen.Dispose()

$arcPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(235, 226, 232, 240), 39)
$arcPen.StartCap = 'Round'
$arcPen.EndCap = 'Round'
$g.DrawArc($arcPen, [float]($cx - $r), [float]($cy - $r), [float]($r * 2), [float]($r * 2), 200, 63)
$arcPen.Dispose()

$g.Dispose()

# --- Downscaled copies ------------------------------------------------------------
$icon512 = Resize-Icon $bmp 512
$icon512.Save((Join-Path $assets 'icon.png'), [System.Drawing.Imaging.ImageFormat]::Png)
$icon512.Dispose()

$icon64 = Resize-Icon $bmp 64
$icon64.Save((Join-Path $assets 'icon64.png'), [System.Drawing.Imaging.ImageFormat]::Png)
$icon64.Dispose()

# Raw RGBA (256x256) for the window/tray icon (copy RGBA from 32bppArgb).
$icon256 = Resize-Icon $bmp 256
$rect = New-Object System.Drawing.Rectangle(0, 0, 256, 256)
$data = $icon256.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$raw = New-Object byte[] ($data.Stride * 256)
[System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $raw, 0, $raw.Length)
$icon256.UnlockBits($data)
$bytes = New-Object byte[] (256 * 256 * 4)
for ($y = 0; $y -lt 256; $y++) {
    for ($x = 0; $x -lt 256; $x++) {
        $si = $y * $data.Stride + $x * 4
        $di = ($y * 256 + $x) * 4
        $bytes[$di] = $raw[$si + 2]
        $bytes[$di + 1] = $raw[$si + 1]
        $bytes[$di + 2] = $raw[$si]
        $bytes[$di + 3] = $raw[$si + 3]
    }
}
[System.IO.File]::WriteAllBytes((Join-Path $assets 'icon_rgba.bin'), $bytes)
$icon256.Dispose()

# ICO with PNG-compressed entries (Vista+).
$sizes = @(16, 24, 32, 48, 64, 128, 256)
$pngs = @{}
foreach ($size in $sizes) {
    $b = Resize-Icon $bmp $size
    $ms = New-Object System.IO.MemoryStream
    $b.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $pngs[$size] = $ms.ToArray()
    $ms.Dispose(); $b.Dispose()
}
$ms = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter($ms)
$bw.Write([UInt16]0); $bw.Write([UInt16]1); $bw.Write([UInt16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
foreach ($size in $sizes) {
    $dim = if ($size -ge 256) { 0 } else { $size }
    $bw.Write([byte]$dim); $bw.Write([byte]$dim)
    $bw.Write([byte]0); $bw.Write([byte]0)
    $bw.Write([UInt16]1); $bw.Write([UInt16]32)
    $bw.Write([UInt32]$pngs[$size].Length)
    $bw.Write([UInt32]$offset)
    $offset += $pngs[$size].Length
}
foreach ($size in $sizes) { $bw.Write($pngs[$size]) }
$bw.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $assets 'poiskovik.ico'), $ms.ToArray())
$bw.Dispose(); $ms.Dispose()
$bmp.Dispose()

"icon: $assets\{icon.png,icon64.png,icon_rgba.bin,poiskovik.ico} regenerated (vector)"
