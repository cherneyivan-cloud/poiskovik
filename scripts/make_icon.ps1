# Generates assets/icon.png, icon64.png, icon_rgba.bin and poiskovik.ico
# from the reference artwork assets/icon-source.jpg (the approved app icon).
#
# The reference is a 1024x1024 slate-gray image with a calm navy rounded square
# centered at x=203..820, y=199..821 (soft white document, steel-blue magnifier).
# We crop that area with a small margin and mask outside the rounded square to
# transparency so the icon looks crisp in Explorer, the taskbar and the tray.
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File scripts/make_icon.ps1
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$root = Split-Path -Parent $PSScriptRoot
$assets = Join-Path $root 'assets'
$sourcePath = Join-Path $assets 'icon-source.jpg'
if (-not (Test-Path -LiteralPath $sourcePath)) {
    throw "Reference icon not found: $sourcePath"
}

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

# --- Crop the reference rounded square and mask outside to transparent --------
$src = New-Object System.Drawing.Bitmap($sourcePath)
if ($src.Width -ne 1024 -or $src.Height -ne 1024) {
    $src.Dispose()
    throw "Expected 1024x1024 icon-source.jpg"
}
$cropX = 176
$cropY = 176
$cropSize = 672
$srcRect = New-Object System.Drawing.Rectangle($cropX, $cropY, $cropSize, $cropSize)
$srcCrop = $src.Clone($srcRect, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$src.Dispose()

$base = New-Object System.Drawing.Bitmap($cropSize, $cropSize, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$g = [System.Drawing.Graphics]::FromImage($base)
$g.SmoothingMode = 'AntiAlias'
$g.PixelOffsetMode = 'HighQuality'
$g.CompositingQuality = 'HighQuality'
$g.Clear([System.Drawing.Color]::Transparent)

# Outer border of the rounded square in source coordinates: x=203..820, y=199..821.
$maskX = 203 - $cropX
$maskY = 199 - $cropY
$maskW = 617
$maskH = 622
$mask = New-RoundRectPath $maskX $maskY $maskW $maskH 145
$brush = New-Object System.Drawing.TextureBrush($srcCrop)
$g.FillPath($brush, $mask)
$brush.Dispose()
$mask.Dispose()
$g.Dispose()
$srcCrop.Dispose()

# --- Downscaled copies ------------------------------------------------------------
$icon512 = Resize-Icon $base 512
$icon512.Save((Join-Path $assets 'icon.png'), [System.Drawing.Imaging.ImageFormat]::Png)
$icon512.Dispose()

$icon64 = Resize-Icon $base 64
$icon64.Save((Join-Path $assets 'icon64.png'), [System.Drawing.Imaging.ImageFormat]::Png)
$icon64.Dispose()

# Raw RGBA (256x256) for the window/tray icon.
$icon256 = Resize-Icon $base 256
$rect = New-Object System.Drawing.Rectangle(0, 0, 256, 256)
$data = $icon256.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$bytes = New-Object byte[] ($data.Stride * 256)
[System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $bytes, 0, $bytes.Length)
$icon256.UnlockBits($data)
for ($i = 0; $i -lt $bytes.Length; $i += 4) {
    $t = $bytes[$i]; $bytes[$i] = $bytes[$i + 2]; $bytes[$i + 2] = $t
}
[System.IO.File]::WriteAllBytes((Join-Path $assets 'icon_rgba.bin'), $bytes)
$icon256.Dispose()

# ICO with PNG-compressed entries (Vista+).
$sizes = @(16, 24, 32, 48, 64, 128, 256)
$pngs = @{}
foreach ($size in $sizes) {
    $b = Resize-Icon $base $size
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
$base.Dispose()

"icon: $assets\{icon.png,icon64.png,icon_rgba.bin,poiskovik.ico} regenerated from icon-source.jpg"
