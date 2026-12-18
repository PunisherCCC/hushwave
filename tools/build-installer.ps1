<#
.SYNOPSIS
    Builds the Hushwave MSI: target\installer\Hushwave-<version>-x64.msi.

.DESCRIPTION
    1. cargo build --release (hushwave.exe, hushwave-driver.exe)
    2. stages the files in target\installer\stage (app, driver tool, driver
       package, trained models if present, THIRD-PARTY-NOTICES.txt)
    3. builds installer\Hushwave.wixproj with the WiX v5 SDK (dotnet build;
       NuGet restores WiX the first time, no global install needed). The
       build runs the Windows Installer ICE validation.

    Needs the .NET SDK (6 or later) on the build PC only. End users need
    nothing but the MSI.

.PARAMETER DriverMode
    TestSigned (default): ships driver\out\TestSigned. That MSI installs only
    on PCs prepared with tools\enable-test-signing.ps1 (Secure Boot off); on
    other PCs the install fails and rolls back.
    Production: ships the attestation-signed driver; pass -DriverDir.

.PARAMETER DriverDir
    Folder with hushwavemic.inf/.sys/.cat to ship instead of
    driver\out\<DriverMode>, e.g. the package Microsoft returned from
    attestation signing (see docs\signing.md).

.PARAMETER SkipCargo
    Use the existing target\release binaries.
#>
param(
    [ValidateSet('TestSigned', 'Production')]
    [string]$DriverMode = 'TestSigned',
    [string]$DriverDir,
    [switch]$SkipCargo
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent

function Invoke-Native([scriptblock]$Command) {
    $saved = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $Command 2>&1 | ForEach-Object { "$_" } }
    finally { $ErrorActionPreference = $saved }
}

if (-not (Get-Command dotnet -ErrorAction SilentlyContinue)) {
    throw '.NET SDK not found. Install it (winget install Microsoft.DotNet.SDK.8) and re-run.'
}

# Version from the workspace Cargo.toml ([workspace.package] version).
$cargoToml = Get-Content (Join-Path $root 'Cargo.toml') -Raw
if ($cargoToml -notmatch '(?m)^version\s*=\s*"(\d+)\.(\d+)\.(\d+)') { throw 'version not found in Cargo.toml' }
$version = "$($Matches[1]).$($Matches[2]).$($Matches[3])"

if (-not $SkipCargo) {
    Write-Host '==> cargo build --release' -ForegroundColor Cyan
    Push-Location $root
    try { Invoke-Native { cargo build --release } } finally { Pop-Location }
    if ($LASTEXITCODE -ne 0) { throw 'Rust build failed' }
}
$bin = Join-Path $root 'target\release'
foreach ($f in 'hushwave.exe', 'hushwave-driver.exe', 'hushwave-uninstall.exe') {
    if (-not (Test-Path (Join-Path $bin $f))) { throw "$bin\$f not found: run cargo build --release" }
}

# Driver package.
if (-not $DriverDir) {
    if ($DriverMode -eq 'Production') {
        throw ('Production needs the attestation-signed driver from Microsoft: pass -DriverDir <folder with ' +
            'hushwavemic.inf/.sys/.cat>. driver\out\Production holds the unsigned CAB to submit (docs\signing.md).')
    }
    $DriverDir = Join-Path $root "driver\out\$DriverMode"
}
foreach ($f in 'hushwavemic.inf', 'hushwavemic.sys', 'hushwavemic.cat') {
    if (-not (Test-Path (Join-Path $DriverDir $f))) {
        throw "$DriverDir\$f not found. Build the driver first: tools\build-all.ps1 -DriverMode $DriverMode"
    }
}
$catSig = Get-AuthenticodeSignature (Join-Path $DriverDir 'hushwavemic.cat')
if (-not $catSig.SignerCertificate) { throw "$DriverDir\hushwavemic.cat is not signed" }
$signer = $catSig.SignerCertificate.Subject
if ($DriverMode -eq 'Production' -and $signer -notmatch 'Microsoft Windows Hardware Compatibility Publisher') {
    throw "Production driver catalog is signed by '$signer', not by Microsoft (attestation signing)."
}
Write-Host "Driver: $DriverDir (catalog signed by $signer)"

# Stage.
$out = Join-Path $root 'target\installer'
$stage = Join-Path $out 'stage'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force (Join-Path $stage 'driver'), (Join-Path $stage 'models') | Out-Null
Copy-Item (Join-Path $bin 'hushwave.exe'), (Join-Path $bin 'hushwave-driver.exe'), (Join-Path $bin 'hushwave-uninstall.exe') $stage
foreach ($f in 'hushwavemic.inf', 'hushwavemic.sys', 'hushwavemic.cat') {
    Copy-Item (Join-Path $DriverDir $f) (Join-Path $stage 'driver')
}
# The icon the app's build drew (app\build.rs).
$ico = Get-ChildItem (Join-Path $bin 'build') -Recurse -Filter 'hushwave.ico' |
       Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $ico) { throw 'hushwave.ico not found: run cargo build --release' }
Copy-Item $ico.FullName $stage
$hasFull = 0; $hasLite = 0
foreach ($m in @(@('hushnet.hwnn', 'full'), @('hushnet-lite.hwnn', 'lite'))) {
    $src = Join-Path $root "models\$($m[0])"
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $stage 'models')
        if ($m[1] -eq 'full') { $hasFull = 1 } else { $hasLite = 1 }
    }
}
if ($hasFull + $hasLite -eq 0) {
    Write-Host 'No trained model in models\ (hushnet.hwnn / hushnet-lite.hwnn): the MSI ships the DSP suppressor only.' -ForegroundColor Yellow
}
& (Join-Path $PSScriptRoot 'third-party-notices.ps1') -Out (Join-Path $stage 'THIRD-PARTY-NOTICES.txt')

$kb = [int]((Get-ChildItem $stage -Recurse -File | Measure-Object Length -Sum).Sum / 1KB)

# Build the MSI.
Write-Host '==> dotnet build installer\Hushwave.wixproj' -ForegroundColor Cyan
$proj = Join-Path $root 'installer\Hushwave.wixproj'
Invoke-Native {
    dotnet build $proj -c Release -nologo -v:minimal -o $out `
        "-p:ProductVersion=$version" "-p:StageDir=$stage" `
        "-p:HasFullModel=$hasFull" "-p:HasLiteModel=$hasLite" "-p:InstalledKB=$kb"
}
if ($LASTEXITCODE -ne 0) { throw 'MSI build failed' }

$msi = Join-Path $out "Hushwave-$version-x64.msi"
if (-not (Test-Path $msi)) { throw "$msi was not produced" }
Write-Host ''
Write-Host "MSI: $msi ($([math]::Round((Get-Item $msi).Length / 1MB, 1)) MB, driver $DriverMode)" -ForegroundColor Green
if ($DriverMode -eq 'TestSigned') {
    Write-Host 'This MSI carries the test-signed driver: install it only on a PC prepared with' -ForegroundColor Yellow
    Write-Host 'tools\enable-test-signing.ps1 (Secure Boot off); elsewhere it rolls back.' -ForegroundColor Yellow
}
Write-Host 'Sign the MSI for distribution: signtool sign /fd sha256 /tr <timestamp-url> /td sha256 /a <msi>'
