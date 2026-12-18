<#
.SYNOPSIS
    Creates training\.venv with PyTorch (CUDA) and the training packages.
    Training only; nothing here is shipped with the app.

.NOTES
    Needs an NVIDIA GPU with a current driver. Installs Python 3.12 with
    winget if no Python 3.10-3.13 is found. Run from any PowerShell (no admin
    needed unless Python must be installed).
#>
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$train = Join-Path $root 'training'
$venv = Join-Path $train '.venv'

function Find-Python {
    foreach ($v in '3.12', '3.13', '3.11', '3.10') {
        $exe = & py "-$v" -c "import sys; print(sys.executable)" 2>$null
        if ($LASTEXITCODE -eq 0 -and $exe) { return $exe.Trim() }
    }
    return $null
}

$py = $null
if (Get-Command py -ErrorAction SilentlyContinue) { $py = Find-Python }
if (-not $py) {
    Write-Host '==> installing Python 3.12' -ForegroundColor Cyan
    winget install --id Python.Python.3.12 --exact --source winget --accept-package-agreements --accept-source-agreements
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
    $py = Find-Python
    if (-not $py) { throw 'Python 3.10-3.13 not found after install; open a new terminal and re-run.' }
}

if (-not (Test-Path $venv)) {
    Write-Host "==> creating $venv" -ForegroundColor Cyan
    & $py -m venv $venv
}
$vpy = Join-Path $venv 'Scripts\python.exe'
& $vpy -m pip install --upgrade pip | Out-Null

# Try the newest CUDA builds first; keep the first one that sees the GPU.
$ok = $false
foreach ($cu in 'cu130', 'cu128', 'cu126') {
    Write-Host "==> trying PyTorch $cu" -ForegroundColor Cyan
    & $vpy -m pip install --upgrade torch --index-url "https://download.pytorch.org/whl/$cu"
    if ($LASTEXITCODE -ne 0) { continue }
    $has = & $vpy -c "import torch; print(torch.cuda.is_available())"
    if ($has -eq 'True') { $ok = $true; break }
}
if (-not $ok) { throw 'No CUDA-enabled PyTorch could use the GPU. Update the NVIDIA driver and re-run.' }

& $vpy -m pip install -r (Join-Path $train 'requirements.txt')
if ($LASTEXITCODE -ne 0) { throw 'pip install -r requirements.txt failed' }
& $vpy -c "import torch; print('PyTorch', torch.__version__, 'GPU:', torch.cuda.get_device_name(0))"

Write-Host ''
Write-Host 'Training environment ready. Next (from the training folder):' -ForegroundColor Green
Write-Host '  .venv\Scripts\python scripts\smoke_train.py' -ForegroundColor Green
