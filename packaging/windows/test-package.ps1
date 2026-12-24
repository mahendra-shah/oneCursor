# Installs the package made by build-store.ps1 on this PC, as the Store would, and runs
# Microsoft's own check (Windows App Certification Kit) on it.
#
#   powershell -ExecutionPolicy Bypass -File packaging\windows\test-package.ps1            install and check
#   powershell -ExecutionPolicy Bypass -File packaging\windows\test-package.ps1 -Remove    undo all of it
#
# Asks for administrator rights: Windows only installs packages it trusts, so a test
# certificate made here is added to "Trusted People" on this PC. -Remove takes it out.
param([switch]$Remove, [switch]$SkipCheck, [switch]$Elevated)
$ErrorActionPreference = "Stop"
$root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$out = Join-Path $root "target\store\out"
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole("Administrators")
if (-not $admin) {
    $with = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"", "-Elevated")
    if ($Remove) { $with += "-Remove" }; if ($SkipCheck) { $with += "-SkipCheck" }
    Start-Process powershell -Verb RunAs -ArgumentList $with
    return
}
try {
    $msix = Get-ChildItem $out -Filter *.msix -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $msix) { throw "No package yet: run build-store.ps1 first." }
    [xml]$m = Get-Content (Join-Path $root "target\store\stage\AppxManifest.xml") -Raw -Encoding utf8
    $id = $m.Package.Identity
    $friendly = "oneCursor package test"

    if ($Remove) {
        Get-AppxPackage -Name $id.Name | Remove-AppxPackage
        foreach ($s in "Cert:\LocalMachine\TrustedPeople", "Cert:\CurrentUser\My") {
            Get-ChildItem $s | Where-Object { $_.FriendlyName -eq $friendly -or ($_.Subject -eq $id.Publisher -and $_.Issuer -eq $id.Publisher) } | Remove-Item
        }
        Write-Host "Removed the test copy and its certificate."
        return
    }

    # A copy is signed; the upload file stays as it is.
    $signed = Join-Path $root "target\store\test\$($msix.Name)"
    New-Item -ItemType Directory -Force (Split-Path $signed) | Out-Null
    Copy-Item $msix.FullName $signed -Force
    $cert = Get-ChildItem Cert:\CurrentUser\My | Where-Object { $_.FriendlyName -eq $friendly -and $_.Subject -eq $id.Publisher -and $_.NotAfter -gt (Get-Date) } | Select-Object -First 1
    if (-not $cert) {
        $cert = New-SelfSignedCertificate -Type Custom -Subject $id.Publisher -FriendlyName $friendly -KeyUsage DigitalSignature -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddMonths(3) -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}")
    }
    $cer = Join-Path (Split-Path $signed) "test.cer"
    Export-Certificate $cert -FilePath $cer | Out-Null
    $trusted = Import-Certificate $cer -CertStoreLocation Cert:\LocalMachine\TrustedPeople
    $trusted.FriendlyName = $friendly
    $kit = (Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\signtool.exe" | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1).FullName
    & $kit sign /fd SHA256 /sha1 $cert.Thumbprint $signed
    if ($LASTEXITCODE -ne 0) { throw "signing failed" }

    if (-not $SkipCheck) {
        $wack = "${env:ProgramFiles(x86)}\Windows Kits\10\App Certification Kit\appcert.exe"
        $report = Join-Path (Split-Path $signed) "check.xml"
        if (Test-Path $report) { Remove-Item $report }
        Write-Host "Running Microsoft's check. Leave the PC alone meanwhile; windows open and close by themselves."
        & $wack reset | Out-Null
        & $wack test -appxpackagepath $signed -reportoutputpath $report | Out-Host
        if (Test-Path $report) {
            [xml]$r = Get-Content $report -Raw
            Write-Host ""; Write-Host "Overall: $($r.REPORT.OVERALL_RESULT)"
            foreach ($t in $r.SelectNodes("//TEST")) {
                $res = $t.RESULT.InnerText
                if ($res -ne "PASS") { Write-Host "  $res  $($t.NAME)$(if ($t.OPTIONAL -eq 'TRUE') { '  (optional: does not stop the Store)' })" }
            }
            Write-Host "Full report: $report"
        }
    }
    Add-AppxPackage $signed -ForceUpdateFromAnyVersion
    Write-Host ""
    Write-Host "Installed. Quit the other copy of the app first (tray icon > Quit), then start this one from the Start menu."
    Write-Host "When done: test-package.ps1 -Remove"
} catch {
    Write-Host $_ -ForegroundColor Red
} finally {
    if ($Elevated) { Read-Host "Press Enter to close" }
}
