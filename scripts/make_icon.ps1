# Generates assets/icon.png, icon64.png, icon_rgba.bin and poiskovik.ico.
# Style: dark navy rounded square, glass magnifier over documents, cyan scan line.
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

$bmp = New-Object System.Drawing.Bitmap($S, $S, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode = 'AntiAlias'
$g.PixelOffsetMode = 'HighQuality'
$g.CompositingQuality = 'HighQuality'
$g.InterpolationMode = 'HighQualityBicubic'
$g.Clear([System.Drawing.Color]::Transparent)

# --- Rounded square background -------------------------------------------------
$bx = 64; $by = 64; $bw = 896; $bh = 896; $br = 190
$square = New-RoundRectPath $bx $by $bw $bh $br
$bgRect = New-Object System.Drawing.RectangleF($bx, $by, $bw, $bh)
$bg = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    $bgRect,
    [System.Drawing.Color]::FromArgb(255, 8, 27, 51),
    [System.Drawing.Color]::FromArgb(255, 27, 24, 62),
    [System.Drawing.Drawing2D.LinearGradientMode]::Vertical)
$g.FillPath($bg, $square)
$bg.Dispose()

# Clip everything below to the square, so glows never spill outside the icon.
$g.SetClip($square)

# Soft top-left highlight.
$highlight = New-Object System.Drawing.Drawing2D.GraphicsPath
$highlight.AddEllipse(40, -220, 880, 760)
$hg = New-Object System.Drawing.Drawing2D.PathGradientBrush($highlight)
$hg.CenterColor = [System.Drawing.Color]::FromArgb(70, 90, 160, 230)
$hg.SurroundColors = @([System.Drawing.Color]::FromArgb(0, 90, 160, 230))
$g.FillPath($hg, $highlight)
$hg.Dispose(); $highlight.Dispose()

$border = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(120, 110, 150, 205), 6)
$g.DrawPath($border, $square)
$border.Dispose()

# Clip everything below to the square.
$g.SetClip($square)

# --- Magnifier -----------------------------------------------------------------
$cx = 468.0; $cy = 452.0; $lr = 236.0

# Outer glow. ---
for ($i = 26; $i -ge 1; $i -= 2) {
    $alpha = [int](3 + (26 - $i) * 0.9)
    $pen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb($alpha, 90, 200, 255), ($i * 6))
    $g.DrawEllipse($pen, ($cx - $lr - $i * 3), ($cy - $lr - $i * 3), (($lr + $i * 3) * 2), (($lr + $i * 3) * 2))
    $pen.Dispose()
}

# Lens glass.
$lensRect = New-Object System.Drawing.RectangleF(($cx - $lr), ($cy - $lr), ($lr * 2), ($lr * 2))
$lens = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    $lensRect,
    [System.Drawing.Color]::FromArgb(120, 190, 225, 255),
    [System.Drawing.Color]::FromArgb(75, 90, 140, 200),
    [System.Drawing.Drawing2D.LinearGradientMode]::ForwardDiagonal)
$g.FillEllipse($lens, $lensRect)
$lens.Dispose()

# Rim (silver-blue gradient ring).
$rimRect = New-Object System.Drawing.RectangleF(($cx - $lr), ($cy - $lr), ($lr * 2), ($lr * 2))
$rim = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    $rimRect,
    [System.Drawing.Color]::FromArgb(255, 220, 235, 255),
    [System.Drawing.Color]::FromArgb(255, 95, 125, 170),
    [System.Drawing.Drawing2D.LinearGradientMode]::ForwardDiagonal)
$rimPen = New-Object System.Drawing.Pen($rim, 34)
$g.DrawEllipse($rimPen, $lensRect)
$rimPen.Dispose(); $rim.Dispose()

$innerPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(180, 35, 55, 90), 6)
$g.DrawEllipse($innerPen, ($cx - $lr + 18), ($cy - $lr + 18), (($lr - 18) * 2), (($lr - 18) * 2))
$innerPen.Dispose()

