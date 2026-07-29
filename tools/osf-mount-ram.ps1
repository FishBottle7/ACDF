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
function L([string]$m) { $lines.Add("[{0}] {1}" -f (Get-Date -Format 'HH:mm:ss'), $m) | Out-Null }

# Ensure kernel driver is installed (winget often drops files without loading osfdisk)
function Ensure-OsfDriver {
    $svc = Get-Service -Name 'osfdisk' -ErrorAction SilentlyContinue
    if ($svc -and $svc.Status -eq 'Running') {
        L 'driver service osfdisk already Running'
        return $true
    }
    $infs = @(
        (Join-Path ${env:ProgramFiles} 'OSFMount\win10\osfdisk.inf'),
        (Join-Path ${env:ProgramFiles} 'OSFMount\osfdisk.inf'),
        (Join-Path ${env:ProgramFiles} 'OSFMount\win10old\osfdisk.inf')
    ) | Where-Object { Test-Path -LiteralPath $_ }
    foreach ($inf in $infs) {
        L "pnputil add-driver $inf"
        $p = Start-Process -FilePath 'pnputil.exe' -ArgumentList @('/add-driver', $inf, '/install') -Wait -PassThru -WindowStyle Hidden
        L "pnputil exit=$($p.ExitCode)"
    }
    # Try start service if present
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
        }
    } else {
        L 'WARNING: service osfdisk still missing after pnputil — reboot may be required after first driver install'
    }
    # Also try sc create if sys exists but service missing
    $sysCandidates = @(
        (Join-Path ${env:ProgramFiles} 'OSFMount\OSFMount.sys'),
        (Join-Path ${env:ProgramFiles} 'OSFMount\win10\osfdisk.sys'),
        'C:\Windows\System32\drivers\osfdisk.sys'
    ) | Where-Object { Test-Path $_ }
    foreach ($sys in $sysCandidates) {
        L "found sys $sys"
    }
    return [bool]$svc
}

$null = Ensure-OsfDriver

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

foreach ($sz in $sizes) {
    # Official Readme: osfmount -a -t vm -m "F:" -o format -s 1G
    $argSets = @(
        @('-a', '-t', 'vm', '-s', "${sz}M", '-o', 'format', '-m', "${letter}:"),
        @('-a', '-t', 'vm', '-s', "${sz}M", '-o', 'format,logical', '-m', "${letter}:"),
        @('-a', '-t', 'vm', '-s', "${sz}M", '-m', "${letter}:", '-o', 'format')
    )
    foreach ($a in $argSets) {
        $argLine = ($a -join ' ')
        L "try: `"$osf`" $argLine"
        $outFile = Join-Path $env:TEMP ("osf-out-" + [guid]::NewGuid().ToString('n') + ".txt")
        $errFile = Join-Path $env:TEMP ("osf-err-" + [guid]::NewGuid().ToString('n') + ".txt")
        try {
            # cmd.exe preserves argv better for .com tools than PS Start-Process arrays sometimes
            $cmdLine = '"{0}" {1}' -f $osf, $argLine
            $p = Start-Process -FilePath 'cmd.exe' -ArgumentList @('/c', $cmdLine) -Wait -PassThru -WindowStyle Hidden `
                -RedirectStandardOutput $outFile -RedirectStandardError $errFile
            $lastExit = if ($null -ne $p.ExitCode) { [int]$p.ExitCode } else { -1 }
            $so = if (Test-Path $outFile) { (Get-Content $outFile -Raw -ErrorAction SilentlyContinue) } else { '' }
            $se = if (Test-Path $errFile) { (Get-Content $errFile -Raw -ErrorAction SilentlyContinue) } else { '' }
            if ($so) { L ("stdout: " + $so.Trim().Substring(0, [Math]::Min(500, $so.Trim().Length))) }
            if ($se) { L ("stderr: " + $se.Trim().Substring(0, [Math]::Min(500, $se.Trim().Length))) }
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