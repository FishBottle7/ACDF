# ACDF Codex launcher:
#   1) Ensure logs store (RAM disk / Dir) so reboot doesn't drop links back to SSD
#   2) IPC codex_unlock (hard shield off)
#   3) run real codex
#   4) do NOT lock if other codex still running (refcount left to daemon when fixed)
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
$ipc = '127.0.0.1'
$port = 17865

function Send-Acdf([string]$json) {
    try {
        $c = [System.Net.Sockets.TcpClient]::new()
        $c.ReceiveTimeout = 3000
        $c.SendTimeout = 3000
        $c.Connect($ipc, $port)
        $s = $c.GetStream()
        $w = [System.IO.StreamWriter]::new($s)
        $w.NewLine = "`n"
        $w.AutoFlush = $true
        $w.WriteLine($json)
        $r = [System.IO.StreamReader]::new($s)
        $line = $r.ReadLine()
        $c.Close()
        return $line
    } catch {
        return $null
    }
}

function Test-AnyCodex {
    try {
        foreach ($p in (Get-CimInstance Win32_Process -ErrorAction Stop)) {
            $n = $p.Name.ToLowerInvariant()
            if ($n -eq 'codex.exe' -or $n -eq 'codex') { return $true }
            if ($n -eq 'node.exe' -or $n -eq 'node') {
                $c = [string]$p.CommandLine
                if ($c -match '@openai\\codex|codex\\bin\\codex|codex\.js') { return $true }
            }
        }
    } catch {}
    return $false
}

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

# 1) Unlock before start
$unlock = Send-Acdf '{"cmd":"codex_unlock"}'
if (-not $unlock) {
    Write-Warning "ACDF daemon offline — starting codex without unlock (if logs shielded, codex may fail)"
} else {
    Write-Host "ACDF: logs unlocked for Codex" -ForegroundColor DarkGray
}

# 2) Find real codex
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

try {
    if ($real.EndsWith('.js')) {
        & $node $real @CodexArgs
        $code = $LASTEXITCODE
    } else {
        & $real @CodexArgs
        $code = $LASTEXITCODE
    }
} finally {
    # Only nudge lock when no other codex remains (multi-window safe-ish)
    Start-Sleep -Milliseconds 400
    if (-not (Test-AnyCodex)) {
        $null = Send-Acdf '{"cmd":"codex_lock"}'
    } else {
        Write-Host "ACDF: other Codex still running — skip lock" -ForegroundColor DarkGray
    }
}

exit $code
