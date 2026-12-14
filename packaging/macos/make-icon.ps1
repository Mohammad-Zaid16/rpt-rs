# Draws packaging/macos/AppIcon.png, the 1024x1024 source of the app icon. build-app.sh turns it into
# AppIcon.icns on the Mac (sips + iconutil). The PNG is committed; rerun this only to change the design:
#
#   powershell -ExecutionPolicy Bypass -File packaging/macos/make-icon.ps1
#
# Windows PowerShell 5.1 (System.Drawing). Layout follows Apple's macOS icon grid: an 824 px
# rounded-square body centred on the 1024 px canvas, with a soft shadow below it.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$out = Join-Path $PSScriptRoot 'AppIcon.png'
$S = 1024
$bmp = New-Object System.Drawing.Bitmap $S, $S, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
$g.Clear([System.Drawing.Color]::Transparent)

function C([int]$a, [int]$r, [int]$gr, [int]$b) { [System.Drawing.Color]::FromArgb($a, $r, $gr, $b) }

# A superellipse (|x|^5 + |y|^5 = 1), close to the macOS continuous-corner shape.
function Get-Squircle([double]$cx, [double]$cy, [double]$half) {
    $n = 5.0
    $pts = New-Object 'System.Collections.Generic.List[System.Drawing.PointF]'
    for ($i = 0; $i -lt 720; $i++) {
        $t = 2 * [Math]::PI * $i / 720
        $c = [Math]::Cos($t); $s = [Math]::Sin($t)
        $x = [Math]::Sign($c) * [Math]::Pow([Math]::Abs($c), 2 / $n)
        $y = [Math]::Sign($s) * [Math]::Pow([Math]::Abs($s), 2 / $n)
        $pts.Add((New-Object System.Drawing.PointF ([float]($cx + $half * $x)), ([float]($cy + $half * $y))))
    }
    $p = New-Object System.Drawing.Drawing2D.GraphicsPath
    $p.AddPolygon($pts.ToArray())
    $p
}

function Get-RoundRect([double]$x, [double]$y, [double]$w, [double]$h, [double]$r) {
    $p = New-Object System.Drawing.Drawing2D.GraphicsPath
    $d = 2 * $r
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $p.CloseFigure()
    $p
}

# --- Shadow under the body: stacked translucent layers stand in for a blur.
for ($k = 12; $k -ge 1; $k--) {
    $sh = Get-Squircle 512 (524 + $k) (412 + $k)
    $b = New-Object System.Drawing.SolidBrush (C 6 0 0 0)
    $g.FillPath($b, $sh); $b.Dispose(); $sh.Dispose()
}

# --- Body: blue vertical gradient.
$body = Get-Squircle 512 512 412
$grad = New-Object System.Drawing.Drawing2D.LinearGradientBrush (New-Object System.Drawing.Point 0, 100), (New-Object System.Drawing.Point 0, 924), (C 255 61 122 240), (C 255 24 62 160)
$g.FillPath($grad, $body)
$grad.Dispose()

# --- The report: a white sheet with a folded top-right corner.
$L = 292; $T = 210; $W = 440; $H = 590; $F = 110; $R = 28
$sheet = New-Object System.Drawing.Drawing2D.GraphicsPath
$sheet.AddArc($L, $T, 2 * $R, 2 * $R, 180, 90)
$sheet.AddLine($L + $R, $T, $L + $W - $F, $T)
$sheet.AddLine($L + $W - $F, $T, $L + $W, $T + $F)
$sheet.AddArc($L + $W - 2 * $R, $T + $H - 2 * $R, 2 * $R, 2 * $R, 0, 90)
$sheet.AddArc($L, $T + $H - 2 * $R, 2 * $R, 2 * $R, 90, 90)
$sheet.CloseFigure()
for ($k = 6; $k -ge 1; $k--) {
    $m = New-Object System.Drawing.Drawing2D.Matrix
    $m.Translate(0, 4 + $k)
    $s2 = $sheet.Clone(); $s2.Transform($m)
    $b = New-Object System.Drawing.SolidBrush (C 10 0 20 60)
    $g.FillPath($b, $s2); $b.Dispose(); $s2.Dispose(); $m.Dispose()
}
$white = New-Object System.Drawing.SolidBrush (C 255 255 255 255)
$g.FillPath($white, $sheet)
$fold = New-Object System.Drawing.Drawing2D.GraphicsPath
$fold.AddPolygon([System.Drawing.PointF[]]@(
        (New-Object System.Drawing.PointF ($L + $W - $F), $T),
        (New-Object System.Drawing.PointF ($L + $W - $F), ($T + $F - 14)),
        (New-Object System.Drawing.PointF ($L + $W - 14), ($T + $F))
    ))
