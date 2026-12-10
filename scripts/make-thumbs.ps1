# make-thumbs.ps1 - generate small JPEG thumbnails for the art archive.
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File make-thumbs.ps1 `
#     <source1> <dest1> [<source2> <dest2> ...]
#
# Called by server.js after imports (and lazily from GET /thumb/<id>).
# Files that cannot be processed (broken, unsupported, locked) are skipped
# silently; the caller checks whether the destination file exists and falls
# back to serving the original image. Uses only the .NET Framework that ships
# with Windows, so no extra installs are required.

Add-Type -AssemblyName System.Drawing

$MaxSize = 400

$jpegCodec = $null
foreach ($codec in [System.Drawing.Imaging.ImageCodecInfo]::GetImageEncoders()) {
  if ($codec.MimeType -eq 'image/jpeg') { $jpegCodec = $codec; break }
}
$encoderParams = New-Object System.Drawing.Imaging.EncoderParameters 1
$encoderParams.Param[0] = New-Object System.Drawing.Imaging.EncoderParameter(
  [System.Drawing.Imaging.Encoder]::Quality, [long]82)

for ($i = 0; $i -lt ($args.Count - 1); $i += 2) {
  $src = [string]$args[$i]
  $dst = [string]$args[$i + 1]
  try {
    if (-not (Test-Path -LiteralPath $src)) { continue }
    $image = [System.Drawing.Image]::FromFile($src)
    try {
      $longest = [Math]::Max($image.Width, $image.Height)
      if ($longest -le 0) { continue }
      $scale = [Math]::Min(1.0, $MaxSize / $longest)
      $tw = [Math]::Max(1, [int][Math]::Round($image.Width * $scale))
      $th = [Math]::Max(1, [int][Math]::Round($image.Height * $scale))
      $bmp = New-Object System.Drawing.Bitmap $tw, $th
      try {
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        try {
          $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
          $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
          $g.Clear([System.Drawing.Color]::White)
          $g.DrawImage($image, 0, 0, $tw, $th)
        } finally { $g.Dispose() }
        $outDir = Split-Path -Parent $dst
        if ($outDir -and -not (Test-Path -LiteralPath $outDir)) {
          New-Item -ItemType Directory -Path $outDir -Force | Out-Null
        }
        $bmp.Save($dst, $jpegCodec, $encoderParams)
      } finally { $bmp.Dispose() }
    } finally { $image.Dispose() }
  } catch {
    # Skip unsupported or broken files; the caller checks for the output file.
  }
}