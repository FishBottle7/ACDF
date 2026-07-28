# ACDF Codex launcher: unlock logs → run real codex → (daemon auto-locks on exit)
# Install: Install.ps1 will PATH-shim or copy next to npm codex.
# Manual:
#   $env:Path = "D:\codes\Opensource\AgentSearch\DiskWatch\tools;" + $env:Path
#   codex-acdf   # or rename/shim as preferred

[CmdletBinding()]
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$CodexArgs
)

$ErrorActionPreference = 'Stop'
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

# 1) Unlock before start (daemon or local restore via acdf-gui path not needed)
$unlock = Send-Acdf '{"cmd":"codex_unlock"}'
if (-not $unlock) {
    Write-Warning "ACDF daemon offline — starting codex without unlock (if logs shielded, codex may fail)"
} else {
    Write-Host "ACDF: logs unlocked for Codex" -ForegroundColor DarkGray
}

# 2) Find real codex (avoid recursion if this script is named codex)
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
    throw "Cannot find @openai/codex binary under %APPDATA%\npm"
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
    # Daemon codex_auto_guard will hard-shield after grace; nudge lock if online
    $null = Send-Acdf '{"cmd":"codex_lock"}'
}

exit $code
