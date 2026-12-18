<#
.SYNOPSIS
    Writes THIRD-PARTY-NOTICES.txt for the files the installer ships:
    every Rust crate linked into hushwave.exe and hushwave-driver.exe
    (normal dependencies for x86_64-pc-windows-msvc, from `cargo tree`)
    with its licence texts, plus the Microsoft Public License of the driver
    sample that Hushwave Mic is derived from.

    Identical licence texts are written once, followed by the crates that
    use them. Crates are read from the local cargo registry, so run a
    cargo build first.

.PARAMETER Out
    Output file (UTF-8).
#>
param([Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent

$saved = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
$json = & cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc `
    --manifest-path (Join-Path $root 'Cargo.toml') 2>$null
$ErrorActionPreference = $saved
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$meta = ($json -join "`n") | ConvertFrom-Json

# The crates actually linked: `cargo tree` applies the real feature resolver
# (cargo metadata's graph also lists optional dependencies of enabled
# features on other platforms/back-ends). Normal edges only: no build or
# dev dependencies.
$ErrorActionPreference = 'Continue'
$tree = & cargo tree --manifest-path (Join-Path $root 'Cargo.toml') --locked `
    -p hushwave-app -p hushwave-engine -e normal --target x86_64-pc-windows-msvc `
    --prefix none --format '{p}' 2>$null
$ErrorActionPreference = $saved
if ($LASTEXITCODE -ne 0) { throw 'cargo tree failed' }
$linked = @{}
foreach ($line in $tree) {
    if ($line -match '^(\S+) v(\S+)') { $linked["$($Matches[1]) $($Matches[2])"] = $true }
}

# Third-party crates only (workspace members have no registry source).
$crates = $meta.packages |
    Where-Object { $null -ne $_.source -and $linked.ContainsKey("$($_.name) $($_.version)") } |
    Sort-Object name, version

$licenceFile = '^(licen[cs]e|copying|notice|copyright)([-._].*)?$'
$texts = [ordered]@{}   # normalised text -> list of "name version"
$noText = New-Object System.Collections.Generic.List[string]
foreach ($c in $crates) {
    $dir = Split-Path $c.manifest_path -Parent
    $files = @(Get-ChildItem -LiteralPath $dir -File | Where-Object { $_.Name -match $licenceFile })
    $sub = Join-Path $dir 'LICENSES'
    if (Test-Path -LiteralPath $sub) { $files += @(Get-ChildItem -LiteralPath $sub -File) }
    $label = "$($c.name) $($c.version) ($($c.license))"
    if ($files.Count -eq 0) { $noText.Add($label); continue }
    foreach ($f in ($files | Sort-Object Name)) {
        $t = ([IO.File]::ReadAllText($f.FullName) -replace "`r`n", "`n").Trim()
        if ($t.Length -eq 0) { continue }
        if (-not $texts.Contains($t)) { $texts[$t] = New-Object System.Collections.Generic.List[string] }
        if (-not $texts[$t].Contains($label)) { $texts[$t].Add($label) }
    }
}

$sb = New-Object System.Text.StringBuilder
$rule = '=' * 78
[void]$sb.AppendLine('Hushwave - third-party notices')
[void]$sb.AppendLine($rule)
[void]$sb.AppendLine('')
[void]$sb.AppendLine('Hushwave includes the software listed below. Each component is used under')
[void]$sb.AppendLine('the licence(s) reproduced in this file.')
[void]$sb.AppendLine('')
[void]$sb.AppendLine($rule)
[void]$sb.AppendLine('Hushwave Mic driver (hushwavemic.sys)')
[void]$sb.AppendLine('Derived from the Microsoft "Simple Audio Sample" (Windows-driver-samples),')
[void]$sb.AppendLine('used under the Microsoft Public License (MS-PL):')
[void]$sb.AppendLine($rule)
[void]$sb.AppendLine(([IO.File]::ReadAllText((Join-Path $root 'driver\LICENSE-MS-PL.txt')) -replace "`r`n", "`n").Trim())
[void]$sb.AppendLine('')
[void]$sb.AppendLine($rule)
[void]$sb.AppendLine("Rust crates ($($crates.Count))")
[void]$sb.AppendLine($rule)
foreach ($c in $crates) {
    $where = if ($c.repository) { " - $($c.repository)" } else { '' }
    [void]$sb.AppendLine("$($c.name) $($c.version): $($c.license)$where")
}
foreach ($t in $texts.Keys) {
    [void]$sb.AppendLine('')
    [void]$sb.AppendLine($rule)
    [void]$sb.AppendLine('Used by: ' + ($texts[$t] -join ', '))
    [void]$sb.AppendLine($rule)
    [void]$sb.AppendLine($t)
}
if ($noText.Count -gt 0) {
    [void]$sb.AppendLine('')
    [void]$sb.AppendLine($rule)
    [void]$sb.AppendLine('Crates without a licence file in their package (licence by SPDX expression above):')
    [void]$sb.AppendLine(($noText -join "`n"))
}
$text = $sb.ToString() -replace "`r?`n", "`r`n"
[IO.File]::WriteAllText($Out, $text, (New-Object System.Text.UTF8Encoding($true)))
Write-Host "Third-party notices: $($crates.Count) crates, $($texts.Count) distinct licence texts -> $Out"
