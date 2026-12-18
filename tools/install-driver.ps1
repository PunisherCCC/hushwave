<#
.SYNOPSIS
    Installs (or with -Uninstall removes) the Hushwave Mic driver and shows
    its status. Run in an elevated PowerShell.
#>
#Requires -RunAsAdministrator
param(
    [switch]$Uninstall,
    [ValidateSet('TestSigned', 'Production')]
    [string]$Mode = 'TestSigned'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$tool = Join-Path $root 'target\release\hushwave-driver.exe'
if (-not (Test-Path $tool)) { throw "Build first: $tool not found (run tools\build-all.ps1)" }

if ($Uninstall) {
    & $tool uninstall
    exit $LASTEXITCODE
}
$inf = Join-Path $root "driver\out\$Mode\hushwavemic.inf"
if (-not (Test-Path $inf)) { throw "Driver package not found: $inf" }
& $tool install $inf
exit $LASTEXITCODE