$foldBrush = New-Object System.Drawing.SolidBrush (C 255 206 218 240)
$g.FillPath($foldBrush, $fold)

# Title line and subtitle.
$ink = New-Object System.Drawing.SolidBrush (C 255 30 58 138)
$soft = New-Object System.Drawing.SolidBrush (C 255 176 190 220)
$t1 = Get-RoundRect ($L + 48) ($T + 62) 190 30 15; $g.FillPath($ink, $t1)
$t2 = Get-RoundRect ($L + 48) ($T + 112) 130 18 9; $g.FillPath($soft, $t2)

# A table: shaded header row, ruled body rows, two columns of figures.
$tx = $L + 48; $tw = $W - 96; $ty = $T + 178; $rh = 54
$hdr = Get-RoundRect $tx $ty $tw $rh 12
$hdrBrush = New-Object System.Drawing.SolidBrush (C 255 220 231 252)
$g.FillPath($hdrBrush, $hdr)
$rule = New-Object System.Drawing.Pen (C 255 214 223 240), 4
$cell = New-Object System.Drawing.SolidBrush (C 255 150 168 205)
for ($r = 1; $r -le 5; $r++) {
    $y = $ty + $r * $rh
    $g.DrawLine($rule, $tx, $y + $rh, $tx + $tw, $y + $rh)
    $c1 = Get-RoundRect ($tx + 14) ($y + 20) 120 16 8; $g.FillPath($cell, $c1); $c1.Dispose()
    $c2 = Get-RoundRect ($tx + $tw - 104) ($y + 20) 90 16 8; $g.FillPath($cell, $c2); $c2.Dispose()
}
$h1 = Get-RoundRect ($tx + 14) ($ty + 19) 90 16 8; $g.FillPath($ink, $h1)
$h2 = Get-RoundRect ($tx + $tw - 84) ($ty + 19) 70 16 8; $g.FillPath($ink, $h2)

# --- Export badge: a green disc with a white downward arrow, bottom right.
$bx = 724; $by = 742; $br = 132
$ring = New-Object System.Drawing.SolidBrush (C 255 255 255 255)
$g.FillEllipse($ring, $bx - $br - 14, $by - $br - 14, 2 * ($br + 14), 2 * ($br + 14))
$badgeGrad = New-Object System.Drawing.Drawing2D.LinearGradientBrush (New-Object System.Drawing.Point 0, ($by - $br)), (New-Object System.Drawing.Point 0, ($by + $br)), (C 255 52 199 120), (C 255 22 140 80)
$g.FillEllipse($badgeGrad, $bx - $br, $by - $br, 2 * $br, 2 * $br)
$arrowPen = New-Object System.Drawing.Pen (C 255 255 255 255), 30
$arrowPen.StartCap = [System.Drawing.Drawing2D.LineCap]::Round
$arrowPen.EndCap = [System.Drawing.Drawing2D.LineCap]::Round
$arrowPen.LineJoin = [System.Drawing.Drawing2D.LineJoin]::Round
$g.DrawLine($arrowPen, $bx, $by - 66, $bx, $by + 46)
$g.DrawLines($arrowPen, [System.Drawing.PointF[]]@(
        (New-Object System.Drawing.PointF ($bx - 50), ($by - 2)),
        (New-Object System.Drawing.PointF $bx, ($by + 48)),
        (New-Object System.Drawing.PointF ($bx + 50), ($by - 2))
    ))

$g.Dispose()
$bmp.Save($out, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
Write-Output "wrote $out"
