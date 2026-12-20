[CmdletBinding()]
param([switch]$SkipBuild)

# Builds FilEx.exe without local paths and packages FilEx-Setup.exe with Inno Setup.
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path

$compiler = @(
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 7\ISCC.exe'),
    (Join-Path $env:ProgramFiles 'Inno Setup 7\ISCC.exe'),
    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 7\ISCC.exe'),
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe')
) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $compiler) { throw 'Inno Setup was not found. Install it from https://jrsoftware.org/inno-setup' }

$version = [regex]::Match((Get-Content -LiteralPath (Join-Path $project 'Cargo.toml') -Raw), '(?m)^version = "(\d+\.\d+\.\d+)"').Groups[1].Value
if (-not $version) { throw 'The FilEx version could not be read from Cargo.toml.' }

if (-not $SkipBuild) { & (Join-Path $PSScriptRoot 'Build-Release.ps1') | Out-Host }

& $compiler "/DVersion=$version" "/DProject=$project" (Join-Path $PSScriptRoot 'FilEx.iss')
if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed with exit code $LASTEXITCODE." }
Get-Item -LiteralPath (Join-Path $project 'FilEx-Setup.exe') | Select-Object Name, Length
