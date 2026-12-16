# Generates assets/icon.png, icon64.png, icon_rgba.bin and poiskovik.ico.
# Style (0.2.26): dark navy rounded square with a bright light-cyan outline/glow,
# a bright silver-white document and a vivid turquoise-cyan magnifier over it.
# Designed to stay legible on dark taskbars, dark panels and at small sizes.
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

function New-CapsulePath([float]$x, [float]$y, [float]$w, [float]$h) {
    $r = $h / 2
    $p = New-Object System.Drawing.Drawing2D.GraphicsPath
    $p.AddArc($x, $y, $h, $h, 90, 180)
    $p.AddArc(($x + $w - $h), $y, $h, $h, 270, 180)
    $p.CloseFigure()
    return $p
}

$bmp = New-Object System.Drawing.Bitmap($S, $S, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode = 'AntiAlias'
$g.PixelOffsetMode = 'HighQuality'
$g.CompositingQuality = 'HighQuality'
$g.InterpolationMode = 'HighQualityBicubic'
$g.Clear([System.Drawing.Color]::Transparent)

# --- Rounded square background -------------------------------------------------
$bx = 56.0; $by = 56.0; $bw = 912.0; $bh = 912.0; $br = 208.0
$square = New-RoundRectPath $bx $by $bw $bh $br

# Subtle outer halo: separates the dark icon from a dark taskbar / panel.
for ($i = 12; $i -ge 1; $i--) {
    $w = $i * 5.0
    $a = [int](8 + (13 - $i) * 4)
    $halo = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb($a, 90, 220, 255), $w)
    $halo.LineJoin = 'Round'
    $g.DrawPath($halo, $square)
    $halo.Dispose()
}

# Main navy gradient body.
$bgRect = New-Object System.Drawing.RectangleF($bx, $by, $bw, $bh)
$bg = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    $bgRect,
    [System.Drawing.Color]::FromArgb(255, 17, 52, 108),
    [System.Drawing.Color]::FromArgb(255, 7, 21, 48),
    70.0)
$g.FillPath($bg, $square)
$bg.Dispose()

# Soft blue top-left illumination.
$hlPath = New-Object System.Drawing.Drawing2D.GraphicsPath
$hlPath.AddEllipse(80.0, -180.0, 900.0, 720.0)
$hl = New-Object System.Drawing.Drawing2D.PathGradientBrush($hlPath)
$hl.CenterColor = [System.Drawing.Color]::FromArgb(95, 64, 155, 255)
$hl.SurroundColors = @([System.Drawing.Color]::FromArgb(0, 64, 155, 255))
$g.FillPath($hl, $hlPath)
$hl.Dispose(); $hlPath.Dispose()

# Lower-right cyan counter-light.
$hl2Path = New-Object System.Drawing.Drawing2D.GraphicsPath
$hl2Path.AddEllipse(220.0, 460.0, 820.0, 700.0)
$hl2 = New-Object System.Drawing.Drawing2D.PathGradientBrush($hl2Path)
$hl2.CenterColor = [System.Drawing.Color]::FromArgb(55, 20, 190, 255)
$hl2.SurroundColors = @([System.Drawing.Color]::FromArgb(0, 20, 190, 255))
$g.FillPath($hl2, $hl2Path)
$hl2.Dispose(); $hl2Path.Dispose()

# Bright light-cyan outer border (keeps the edge visible on dark backgrounds).
$borderRect = New-Object System.Drawing.RectangleF($bx, $by, $bw, $bh)
$borderBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    $borderRect,
    [System.Drawing.Color]::FromArgb(255, 205, 250, 255),
    [System.Drawing.Color]::FromArgb(255, 44, 190, 255),
    45.0)
$borderPen = New-Object System.Drawing.Pen($borderBrush, 18.0)
$borderPen.LineJoin = 'Round'
$g.DrawPath($borderPen, $square)
$borderPen.Dispose(); $borderBrush.Dispose()

# Inner light contour and glow.
$g.SetClip($square)
$inner = New-RoundRectPath 78.0 78.0 868.0 868.0 190.0
$innerGlow = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(55, 150, 235, 255), 26.0)
$g.DrawPath($innerGlow, $inner)
$innerGlow.Dispose()
$innerPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(120, 180, 242, 255), 4.0)
$g.DrawPath($innerPen, $inner)
$innerPen.Dispose(); $inner.Dispose()

