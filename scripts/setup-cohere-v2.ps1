$ErrorActionPreference = 'Stop'
# setup-ffmpeg.ps1 has already imported the x64 MSVC environment.
$cohereRoot = & python -I (Join-Path $PSScriptRoot 'cohere_v2.py')
if ($LASTEXITCODE -ne 0) { throw 'Cohere-v2 source provisioning failed.' }
$env:KINEWRIGHT_COHERE_V2_DIR = "$cohereRoot".Trim()
$env:Path = "$(Join-Path $env:KINEWRIGHT_COHERE_V2_DIR 'bin');$env:Path"
Write-Host "Cohere-v2 root: $env:KINEWRIGHT_COHERE_V2_DIR"