# --- Documents inside the lens --------------------------------------------------
$docClip = New-Object System.Drawing.Drawing2D.GraphicsPath
$docClip.AddEllipse(($cx - $lr + 14), ($cy - $lr + 14), (($lr - 14) * 2), (($lr - 14) * 2))
$g.SetClip($docClip, [System.Drawing.Drawing2D.CombineMode]::Intersect)

function Draw-Doc([System.Drawing.Graphics]$g, [float]$x, [float]$y, [float]$w, [float]$h, [float]$angle, [int]$alpha) {
    $state = $g.Save()
    $g.TranslateTransform(($x + $w / 2), ($y + $h / 2))
    $g.RotateTransform($angle)
    $g.TranslateTransform(-($x + $w / 2), -($y + $h / 2))
    $body = New-Object System.Drawing.Drawing2D.GraphicsPath
    $fold = 46
    $body.AddLine($x, $y, ($x + $w - $fold), $y)
    $body.AddLine(($x + $w - $fold), $y, ($x + $w), ($y + $fold))
    $body.AddLine(($x + $w), ($y + $fold), ($x + $w), ($y + $h))
    $body.AddLine(($x + $w), ($y + $h), $x, ($y + $h))
    $body.CloseFigure()
    $fill = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb($alpha, 238, 247, 255))
    $g.FillPath($fill, $body)
    $fill.Dispose()
    $edge = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(150, 255, 255, 255), 3)
    $g.DrawPath($edge, $body)
    $edge.Dispose()
    $body.Dispose()
    $line = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(170, 60, 110, 170), 8)
    $ly = $y + 96
    while ($ly -lt ($y + $h - 38)) {
        $g.DrawLine($line, ($x + 42), $ly, ($x + $w - 52), $ly)
        $ly += 34
    }
    $line.Dispose()
    $g.Restore($state)
}

Draw-Doc $g 352 330 214 262 -14 150
Draw-Doc $g 420 296 224 286 7 210
Draw-Doc $g 486 338 206 258 18 165
$g.ResetClip()
$g.SetClip($square)

# --- Scan line -------------------------------------------------------------------
$scanGlow = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(60, 120, 230, 255), 30)
$g.DrawLine($scanGlow, 236, 470, 706, 448)
$scanGlow.Dispose()
$scan = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(235, 170, 240, 255), 7)
$g.DrawLine($scan, 236, 470, 706, 448)
$scan.Dispose()

# --- Handle -----------------------------------------------------------------------
$state = $g.Save()
$g.TranslateTransform(648, 650)
$g.RotateTransform(45)
$handleRect = New-RoundRectPath -46 0 92 330 42
$handleBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    (New-Object System.Drawing.RectangleF(-46, 0, 92, 330)),
    [System.Drawing.Color]::FromArgb(255, 58, 68, 88),
    [System.Drawing.Color]::FromArgb(255, 18, 22, 34),
    [System.Drawing.Drawing2D.LinearGradientMode]::Horizontal)
$g.FillPath($handleBrush, $handleRect)
$handleBrush.Dispose()
$handlePen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(160, 150, 175, 210), 3)
$g.DrawPath($handlePen, $handleRect)
$handlePen.Dispose()
$handleRect.Dispose()
# Collar at the lens end.
$collarRect = New-RoundRectPath -60 6 120 52 18
$collarBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    (New-Object System.Drawing.RectangleF(-60, 6, 120, 52)),
    [System.Drawing.Color]::FromArgb(255, 210, 225, 245),
    [System.Drawing.Color]::FromArgb(255, 90, 110, 140),
    [System.Drawing.Drawing2D.LinearGradientMode]::Vertical)
$g.FillPath($collarBrush, $collarRect)
$collarBrush.Dispose()
$collarRect.Dispose()
$g.Restore($state)

# Specular highlights and sparkles.
$shinePen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(150, 255, 255, 255), 9)
$g.DrawArc($shinePen, ($cx - $lr + 44), ($cy - $lr + 44), (($lr - 44) * 2), (($lr - 44) * 2), 200, 62)
$shinePen.Dispose()
foreach ($sp in @(@(322, 300, 12), @(372, 618, 9), @(620, 336, 8), @(680, 380, 6), @(300, 430, 5))) {
    $spark = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(210, 230, 250, 255))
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
