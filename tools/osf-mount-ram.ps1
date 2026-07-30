# Elevated-only helper: create OSFMount empty RAM disk and write result file.
# Called with -Verb RunAs. Do not call from non-admin without elevation.
param(
    [char]$Drive = 'R',
    [int]$SizeMB = 512,
    [string]$ResultFile = $(Join-Path $env:LOCALAPPDATA 'ACDF\osf-mount-result.txt')
)

$ErrorActionPreference = 'Continue'
try {
    if (Get-Variable PSStyle -ErrorAction SilentlyContinue) {
        $PSStyle.OutputRendering = 'PlainText'
    }
} catch {}
$env:NO_COLOR = '1'

function Write-Result([int]$Code, [string]$Msg) {
    $dir = Split-Path $ResultFile -Parent
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    @"
exit=$Code
time=$(Get-Date -Format o)
message=$Msg
driveExists=$(Test-Path ('{0}:\' -f $Drive))
"@ | Set-Content -LiteralPath $ResultFile -Encoding utf8
    exit $Code
}

$id = [Security.Principal.WindowsIdentity]::GetCurrent()
$prin = [Security.Principal.WindowsPrincipal]::new($id)
if (-not $prin.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Result 2 'not elevated'
}

$osf = @(
    "${env:ProgramFiles}\OSFMount\OSFMount.com",
    "${env:ProgramFiles(x86)}\OSFMount\OSFMount.com"
) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1

if (-not $osf) {
    Write-Result 3 'OSFMount.com not found'
}

$log = Join-Path $env:LOCALAPPDATA 'ACDF\osf-mount-detail.log'
$lines = New-Object System.Collections.Generic.List[string]
function L([string]$m) { $lines.Add( ("[{0}] {1}" -f (Get-Date -Format 'HH:mm:ss'), $m) ) | Out-Null }

# Ensure kernel driver is installed (winget often drops files without loading osfdisk)
function Invoke-ToolWithLog {
    # Use native call operator & (preserves argv correctly for paths with spaces),
    # NOT Start-Process -ArgumentList (which concatenates and breaks quoting).
    param([string]$Exe, [string[]]$Argv, [string]$Tag)
    $outFile = Join-Path $env:TEMP ("osfdrv-" + [guid]::NewGuid().ToString('n') + ".out.txt")
    try {
        # Suppress psstyle noise; merge stderr into stdout for capture
        $out = & $Exe @Argv 2>&1 |
            ForEach-Object {
                if ($_ -is [System.Management.Automation.ErrorRecord]) { $_.Exception.Message }
                else { "$_" }
            } |
            Tee-Object -FilePath $outFile
        $code = if ($null -ne $LASTEXITCODE) { [int]$LASTEXITCODE } else { 0 }
        L "$Tag exit=$code"
        $joined = ($out -join "`n").Trim()
        if ($joined) {
            L ("$Tag output: " + $joined.Substring(0, [Math]::Min(800, $joined.Length)))
        }
        return $code
    } catch {
        L "$Tag exception: $($_.Exception.Message)"
        return -1
    } finally {
        Remove-Item $outFile -Force -ErrorAction SilentlyContinue
    }
}

function Ensure-OsfDriver {
    $svc = Get-Service -Name 'osfdisk' -ErrorAction SilentlyContinue
    if ($svc -and $svc.Status -eq 'Running') {
        L 'driver service osfdisk already Running'
        return $true
    }
    # Pick best INF by OS build: win10 >= build 22000 (Win11) prefers win10, older uses root
    $infs = @(
        (Join-Path ${env:ProgramFiles} 'OSFMount\win10\osfdisk.inf'),
        (Join-Path ${env:ProgramFiles} 'OSFMount\osfdisk.inf'),
        (Join-Path ${env:ProgramFiles} 'OSFMount\win10old\osfdisk.inf')
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -Unique
    if (-not $infs) {
        L 'ERROR: no osfdisk.inf found under Program Files\OSFMount'
    }
    $addedAny = $false
    foreach ($inf in $infs) {
        $code = Invoke-ToolWithLog 'pnputil.exe' @('/add-driver', $inf, '/install') "pnputil $([System.IO.Path]::GetFileName($inf))"
        if ($code -eq 0) { $addedAny = $true }
    }

    $svc = Get-Service -Name 'osfdisk' -ErrorAction SilentlyContinue
    if ($svc) {
        try {
            if ($svc.Status -ne 'Running') {
                Start-Service -Name 'osfdisk' -ErrorAction Stop
            }
            L "osfdisk service=$($(Get-Service osfdisk).Status)"
            return $true
        } catch {
            L "Start-Service osfdisk failed: $($_.Exception.Message)"
            # fall through to sc create fallback
        }
    } else {
        L 'WARNING: service osfdisk still missing after pnputil — trying sc create fallback'
    }

    # sc create fallback: manually create + start kernel service using bundled sys
    $sysCandidates = @(
        (Join-Path ${env:ProgramFiles} 'OSFMount\win10\osfdisk.sys'),
        (Join-Path ${env:ProgramFiles} 'OSFMount\osfdisk.sys'),
        (Join-Path ${env:ProgramFiles} 'OSFMount\win10old\osfdisk.sys'),
        'C:\Windows\System32\drivers\osfdisk.sys'
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -Unique -First 1

    if ($sysCandidates) {
        $sys = $sysCandidates
        L "sc create fallback using sys: $sys"
        # Ensure sys is in System32\drivers (sc requires it there for kernel service)
        $destSys = 'C:\Windows\System32\drivers\osfdisk.sys'
        if (-not (Test-Path $destSys)) {
            try {
                Copy-Item -LiteralPath $sys -Destination $destSys -Force -ErrorAction Stop
                L "copied $sys -> $destSys"
            } catch {
                L "copy sys failed: $($_.Exception.Message)"
                return $false
            }
        }
        # sc create: cmd.exe /c wrapper is the most reliable way to honor sc's
        # "key= value" syntax (which PS native & call mis-quotes due to embedded space).
        $scLine = "sc.exe create osfdisk type= kernel start= demand binPath= `"$destSys`""
        L "invoking: $scLine"
        $code = Invoke-ToolWithLog 'cmd.exe' @('/c', $scLine) 'sc create'
        if ($code -eq 0) {
            $code = Invoke-ToolWithLog 'sc.exe' @('start', 'osfdisk') 'sc start'
            if ($code -eq 0) {
                L 'osfdisk service created and started via sc'
                return $true
            }
            L "sc start failed exit=$code (may need reboot for first-time kernel driver load)"
        } else {
            L "sc create failed exit=$code"
        }
    } else {
        L 'ERROR: no osfdisk.sys found — OSFMount install appears incomplete, reinstall OSFMount'
    }
    return $false
}

if (-not (Ensure-OsfDriver)) {
    $lines | Set-Content -LiteralPath $log -Encoding utf8 -ErrorAction SilentlyContinue
    Write-Result 5 'osfdisk kernel driver not installed and auto-install failed; see detail log'
}

# Pick free drive letter: preferred then fallbacks
$candidates = @($Drive) + @('R','S','T','V','W','X') | Select-Object -Unique
$letter = $null
foreach ($c in $candidates) {
    $root = '{0}:\' -f $c
    if (-not (Test-Path -LiteralPath $root)) {
        $letter = $c
        break
    } else {
        L "skip occupied $root"
    }
}
if (-not $letter) {
    $lines | Set-Content $log -Encoding utf8
    Write-Result 4 'no free drive letter'
}

$sizes = @([Math]::Max(512, $SizeMB), 512, 1024) | Select-Object -Unique
$mounted = $false
$lastExit = -1

# Diagnostic probes: expose what OSFMount.com actually complains about
L "=== probe 1: empty args (expect usage) ==="
$probe1 = & cmd.exe /c ('"{0}"' -f $osf) 2>&1 | Out-String
L ("probe1 exit=" + $LASTEXITCODE + " out=" + $probe1.Trim().Substring(0, [Math]::Min(200, $probe1.Trim().Length)))
Start-Sleep -Milliseconds 300
L "=== probe 2: -l list (expect empty list or error) ==="
$probe2 = & cmd.exe /c ('"{0}" -l' -f $osf) 2>&1 | Out-String
L ("probe2 exit=" + $LASTEXITCODE + " out=" + $probe2.Trim().Substring(0, [Math]::Min(200, $probe2.Trim().Length)))
Start-Sleep -Milliseconds 300
L "=== probe 3: v3.1 syntax -o format:ntfs with 1G ==="
$probe3 = & cmd.exe /c ('"{0}" -a -t vm -m {1}: -o format:ntfs -s 1G' -f $osf, $letter) 2>&1 | Out-String
L ("probe3 exit=" + $LASTEXITCODE + " out=" + $probe3.Trim().Substring(0, [Math]::Min(400, $probe3.Trim().Length)))
Start-Sleep -Milliseconds 500
if (Test-Path -LiteralPath ('{0}:\' -f $letter)) {
    $mounted = $true
    L "SUCCESS (probe3 1G) drive ${letter}:"
}

foreach ($sz in $sizes) {
    # v3.1+ requires explicit filesystem: -o format:ntfs (bare -o format no longer accepted)
    $argSets = @(
        @('-a', '-t', 'vm', '-s', "${sz}M", '-o', 'format:ntfs', '-m', "${letter}:"),
        @('-a', '-t', 'vm', '-s', "${sz}M", '-o', 'format:fat32', '-m', "${letter}:"),
        @('-a', '-t', 'vm', '-s', "${sz}M", '-m', "${letter}:", '-o', 'format:ntfs'),
        @('-a', '-t', 'vm', '-s', "${sz}M", '-m', "${letter}:", '-o', 'format:fat32')
    )
    foreach ($a in $argSets) {
        $argLine = ($a -join ' ')
        L "try: `"$osf`" $argLine"
        $outFile = Join-Path $env:TEMP ("osf-out-" + [guid]::NewGuid().ToString('n') + ".txt")
        $errFile = Join-Path $env:TEMP ("osf-err-" + [guid]::NewGuid().ToString('n') + ".txt")
        try {
            # cmd /c with the WHOLE command line as a single string token so cmd parses it itself;
            # this avoids PS native & call + 2>&1 redirect that makes OSFMount.com bail with usage.
            $cmdLine = '"{0}" {1}' -f $osf, $argLine
            $p = Start-Process -FilePath 'cmd.exe' -ArgumentList "/c $cmdLine" -Wait -PassThru -WindowStyle Hidden `
                -RedirectStandardOutput $outFile -RedirectStandardError $errFile
            $lastExit = if ($null -ne $p.ExitCode) { [int]$p.ExitCode } else { -1 }
            $so = if (Test-Path $outFile) { (Get-Content $outFile -Raw -ErrorAction SilentlyContinue) } else { '' }
            $se = if (Test-Path $errFile) { (Get-Content $errFile -Raw -ErrorAction SilentlyContinue) } else { '' }
            if ($so) { L ("stdout: " + $so.Trim()) }
            if ($se) { L ("stderr: " + $se.Trim()) }
            L "exit=$lastExit"
        } catch {
            L "exception: $($_.Exception.Message)"
            $lastExit = 1
        } finally {
            Remove-Item $outFile, $errFile -Force -ErrorAction SilentlyContinue
        }
        Start-Sleep -Seconds 2
        if (Test-Path -LiteralPath ('{0}:\' -f $letter)) {
            $mounted = $true
            L "SUCCESS drive ${letter}:"
            break
        }
    }
    if ($mounted) { break }
}

$lines | Set-Content -LiteralPath $log -Encoding utf8

if ($mounted) {
    # expose chosen letter for parent
    @"
exit=0
time=$(Get-Date -Format o)
message=mounted
drive=$letter
driveExists=True
detailLog=$log
"@ | Set-Content -LiteralPath $ResultFile -Encoding utf8
    exit 0
}

Write-Result 1 "OSFMount failed lastExit=$lastExit see $log"