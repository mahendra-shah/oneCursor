# Build oneCursor for Windows, install it for this user and start it.
#   %LOCALAPPDATA%\Programs\oneCursor\oneCursor.exe, plus a Start menu entry.
# Settings (%APPDATA%\oneCursor) and paired devices survive reinstalls.
# Nothing is installed on phones or tablets: they pair with this PC as a Bluetooth
# keyboard and mouse from their own Bluetooth settings.
$ErrorActionPreference = "Stop"
$root = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $root
try {
    cargo build --release -p onecursor
    if ($LASTEXITCODE -ne 0) { throw "build failed" }
} finally {
    Pop-Location
}

$dest = Join-Path $env:LOCALAPPDATA "Programs\oneCursor"
$exe = Join-Path $dest "oneCursor.exe"
New-Item -ItemType Directory -Force $dest | Out-Null

# Stop a running copy first; it releases everything on the devices before exiting.
if (Test-Path $exe) { & $exe quit | Out-Null }
# Windows may hold the file a moment after the process ends: wait, then retry.
for ($i = 0; $i -lt 40; $i++) {
    $running = Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe -and -not $_.HasExited }
    if (-not $running) { break }
    Start-Sleep -Milliseconds 250
}
$copied = $false
for ($i = 0; $i -lt 20 -and -not $copied; $i++) {
    try {
        Copy-Item (Join-Path $root "target\release\onecursor.exe") $exe -Force -ErrorAction Stop
        $copied = $true
    } catch {
        Start-Sleep -Milliseconds 500
    }
}
if (-not $copied) { throw "Could not replace $exe (still in use). Quit oneCursor from its tray icon and run this again." }

$lnk = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\oneCursor.lnk"
$shell = New-Object -ComObject WScript.Shell
$s = $shell.CreateShortcut($lnk)
$s.TargetPath = $exe
$s.WorkingDirectory = $dest
$s.Description = "Use this PC's keyboard and mouse on your phone, tablet or another computer"
$s.Save()

Start-Process $exe
Write-Host "installed $exe and started it (look for the oneCursor icon in the taskbar tray)."
Write-Host "Log: $env:LOCALAPPDATA\oneCursor\oneCursor.log"
