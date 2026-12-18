<#
.SYNOPSIS
    Driver Verifier for hushwavemic.sys.

    (no switch)  turn the standard checks on (special pool, IRQL checking,
                 pool tracking, I/O verification, deadlock detection, DMA,
                 security and DDI compliance checks). Restart afterwards.
    -Query       show the settings and, while verified, the live counters.
    -Off         clear all Verifier settings. Restart afterwards.

    While Verifier is on, a driver bug stops Windows with a blue screen that
    names the problem (bug check 0xC4 / 0xC9 / 0xD6 ...) instead of
    corrupting memory silently. Procedure: docs\phase6.md, "Driver Verifier":
    enable, restart, run `hushwave-driver stress 30`, check -Query, turn off.
#>
#Requires -RunAsAdministrator
param([switch]$Off, [switch]$Query)
$ErrorActionPreference = 'Stop'

if ($Query) {
    verifier /querysettings
    Write-Host ''
    Write-Host 'Live counters (empty if Verifier is not active for loaded drivers):' -ForegroundColor Cyan
    verifier /query
    exit 0
}
if ($Off) {
    verifier /reset
    Write-Host 'Driver Verifier settings cleared. Restart Windows to apply.' -ForegroundColor Green
    exit 0
}
verifier /standard /driver hushwavemic.sys
if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 2) { throw "verifier failed ($LASTEXITCODE)" }
Write-Host 'Driver Verifier enabled for hushwavemic.sys. Restart Windows to apply,' -ForegroundColor Green
Write-Host 'then run: hushwave-driver stress 30   (quit the Hushwave app first)' -ForegroundColor Green