# --- Document ------------------------------------------------------------------
$dx = 326.0; $dy = 282.0; $dw = 330.0; $dh = 468.0; $fold = 92.0; $dr = 20.0

$doc = New-Object System.Drawing.Drawing2D.GraphicsPath
$doc.AddArc($dx, $dy, $dr * 2, $dr * 2, 180, 90)
$doc.AddLine($dx + $dr, $dy, $dx + $dw - $fold, $dy)
$doc.AddLine($dx + $dw - $fold, $dy, $dx + $dw, $dy + $fold)
$doc.AddLine($dx + $dw, $dy + $fold, $dx + $dw, $dy + $dh - $dr)
$doc.AddArc($dx + $dw - $dr * 2, $dy + $dh - $dr * 2, $dr * 2, $dr * 2, 0, 90)
$doc.AddLine($dx + $dw - $dr, $dy + $dh, $dx + $dr, $dy + $dh)
$doc.AddArc($dx, $dy + $dh - $dr * 2, $dr * 2, $dr * 2, 90, 90)
$doc.AddLine($dx, $dy + $dh - $dr, $dx, $dy + $dr)
$doc.CloseFigure()

# Soft glow behind the sheet.
$docGlow = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(80, 120, 220, 255), 30.0)
$docGlow.LineJoin = 'Round'
$g.DrawPath($docGlow, $doc)
$docGlow.Dispose()

$docRect = New-Object System.Drawing.RectangleF($dx, $dy, $dw, $dh)
$docBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    $docRect,
    [System.Drawing.Color]::FromArgb(255, 255, 255, 255),
    [System.Drawing.Color]::FromArgb(255, 196, 224, 250),
    70.0)
$g.FillPath($docBrush, $doc)
$docBrush.Dispose()

$docEdge = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(235, 236, 250, 255), 8.0)
$docEdge.LineJoin = 'Round'
$g.DrawPath($docEdge, $doc)
$docEdge.Dispose()

# Folded corner.
$foldPath = New-Object System.Drawing.Drawing2D.GraphicsPath
$foldPath.AddLine($dx + $dw - $fold, $dy, $dx + $dw - $fold + 4, $dy + $fold - 12)
$foldPath.AddLine($dx + $dw - $fold + 4, $dy + $fold - 12, $dx + $dw, $dy + $fold)
$foldPath.CloseFigure()
$foldBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(230, 174, 211, 246))
$g.FillPath($foldBrush, $foldPath)
$foldBrush.Dispose()
$foldPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(210, 246, 253, 255), 5.0)
$g.DrawPath($foldPen, $foldPath)
$foldPen.Dispose(); $foldPath.Dispose()

# Text lines on the sheet (bold enough to read at 32-48 px).
$lines = @(
    @(398, 390, 178),
    @(398, 452, 150),
    @(398, 514, 178),
    @(398, 576, 136),
    @(398, 638, 170)
)
foreach ($ln in $lines) {
    $lp = New-CapsulePath ([float]$ln[0]) ([float]$ln[1]) ([float]$ln[2]) 24.0
    $lb = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(205, 104, 162, 224))
    $g.FillPath($lb, $lp)
    $lb.Dispose(); $lp.Dispose()
}

# --- Magnifier -----------------------------------------------------------------
$cx = 574.0; $cy = 546.0; $r = 168.0

# Handle: vivid cyan-blue gradient, dark-blue outline, light inner highlight.
$state = $g.Save()
$attach = $cx + $r * 0.7071
$attachY = $cy + $r * 0.7071
$g.TranslateTransform([float]$attach, [float]$attachY)
$g.RotateTransform(45.0)
$handle = New-RoundRectPath -26.0 -44.0 338.0 88.0 44.0
$handleGlow = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(85, 40, 210, 255), 26.0)
$g.DrawPath($handleGlow, $handle)
$handleGlow.Dispose()
$handleRect = New-Object System.Drawing.RectangleF(-26.0, -44.0, 338.0, 88.0)
$handleBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    $handleRect,
    [System.Drawing.Color]::FromArgb(255, 224, 252, 255),
    [System.Drawing.Color]::FromArgb(255, 10, 116, 222),
    90.0)
