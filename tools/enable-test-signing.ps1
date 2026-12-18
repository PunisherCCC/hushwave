<#
.SYNOPSIS
    Prepares this PC to load the test-signed Hushwave Mic driver:
    trusts the WDK test certificate that signed the package and turns on
    Windows test-signing mode. A restart is required afterwards.

.NOTES
    Run in an elevated PowerShell after tools\build-all.ps1.
    Test-signing cannot be enabled while Secure Boot is on; the script
    detects that and explains what to do. Undo with -Disable.
    Production builds (attestation-signed by Microsoft) need none of this.
#>
#Requires -RunAsAdministrator
param([switch]$Disable)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent

if ($Disable) {
    bcdedit /set testsigning off | Out-Null
    Write-Host 'Test-signing mode turned off. Restart Windows to apply.' -ForegroundColor Green
    exit 0
}

$secureBoot = $false
try { $secureBoot = Confirm-SecureBootUEFI } catch { $secureBoot = $false }
if ($secureBoot) {
    Write-Host 'Secure Boot is ON. Windows ignores test-signing mode while it is on.' -ForegroundColor Yellow
    Write-Host 'To use the test-signed driver: restart into the UEFI/BIOS setup, disable Secure Boot,'
    Write-Host 'boot Windows, and run this script again. (The production, attestation-signed driver'
    Write-Host 'works with Secure Boot on.)'
    exit 2
}

$cat = Join-Path $root 'driver\out\TestSigned\hushwavemic.cat'
if (-not (Test-Path $cat)) { throw "Build the driver first: $cat not found (run tools\build-all.ps1)" }
$sig = Get-AuthenticodeSignature $cat
if (-not $sig.SignerCertificate) { throw 'The driver catalog is not signed. Rebuild with -DriverMode TestSigned.' }

$cer = Join-Path $env:TEMP 'hushwave-test-cert.cer'
Export-Certificate -Cert $sig.SignerCertificate -FilePath $cer | Out-Null
Import-Certificate -FilePath $cer -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
Import-Certificate -FilePath $cer -CertStoreLocation Cert:\LocalMachine\TrustedPublisher | Out-Null
Remove-Item $cer
Write-Host "Trusted test certificate: $($sig.SignerCertificate.Subject)"

bcdedit /set testsigning on
if ($LASTEXITCODE -ne 0) { throw 'bcdedit failed' }
Write-Host ''
Write-Host 'Test-signing mode is on. RESTART Windows, then run tools\install-driver.ps1' -ForegroundColor Green
