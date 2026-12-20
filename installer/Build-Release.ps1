[CmdletBinding()]
param()

# Release build without local paths: user profile and project folder are remapped
# so that panic messages and debug strings in the EXE do not reveal the build machine.
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$profileDir = $env:USERPROFILE.TrimEnd('\')
$flags = @(
    '-C', 'target-feature=+crt-static',
    '-C', 'link-arg=/STACK:8000000',
    "--remap-path-prefix=$profileDir=~",
    "--remap-path-prefix=$project=filex"
)
# The variable replaces rustflags from .cargo/config.toml, so those flags are repeated above.
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
Push-Location -LiteralPath $project
try {
    $ErrorActionPreference = 'Continue'  # cargo writes progress to stderr
    cargo build --release 2>&1 | ForEach-Object { "$_" }
    $ErrorActionPreference = 'Stop'
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE." }
} finally {
    Pop-Location
}
Copy-Item -LiteralPath (Join-Path $project 'target\release\filex.exe') -Destination (Join-Path $project 'FilEx.exe') -Force
Get-Item -LiteralPath (Join-Path $project 'FilEx.exe') | Select-Object Name, Length
