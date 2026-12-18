<#
.SYNOPSIS
    Builds what users download, each in its own folder:
      release\Installer\Hushwave-Setup-<version>.exe
      release\Portable\Hushwave\            ready to run
      release\Portable\Hushwave-<version>-portable.zip

.DESCRIPTION
    Uses the driver package in driver\out (tools\build-all.ps1 builds it).
    The setup contains the MSI from tools\build-installer.ps1. With a driver
    that Microsoft has not signed, the setup installs the app without it on
    PCs that would refuse it.

.PARAMETER DriverMode
    TestSigned (default) or Production, see tools\build-installer.ps1.

.PARAMETER DriverDir
    Folder with the Microsoft-signed driver for -DriverMode Production.
#>
param(
    [ValidateSet('TestSigned', 'Production')]
    [string]$DriverMode = 'TestSigned',
    [string]$DriverDir
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent

function Invoke-Native([scriptblock]$Command) {
    $saved = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $Command 2>&1 | ForEach-Object { "$_" } }
    finally { $ErrorActionPreference = $saved }
}

# A new, empty folder for one of the two products.
function New-OutputFolder([string]$Name) {
    $dir = Join-Path $root "release\$Name"
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Force $dir | Out-Null
    $dir
}

$cargoToml = Get-Content (Join-Path $root 'Cargo.toml') -Raw
if ($cargoToml -notmatch '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)') { throw 'version not found in Cargo.toml' }
$version = $Matches[1]

# Rust writes the paths of its source files (the cargo registry, the user's
# profile folder) into every program. Replace them with neutral names so the
# user name of the build PC is not published in the downloads. One argument
# per line, so folders with spaces are fine.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "--remap-path-prefix=$cargoHome=cargo",
    "--remap-path-prefix=$rustupHome=rustup",
    "--remap-path-prefix=$root=hushwave"
) -join [char]0x1f

# True if a file contains $Text, as ASCII or as UTF-16.
function Test-FileContains([string]$Path, [string]$Text) {
    $bytes = [IO.File]::ReadAllBytes($Path)
    foreach ($encoding in [Text.Encoding]::GetEncoding(28591), [Text.Encoding]::Unicode) {
        if ($encoding.GetString($bytes).IndexOf($Text, [StringComparison]::OrdinalIgnoreCase) -ge 0) { return $true }
    }
    $false
}

Push-Location $root
try {
    Write-Host '==> app' -ForegroundColor Cyan
    Remove-Item Env:HUSHWAVE_MSI, Env:HUSHWAVE_DRIVER_SIGNER -ErrorAction SilentlyContinue
    Invoke-Native { cargo build --release }
    if ($LASTEXITCODE -ne 0) { throw 'Rust build failed' }

    # ---- installer ----
    $driver = @{ DriverMode = $DriverMode }
    if ($DriverDir) { $driver.DriverDir = $DriverDir }
    & (Join-Path $PSScriptRoot 'build-installer.ps1') -SkipCargo @driver
    $msi = Join-Path $root "target\installer\Hushwave-$version-x64.msi"

    Write-Host '==> setup' -ForegroundColor Cyan
    $env:HUSHWAVE_MSI = $msi
    # build-installer.ps1 has checked that a Production catalog is Microsoft's.
    $env:HUSHWAVE_DRIVER_SIGNER = if ($DriverMode -eq 'Production') { 'microsoft' } else { 'test' }
    try { Invoke-Native { cargo build --release -p hushwave-setup --bin hushwave-setup } }
    finally { Remove-Item Env:HUSHWAVE_MSI, Env:HUSHWAVE_DRIVER_SIGNER }
    if ($LASTEXITCODE -ne 0) { throw 'setup build failed' }
    $installer = New-OutputFolder 'Installer'
    $setup = Join-Path $installer "Hushwave-Setup-$version.exe"
    Copy-Item 'target\release\hushwave-setup.exe' $setup
    if ((Get-Item $setup).Length -lt (Get-Item $msi).Length) { throw 'the setup does not contain the package' }

    # ---- portable ----
    Write-Host '==> portable' -ForegroundColor Cyan
    $portable = New-OutputFolder 'Portable'
    $app = Join-Path $portable 'Hushwave'
    New-Item -ItemType Directory $app | Out-Null
    Copy-Item 'target\release\hushwave.exe', 'target\installer\stage\THIRD-PARTY-NOTICES.txt' $app
    @"
Hushwave $version, portable version

Start hushwave.exe. Nothing is installed: settings and logs are kept in the
"data" folder next to it. To remove Hushwave, quit it (right-click its icon
near the clock, Quit) and delete this folder.

To use it in Zoom or Discord you need a virtual microphone:
1. Install VB-CABLE (free) from https://vb-audio.com/Cable/
2. Start Hushwave. It finds the cable by itself.
3. In Zoom or Discord, choose "CABLE Output" as your microphone.

Keep this file: it tells Hushwave that this copy is portable.
"@ | Set-Content (Join-Path $app 'portable.txt') -Encoding utf8
    $zip = Join-Path $portable "Hushwave-$version-portable.zip"
    Compress-Archive -Path $app -DestinationPath $zip -CompressionLevel Optimal

    # ---- nothing of this PC may be inside ----
    Write-Host '==> checking for build folders in the files' -ForegroundColor Cyan
    $files = @(Get-ChildItem $app -Recurse -File) + @(Get-Item $setup) + @(Get-ChildItem (Join-Path $root 'driver\out\TestSigned') -Filter '*.sys' -ErrorAction SilentlyContinue)
    foreach ($f in $files) {
        foreach ($secret in $env:USERPROFILE, $root) {
            if (Test-FileContains $f.FullName $secret) { throw "$($f.Name) contains '$secret': do not publish it" }
        }
    }
}
finally { Pop-Location }

Write-Host ''
foreach ($f in $setup, $zip) {
    Write-Host "$f ($([math]::Round((Get-Item $f).Length / 1MB, 1)) MB)" -ForegroundColor Green
}
if ($DriverMode -eq 'TestSigned') {
    Write-Host 'The driver inside is only test-signed: most PCs get the app without it (docs\signing.md).' -ForegroundColor Yellow
}
Write-Host 'Neither file is signed yet, so Windows SmartScreen warns about them:'
Write-Host '  signtool sign /fd sha256 /tr <timestamp-url> /td sha256 /a <file>'
