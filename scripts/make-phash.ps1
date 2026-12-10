# make-phash.ps1 - perceptual dHash fingerprints for Art Archive.
# Usage: make-phash.ps1 <src1> <hashout1> <src2> <hashout2> ...
# Each output file receives a 16-character lowercase hex dHash: the image is
# squashed to 9x8 grayscale and every pixel is compared with its right
# neighbour, giving 64 gradient bits. Visually similar images (re-encodes,
# resizes, small crops) produce hashes within a few bits of each other.
# Broken or unsupported files are skipped silently, like make-thumbs.ps1.

$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName System.Drawing

function Get-GrayLuma($bmp, [int]$x, [int]$y) {
  $c = $bmp.GetPixel($x, $y)
  return ($c.R * 299 + $c.G * 587 + $c.B * 114) / 1000
}

function New-DHash([string]$src) {
  $img = [System.Drawing.Image]::FromFile($src)
  try {
    $small = New-Object System.Drawing.Bitmap 9, 8
    try {
      $g = [System.Drawing.Graphics]::FromImage($small)
      try {
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.DrawImage($img, 0, 0, 9, 8)
      } finally { $g.Dispose() }
      $sb = New-Object System.Text.StringBuilder
      for ($y = 0; $y -lt 8; $y++) {
        for ($x = 0; $x -lt 8; $x++) {
          $left = Get-GrayLuma $small $x $y
          $right = Get-GrayLuma $small ($x + 1) $y
          if ($left -gt $right) { [void]$sb.Append('1') } else { [void]$sb.Append('0') }
        }
      }
      return [Convert]::ToUInt64($sb.ToString(), 2).ToString('x16')
    } finally { $small.Dispose() }
  } finally { $img.Dispose() }
}

$paths = $args
for ($i = 0; $i -lt $paths.Length - 1; $i += 2) {
  try {
    $hash = New-DHash $paths[$i]
    [System.IO.File]::WriteAllText($paths[$i + 1], $hash)
  } catch {
    # Skip unreadable/unsupported files; the server notices the missing output.
  }
}