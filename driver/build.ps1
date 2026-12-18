<#
.SYNOPSIS
    Builds the Hushwave Mic driver package (hushwavemic.sys/.inf/.cat).

.PARAMETER Mode
    TestSigned  - signs with the WDK test certificate (personal use; needs
                  test-signing mode, see tools\enable-test-signing.ps1).
    Production  - leaves the package unsigned and also produces
                  out\Production\hushwavemic.cab for submission to the
                  Microsoft Partner Center (attestation signing, EV cert).

.PARAMETER Platform
    x64 (default) or ARM64.
#>
param(
    [ValidateSet('TestSigned', 'Production')]
    [string]$Mode = 'TestSigned',
    [ValidateSet('x64', 'ARM64')]
    [string]$Platform = 'x64'
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot

# --- Locate MSBuild ---------------------------------------------------------
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path $vswhere)) { throw 'Visual Studio 2022 not found. Run tools\setup-dev.ps1 first.' }
# Use the MSBuild that matches the build machine (Bin\amd64 or Bin\arm64):
# the WDK NuGet build tasks (InfVerif, ApiValidator) load host-native tools,
# and the package has no x86 versions of them, so the 32-bit Bin\MSBuild.exe
# fails in the INF verification step.
$hostArch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'amd64' }
$msbuild = & $vswhere -latest -products * -requires Microsoft.Component.MSBuild -find "MSBuild\**\Bin\$hostArch\MSBuild.exe" | Select-Object -First 1
if (-not $msbuild) { throw 'MSBuild not found. Run tools\setup-dev.ps1 first.' }
$vcTargets = Join-Path (Split-Path (Split-Path (Split-Path (Split-Path $msbuild)))) 'Microsoft\VC'
if (-not (Get-ChildItem -Path $vcTargets -Recurse -Directory `
          -Filter 'WindowsKernelModeDriver10.0' -ErrorAction SilentlyContinue | Select-Object -First 1)) {
    throw 'The Windows Driver Kit component of Visual Studio is missing. Run tools\setup-dev.ps1 (elevated).'
}

# --- WDK / SDK NuGet packages -----------------------------------------------
$nuget = (Get-Command nuget.exe -ErrorAction SilentlyContinue).Source
if (-not $nuget) {
    $tools = Join-Path $here '.tools'
    New-Item -ItemType Directory -Force -Path $tools | Out-Null
    $nuget = Join-Path $tools 'nuget.exe'
    if (-not (Test-Path $nuget)) {
        Write-Host '==> downloading nuget.exe'
        Invoke-WebRequest -Uri 'https://dist.nuget.org/win-x86-commandline/latest/nuget.exe' -OutFile $nuget
    }
}
Write-Host '==> nuget restore (WDK + SDK packages)' -ForegroundColor Cyan
& $nuget restore (Join-Path $here 'packages.config') -PackagesDirectory (Join-Path $here 'packages') -NonInteractive
if ($LASTEXITCODE -ne 0) { throw 'nuget restore failed' }

# --- Test certificate -------------------------------------------------------
# Our own self-signed certificate, re-created when its private key is gone
# (the WDK would keep choosing its own certificate even without a key). It is
# not added to any trust store here: tools\enable-test-signing.ps1 does that
# on a test PC.
$certArgs = @()
if ($Mode -eq 'TestSigned') {
    $subject = 'CN=Hushwave Test Driver Signing'
    $usable = {
        param($c)
        try {
            $key = [Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($c)
            $null -ne $key -and $key.SignData([byte[]](1, 2, 3), 'SHA256',
                [Security.Cryptography.RSASignaturePadding]::Pkcs1).Length -gt 0
        }
        catch { $false }
    }
    $cert = Get-ChildItem Cert:\CurrentUser\My |
            Where-Object { $_.Subject -eq $subject -and $_.NotAfter -gt (Get-Date).AddMonths(1) -and (& $usable $_) } |
            Select-Object -First 1
    if (-not $cert) {
        Write-Host '==> creating a test-signing certificate' -ForegroundColor Cyan
        $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject $subject -KeyAlgorithm RSA -KeyLength 2048 `
            -HashAlgorithm SHA256 -NotAfter (Get-Date).AddYears(5) -CertStoreLocation Cert:\CurrentUser\My
    }
    $certArgs = @("/p:TestCertificate=$($cert.Thumbprint)")
}

# --- Build ------------------------------------------------------------------
$signMode = if ($Mode -eq 'TestSigned') { 'TestSign' } else { 'Off' }
Write-Host "==> msbuild Release|$Platform (SignMode=$signMode)" -ForegroundColor Cyan
# /nodeReuse:false: lingering MSBuild nodes would block later Visual Studio
# Installer runs ("VS processes running").
& $msbuild (Join-Path $here 'HushwaveMic.sln') /m /nodeReuse:false /nologo /verbosity:minimal `
    /p:Configuration=Release /p:Platform=$Platform /p:SignMode=$signMode /p:RunCodeAnalysis=false @certArgs
if ($LASTEXITCODE -ne 0) { throw 'msbuild failed' }

# --- Collect the package ----------------------------------------------------
$inf = Get-ChildItem -Path (Join-Path $here $Platform) -Recurse -Filter 'hushwavemic.inf' |
       Where-Object { Test-Path (Join-Path $_.DirectoryName 'hushwavemic.cat') } |
       Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $inf) { throw 'Built package (hushwavemic.inf + .cat) not found' }

$out = Join-Path $here "out\$Mode"
New-Item -ItemType Directory -Force -Path $out | Out-Null
foreach ($f in 'hushwavemic.sys', 'hushwavemic.inf', 'hushwavemic.cat') {
    Copy-Item (Join-Path $inf.DirectoryName $f) $out -Force
}
$pdb = Get-ChildItem -Path (Join-Path $here 'Source\Main') -Recurse -Filter 'hushwavemic.pdb' -ErrorAction SilentlyContinue |
       Sort-Object LastWriteTime -Descending | Select-Object -First 1
if ($pdb) { Copy-Item $pdb.FullName $out -Force }

if ($Mode -eq 'Production') {
    # CAB for Partner Center attestation signing. The CAB itself must be
    # signed with the company's EV certificate before upload:
    #   signtool sign /fd sha256 /tr http://timestamp.digicert.com /td sha256 /a hushwavemic.cab
    $ddf = Join-Path $out 'hushwavemic.ddf'
    @"
.OPTION EXPLICIT
.Set CabinetFileCountThreshold=0
.Set FolderFileCountThreshold=0
.Set FolderSizeThreshold=0
.Set MaxCabinetSize=0
.Set MaxDiskFileCount=0
.Set MaxDiskSize=0
.Set CompressionType=MSZIP
.Set Cabinet=on
.Set Compress=on
.Set CabinetNameTemplate=hushwavemic.cab
.Set DiskDirectory1=$out
.Set DestinationDir=HushwaveMic
$out\hushwavemic.inf
$out\hushwavemic.sys
"@ | Set-Content -Path $ddf -Encoding ASCII
    if ($pdb) { Add-Content -Path $ddf -Value "$out\hushwavemic.pdb" -Encoding ASCII }
    Push-Location $out
    try {
        & makecab.exe /F $ddf | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'makecab failed' }
    }
    finally {
        Remove-Item $ddf, 'setup.inf', 'setup.rpt' -ErrorAction SilentlyContinue
        Pop-Location
    }
    Write-Host "Attestation CAB: $out\hushwavemic.cab (sign it with your EV certificate, then upload)" -ForegroundColor Green
}

Write-Host "Driver package: $out" -ForegroundColor Green
exit 0
