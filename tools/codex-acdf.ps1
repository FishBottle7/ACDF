# ACDF Codex launcher:
#   1) Ensure logs store (RAM disk / Dir) so reboot doesn't drop links back to SSD
#   2) run real codex
#
#   pwsh -File tools\codex-acdf.ps1 -- <codex args>

[CmdletBinding()]
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$CodexArgs
)

$ErrorActionPreference = 'Stop'
$toolsDir = $PSScriptRoot
$ramScript = Join-Path $toolsDir 'codex-logs-ram.ps1'

# 0) Ensure logs backend (prefs/marker present)
$prefs = Join-Path $env:LOCALAPPDATA 'ACDF\codex-logs-ram.json'
$marker = Join-Path $env:USERPROFILE '.codex\.acdf-logs-on-ram'
if ((Test-Path -LiteralPath $ramScript) -and ((Test-Path -LiteralPath $prefs) -or (Test-Path -LiteralPath $marker))) {
    try {
        & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript -Ensure 2>$null | Out-Host
    } catch {
        Write-Warning "codex-logs-ram -Ensure failed: $($_.Exception.Message)"
    }
}

# 1) Find real codex
$real = $null
$candidates = @(
    (Join-Path $env:APPDATA 'npm\node_modules\@openai\codex\bin\codex.js'),
    (Join-Path $env:APPDATA 'npm\node_modules\@openai\codex\bin\codex.exe')
)
foreach ($p in $candidates) {
    if (Test-Path -LiteralPath $p) { $real = $p; break }
}
if (-not $real) {
    $cmd = Get-Command codex.cmd -ErrorAction SilentlyContinue
    if ($cmd) { $real = $cmd.Source }
}
if (-not $real) {
    throw "Cannot find @openai/codex under %APPDATA%\npm"
}

$node = (Get-Command node -ErrorAction SilentlyContinue).Source
if (-not $node) { $node = 'node' }

if ($real.EndsWith('.js')) {
    & $node $real @CodexArgs
    exit $LASTEXITCODE
} else {
    & $real @CodexArgs
    exit $LASTEXITCODE
}
