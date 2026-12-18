<#
.SYNOPSIS
    Installs everything needed to build Hushwave on Windows 10/11 x64:
    Visual Studio (C++ build tools, Spectre-mitigated libs, Windows SDK,
    Windows Driver Kit component), Rust (MSVC toolchain) and NuGet. The WDK
    headers/libs themselves come from NuGet at build time.

    If Visual Studio 2022 or 2026 (any edition) is already installed, the
    required components are added to it; otherwise VS 2022 Community is
    installed.

.NOTES
    Run in an elevated PowerShell. Downloads roughly 3-10 GB.
    Safe to re-run: already-installed items are skipped by winget.
#>
#Requires -RunAsAdministrator
$ErrorActionPreference = 'Stop'

function Install-WingetPackage([string]$Id, [string[]]$Extra = @()) {
    Write-Host "==> $Id" -ForegroundColor Cyan
    $wingetArgs = @('install', '--id', $Id, '--exact', '--source', 'winget',
              '--accept-package-agreements', '--accept-source-agreements') + $Extra
    & winget @wingetArgs
    # 0 = installed, -1978335189 = already installed / no upgrade
    if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne -1978335189) {
        throw "winget install $Id failed with exit code $LASTEXITCODE"
    }
}

if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
    throw 'winget is missing. Install "App Installer" from the Microsoft Store, then re-run.'
}

$vsconfig = Join-Path $PSScriptRoot 'hushwave.vsconfig'
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$existing = $null
if (Test-Path $vswhere) {
    # Any Visual Studio 2022 (17.x) or 2026 (18.x) edition, newest first.
    $existing = & $vswhere -products * -version '[17.0,19.0)' -sort -property installationPath |
                Select-Object -First 1
}
if ($existing) {
    # Add the driver kit, Spectre libs etc. to the Visual Studio that is
    # already installed instead of installing a second one side by side.
    Write-Host "==> Adding Hushwave components to $existing" -ForegroundColor Cyan
    $installer = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\setup.exe'
    $proc = Start-Process -FilePath $installer -Wait -PassThru -ArgumentList @(
        'modify', '--installPath', "`"$existing`"", '--config', "`"$vsconfig`"",
        '--passive', '--norestart', '--allowUnsignedExtensions')
    # 0 = done, 3010 = done but a reboot is recommended
    if ($proc.ExitCode -ne 0 -and $proc.ExitCode -ne 3010) {
        throw "Visual Studio Installer failed with exit code $($proc.ExitCode)"
    }
    # The installer can report success after refusing to run (for example
    # while Visual Studio or MSBuild processes are open), so check the result.
    $toolset = Get-ChildItem -Path (Join-Path $existing 'MSBuild\Microsoft\VC') -Recurse -Directory `
                   -Filter 'WindowsKernelModeDriver10.0' -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $toolset) {
        throw ("The Windows Driver Kit component was not added to $existing. Close Visual Studio " +
               "and any MSBuild.exe processes, then re-run this script. Installer logs: $env:TEMP\dd_setup_*.log")
    }
}
else {
    Install-WingetPackage 'Microsoft.VisualStudio.2022.Community' @('--override', "--passive --wait --config `"$vsconfig`"")
}
Install-WingetPackage 'Rustlang.Rustup'
Install-WingetPackage 'Microsoft.NuGet'

# rustup is installed for the current user; make sure the MSVC toolchain is active.
$env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
$rustup = Join-Path $env:USERPROFILE '.cargo\bin\rustup.exe'
if (Test-Path $rustup) {
    # rustup reports progress on stderr, which Windows PowerShell turns into
    # terminating errors under 'Stop'; judge it by its exit code instead.
    $ErrorActionPreference = 'Continue'
    & $rustup default stable-x86_64-pc-windows-msvc 2>&1 | ForEach-Object { "$_" }
    $ErrorActionPreference = 'Stop'
    if ($LASTEXITCODE -ne 0) { throw "rustup failed with exit code $LASTEXITCODE" }
}

Write-Host ''
Write-Host 'Done. Open a NEW terminal so PATH changes apply, then run tools\build-all.ps1' -ForegroundColor Green
