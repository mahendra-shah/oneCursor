# Makes every Windows icon from assets/AppIcon-1024.png: the exe's .ico and the
# Store package's tiles. Run it again only when the icon changes (the results are
# committed). The Mac icon has a margin and a shadow around its tile; Windows
# icons fill their square, so that margin is cut off.
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
$root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$out = Join-Path $PSScriptRoot "assets"
New-Item -ItemType Directory -Force $out | Out-Null
$src = New-Object System.Drawing.Bitmap (Join-Path $root "assets\AppIcon-1024.png")
$tile = New-Object System.Drawing.Rectangle 100, 100, 824, 824

function New-Icon([int]$w, [int]$h, [double]$size) {
    $b = New-Object System.Drawing.Bitmap $w, $h, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($b)
    $g.InterpolationMode = "HighQualityBicubic"; $g.PixelOffsetMode = "HighQuality"; $g.SmoothingMode = "HighQuality"
    $s = [Math]::Round([Math]::Min($w, $h) * $size)
    $r = New-Object System.Drawing.Rectangle ([int](($w - $s) / 2)), ([int](($h - $s) / 2)), $s, $s
    $a = New-Object System.Drawing.Imaging.ImageAttributes
    $a.SetWrapMode("TileFlipXY")
    # Halve step by step first: one big reduction loses thin lines.
    $cur = $script:src; $area = $script:tile
    while ($area.Width -gt $s * 2) {
        $n = [int]($area.Width / 2)
        $half = New-Object System.Drawing.Bitmap $n, $n, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $hg = [System.Drawing.Graphics]::FromImage($half)
        $hg.InterpolationMode = "HighQualityBilinear"; $hg.PixelOffsetMode = "HighQuality"
        $hg.DrawImage($cur, (New-Object System.Drawing.Rectangle 0, 0, $n, $n), $area.X, $area.Y, $area.Width, $area.Height, "Pixel", $a)
        $hg.Dispose(); $cur = $half; $area = New-Object System.Drawing.Rectangle 0, 0, $n, $n
    }
    $g.DrawImage($cur, $r, $area.X, $area.Y, $area.Width, $area.Height, "Pixel", $a)
    $g.Dispose()
    return $b
}
function Save-Icon($name, $w, $h, $size) { $b = New-Icon $w $h $size; $b.Save((Join-Path $out "$name.png"), "Png"); $b.Dispose() }

foreach ($s in 100, 125, 150, 200, 400) {
    $k = $s / 100
    Save-Icon "Square44x44Logo.scale-$s" ([Math]::Round(44 * $k)) ([Math]::Round(44 * $k)) 1.0
    Save-Icon "Square71x71Logo.scale-$s" ([Math]::Round(71 * $k)) ([Math]::Round(71 * $k)) 0.7
    Save-Icon "Square150x150Logo.scale-$s" ([Math]::Round(150 * $k)) ([Math]::Round(150 * $k)) 0.6
    Save-Icon "Wide310x150Logo.scale-$s" ([Math]::Round(310 * $k)) ([Math]::Round(150 * $k)) 0.6
    Save-Icon "Square310x310Logo.scale-$s" ([Math]::Round(310 * $k)) ([Math]::Round(310 * $k)) 0.6
    Save-Icon "StoreLogo.scale-$s" ([Math]::Round(50 * $k)) ([Math]::Round(50 * $k)) 1.0
}
foreach ($t in 16, 20, 24, 30, 32, 36, 40, 44, 48, 60, 64, 72, 80, 96, 256) {
    Save-Icon "Square44x44Logo.targetsize-$t" $t $t 1.0
    Save-Icon "Square44x44Logo.targetsize-${t}_altform-unplated" $t $t 1.0
    Save-Icon "Square44x44Logo.targetsize-${t}_altform-lightunplated" $t $t 1.0
}

# The exe's icon: PNG-compressed entries (Windows Vista and later).
$sizes = 16, 20, 24, 32, 40, 48, 64, 128, 256
$pngs = foreach ($s in $sizes) { $b = New-Icon $s $s 1.0; $m = New-Object IO.MemoryStream; $b.Save($m, "Png"); $b.Dispose(); , $m.ToArray() }
$ico = New-Object IO.MemoryStream
$w = New-Object IO.BinaryWriter $ico
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
$at = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $d = [byte]($sizes[$i] % 256)
    $w.Write($d); $w.Write($d); $w.Write([byte]0); $w.Write([byte]0); $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$pngs[$i].Length); $w.Write([uint32]$at); $at += $pngs[$i].Length
}
foreach ($p in $pngs) { $w.Write($p) }
[IO.File]::WriteAllBytes((Join-Path $PSScriptRoot "oneCursor.ico"), $ico.ToArray())
# Store listing images (uploaded by hand in Partner Center).
$listing = Join-Path $PSScriptRoot "listing"
New-Item -ItemType Directory -Force $listing | Out-Null
$b = New-Icon 300 300 1.0; $b.Save((Join-Path $listing "store-logo-300x300.png"), "Png"); $b.Dispose()
Write-Host "made $((Get-ChildItem $out).Count) tiles, oneCursor.ico and the listing logo"
