# Builds the package to upload to the Microsoft Store.
#
#   powershell -ExecutionPolicy Bypass -File packaging\windows\build-store.ps1 `
#     -Name "Reserved Name" -IdentityName "12345Publisher.ReservedName" `
#     -Publisher "CN=XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX" -PublisherName "Your Publisher Name"
#
# The four values must be copied exactly from Partner Center > your app > Product
# management > Product identity. They are remembered in store-identity.json for the next
# time. Without them a package for testing on this PC is made; the Store refuses that one.
#
# Result: target\store\out\<name>_<version>.msixupload. No certificate is needed: the
# Store signs it. To try the package on this PC first, see test-package.ps1.
param(
    [string]$Name, [string]$IdentityName, [string]$Publisher, [string]$PublisherName,
    [ValidatePattern('^[1-9]\d*\.\d+\.\d+$')][string]$Version = "1.0.0",
    # Also make the pictures for the listing (needs Python).
    [switch]$Screenshots
)
$ErrorActionPreference = "Stop"
$root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$remembered = Join-Path $PSScriptRoot "store-identity.json"
$given = @($Name, $IdentityName, $Publisher, $PublisherName | Where-Object { $_ }).Count
if ($given -eq 4) {
    [ordered]@{ Name = $Name; IdentityName = $IdentityName; Publisher = $Publisher; PublisherName = $PublisherName } |
        ConvertTo-Json | Out-File $remembered -Encoding utf8
} elseif ($given -gt 0 -and $given -lt 4 -and -not ($given -eq 1 -and $Name)) {
    throw "Give all four of -Name, -IdentityName, -Publisher and -PublisherName (or none, for a test package)."
} elseif (Test-Path $remembered) {
    $id = Get-Content $remembered -Raw -Encoding utf8 | ConvertFrom-Json
    if (-not $Name -or $Name -eq $id.Name) { $Name = $id.Name; $IdentityName = $id.IdentityName; $Publisher = $id.Publisher; $PublisherName = $id.PublisherName }
}
$test = -not $IdentityName
if ($test) {
    if (-not $Name) { $Name = "oneCursor" }
    $IdentityName = "Test." + ($Name -replace '[^A-Za-z0-9]', ''); $Publisher = "CN=oneCursor Test"; $PublisherName = "Test"
    Write-Warning "No Store identity given: this package is for testing only."
}

$kit = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\makeappx.exe" -ErrorAction SilentlyContinue | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
if (-not $kit) { throw "The Windows SDK is missing (makeappx.exe). Install it with Visual Studio Build Tools." }
$kit = $kit.DirectoryName
function Invoke-Tool([string]$tool, [string[]]$with) {
    $out = & (Join-Path $kit $tool) @with
    if ($LASTEXITCODE -ne 0) { $out | Write-Host; throw "$tool failed" }
}

# ---- the program, under its Store name
$short = $Name -replace '[^A-Za-z0-9]', ''
$work = Join-Path $root "target\store"
$saved = $env:CARGO_TARGET_DIR, $env:ONECURSOR_APP_NAME, $env:ONECURSOR_APP_VERSION
try {
    $env:CARGO_TARGET_DIR = $work; $env:ONECURSOR_APP_NAME = $Name; $env:ONECURSOR_APP_VERSION = $Version
    Push-Location $root
    cargo build --release -p onecursor --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw "build failed" }
} finally {
    Pop-Location
    $env:CARGO_TARGET_DIR, $env:ONECURSOR_APP_NAME, $env:ONECURSOR_APP_VERSION = $saved
}

# ---- what goes in the package
$stage = Join-Path $work "stage"; $out = Join-Path $work "out"
foreach ($d in $stage, $out) { if (Test-Path $d) { Remove-Item $d -Recurse -Force }; New-Item -ItemType Directory $d | Out-Null }
$exe = "$short.exe"
Copy-Item (Join-Path $work "x86_64-pc-windows-msvc\release\onecursor.exe") (Join-Path $stage $exe)
Copy-Item (Join-Path $PSScriptRoot "assets") (Join-Path $stage "Assets") -Recurse
$xml = Get-Content (Join-Path $PSScriptRoot "AppxManifest.template.xml") -Raw -Encoding utf8
$fill = @{ IDENTITY_NAME = $IdentityName; PUBLISHER = $Publisher; VERSION = "$Version.0"; ARCH = "x64"; DISPLAY_NAME = $Name; PUBLISHER_NAME = $PublisherName; EXE = $exe }
foreach ($k in $fill.Keys) { $xml = $xml.Replace("{{$k}}", [Security.SecurityElement]::Escape($fill[$k])) }
if ($xml -match '\{\{') { throw "The manifest has an empty place left." }
$utf8 = New-Object Text.UTF8Encoding $false
[IO.File]::WriteAllText((Join-Path $stage "AppxManifest.xml"), $xml, $utf8)

# ---- the index of icon sizes: one file, so no size is left out
$pri = Join-Path $work "priconfig.xml"
Invoke-Tool "makepri.exe" @("createconfig", "/cf", $pri, "/dq", "en-US", "/o")
$p = [xml](Get-Content $pri -Raw)
$n = $p.SelectSingleNode("//packaging"); if ($n) { [void]$n.ParentNode.RemoveChild($n) }
$p.Save($pri)
Invoke-Tool "makepri.exe" @("new", "/pr", $stage, "/cf", $pri, "/mn", (Join-Path $stage "AppxManifest.xml"), "/of", (Join-Path $stage "resources.pri"), "/o")

# ---- package, bundle, upload file
$bundled = Join-Path $work "bundle"; if (Test-Path $bundled) { Remove-Item $bundled -Recurse -Force }; New-Item -ItemType Directory $bundled | Out-Null
$msix = Join-Path $bundled "${short}_${Version}.0_x64.msix"
Invoke-Tool "makeappx.exe" @("pack", "/o", "/h", "SHA256", "/d", $stage, "/p", $msix)
$bundle = Join-Path $out "${short}_${Version}.0.msixbundle"
Invoke-Tool "makeappx.exe" @("bundle", "/o", "/bv", "$Version.0", "/d", $bundled, "/p", $bundle)
$zip = Join-Path $work "upload.zip"; if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive $bundle $zip
$upload = Join-Path $out "${short}_${Version}.0.msixupload"
Move-Item $zip $upload
Copy-Item $msix $out

if ($Screenshots) {
    python (Join-Path $PSScriptRoot "make-screenshots.py") --name $Name --version $Version
    if ($LASTEXITCODE -ne 0) { throw "screenshots failed" }
}
Write-Host ""
if ($test) { Write-Host "Test package:   $(Join-Path $out (Split-Path $msix -Leaf))" } else { Write-Host "Upload this:    $upload" }
Write-Host "Try it first:   powershell -ExecutionPolicy Bypass -File packaging\windows\test-package.ps1"