$g.FillPath($handleBrush, $handle)
$handleBrush.Dispose()
$handleEdge = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(235, 10, 66, 142), 8.0)
$handleEdge.LineJoin = 'Round'
$g.DrawPath($handleEdge, $handle)
$handleEdge.Dispose()
$handleShine = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(180, 255, 255, 255), 8.0)
$g.DrawLine($handleShine, -8.0, -18.0, 278.0, -18.0)
$handleShine.Dispose()
$handle.Dispose()
$g.Restore($state)

# Lens glass.
$lensRect = New-Object System.Drawing.RectangleF(($cx - $r), ($cy - $r), ($r * 2), ($r * 2))
$glass = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    $lensRect,
    [System.Drawing.Color]::FromArgb(150, 232, 251, 255),
    [System.Drawing.Color]::FromArgb(110, 30, 126, 214),
    125.0)
$g.FillEllipse($glass, $lensRect)
$glass.Dispose()

# Lens outer glow.
for ($i = 16; $i -ge 1; $i--) {
    $a = [int](10 + (17 - $i) * 4)
    $p = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb($a, 60, 225, 255), ($i * 5.0))
    $g.DrawEllipse($p, ($cx - $r - $i * 1.5), ($cy - $r - $i * 1.5), (($r + $i * 1.5) * 2), (($r + $i * 1.5) * 2))
    $p.Dispose()
}

# Bright turquoise-cyan rim.
$rimPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(255, 58, 216, 255), 52.0)
$g.DrawEllipse($rimPen, $lensRect)
$rimPen.Dispose()
$rimInner = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(220, 216, 251, 255), 14.0)
$g.DrawEllipse($rimInner, ($cx - $r + 20), ($cy - $r + 20), (($r - 20) * 2), (($r - 20) * 2))
$rimInner.Dispose()
$rimOuter = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(210, 9, 88, 170), 8.0)
$g.DrawEllipse($rimOuter, ($cx - $r - 30), ($cy - $r - 30), (($r + 30) * 2), (($r + 30) * 2))
$rimOuter.Dispose()

# Specular arc on the upper-left of the lens.
$shine = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(235, 255, 255, 255), 16.0)
$shine.StartCap = 'Round'
$shine.EndCap = 'Round'
$g.DrawArc($shine, ($cx - $r + 38), ($cy - $r + 38), (($r - 38) * 2), (($r - 38) * 2), 196, 68)
$shine.Dispose()

# Small crisp sparkles.
foreach ($sp in @(@(340, 260, 10), @(760, 316, 8), @(700, 772, 7), @(250, 650, 6))) {
    $spark = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(220, 235, 251, 255))
    $g.FillEllipse($spark, ($sp[0] - $sp[2]), ($sp[1] - $sp[2]), ($sp[2] * 2), ($sp[2] * 2))
    $spark.Dispose()
}

$g.ResetClip()
$g.Dispose()

# --- Downscaled copies ------------------------------------------------------------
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

$icon512 = Resize-Icon $bmp 512
$icon512.Save((Join-Path $assets 'icon.png'), [System.Drawing.Imaging.ImageFormat]::Png)
$icon512.Dispose()

$icon64 = Resize-Icon $bmp 64
$icon64.Save((Join-Path $assets 'icon64.png'), [System.Drawing.Imaging.ImageFormat]::Png)
$icon64.Dispose()

# Raw RGBA (256x256) for the window/tray icon.
$icon256 = Resize-Icon $bmp 256
$rect = New-Object System.Drawing.Rectangle(0, 0, 256, 256)
$data = $icon256.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$bytes = New-Object byte[] ($data.Stride * 256)
[System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $bytes, 0, $bytes.Length)
$icon256.UnlockBits($data)
for ($i = 0; $i -lt $bytes.Length; $i += 4) {
    $t = $bytes[$i]; $bytes[$i] = $bytes[$i + 2]; $bytes[$i + 2] = $t
}
[System.IO.File]::WriteAllBytes((Join-Path $assets 'icon_rgba.bin'), $bytes)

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

"icon: $assets\{icon.png,icon64.png,icon_rgba.bin,poiskovik.ico} regenerated"
