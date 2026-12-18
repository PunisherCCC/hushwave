<#
.SYNOPSIS
    Builds and tests everything: the Rust engine and tools, and the
    Hushwave Mic driver package.

.PARAMETER DriverMode
    TestSigned (default): driver signed with the WDK test certificate.
    Production: unsigned package + CAB ready for Microsoft attestation signing.

.PARAMETER Installer
    Also build the MSI (tools\build-installer.ps1) with the test-signed
    driver. A Production MSI needs the attestation-signed driver from
    Microsoft: run tools\build-installer.ps1 -DriverMode Production -DriverDir.
#>
param(
    [ValidateSet('TestSigned', 'Production')]
    [string]$DriverMode = 'TestSigned',
    [switch]$Installer
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent

# Native tools (cargo, msbuild) report progress on stderr. Windows PowerShell
# turns redirected stderr lines into terminating errors under 'Stop', so run
# them under 'Continue' and judge them by their exit code only.
function Invoke-Native([scriptblock]$Command) {
    $saved = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $Command 2>&1 | ForEach-Object { "$_" } }
    finally { $ErrorActionPreference = $saved }
}

Push-Location $root
try {
    Write-Host '==> cargo test --release' -ForegroundColor Cyan
    Invoke-Native { cargo test --release }
    if ($LASTEXITCODE -ne 0) { throw 'Rust tests failed' }

    Write-Host '==> cargo build --release' -ForegroundColor Cyan
    Invoke-Native { cargo build --release }
    if ($LASTEXITCODE -ne 0) { throw 'Rust build failed' }
}
finally {
    Pop-Location
}

Invoke-Native { & (Join-Path $root 'driver\build.ps1') -Mode $DriverMode }
if ($LASTEXITCODE -ne 0) { throw 'Driver build failed' }

if ($Installer) {
    if ($DriverMode -ne 'TestSigned') {
        throw 'The MSI needs the attestation-signed driver: run tools\build-installer.ps1 -DriverMode Production -DriverDir <signed package>'
    }
    Invoke-Native { & (Join-Path $PSScriptRoot 'build-installer.ps1') -DriverMode TestSigned -SkipCargo }
    if (-not $?) { throw 'Installer build failed' }
}

Write-Host ''
Write-Host "All built. App + tools:   $root\target\release (hushwave.exe)" -ForegroundColor Green
Write-Host "Driver package:          $root\driver\out\$DriverMode" -ForegroundColor Green
if ($Installer) { Write-Host "Installer:               $root\target\installer" -ForegroundColor Green }
