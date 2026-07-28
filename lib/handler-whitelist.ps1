# ACDF protocol handler
# whitelist?proc=NAME
# kill?pid=N&name=PROC  — requires name match before Stop-Process

param(
    [Parameter(Mandatory = $true)]
    [string]$Uri
)

$ErrorActionPreference = 'Stop'
try {
    $modPath = Join-Path (Split-Path $PSScriptRoot -Parent) 'DiskWatch.psm1'
    Import-Module $modPath -Force
    Init-DiskWatch | Out-Null

    $logDir = Join-Path $env:LOCALAPPDATA 'ACDF'
    if (-not (Test-Path $logDir)) { New-Item -ItemType Directory -Path $logDir -Force | Out-Null }
    Start-Transcript -Path (Join-Path $logDir 'handler-trace.log') -Force | Out-Null

    function Send-OkToast {
        param([string]$Title, [string]$Msg)
        try {
            Import-Module BurntToast -ErrorAction Stop
            $children = @((New-BTText -Text $Title), (New-BTText -Text $Msg))
            $bind = New-BTBinding -Children $children
            $vis = New-BTVisual -BindingGeneric $bind
            $hdr = New-BTHeader -Id 'ACDF' -Title 'ACDF'
            Submit-BTNotification -Content (New-BTContent -Visual $vis -Header $hdr)
        } catch { Write-Host "toast: $($_.Exception.Message)" }
    }

    function Normalize-ProcName([string]$n) {
        ($n -replace '\.exe$','' -replace '[^\w\.\-]','').ToLowerInvariant()
    }

    if ($Uri -match '^(diskwatch|acdf)://whitelist/?\?proc=(.+)$') {
        $name = [System.Uri]::UnescapeDataString($matches[2])
        $name = Normalize-ProcName $name
        if ($name) {
            Add-Whitelist -Name $name
            Write-Host "ADD-WHITELIST: $name"
            Send-OkToast -Title "白名单" -Msg "已加入 $name"
        }
    } elseif ($Uri -match '^(diskwatch|acdf)://kill/?\?') {
        # Parse query: pid= & name=
        $q = ($Uri -split '\?',2)[1]
        $pidVal = $null
        $expectName = $null
        foreach ($pair in ($q -split '&')) {
            $kv = $pair -split '=',2
            if ($kv.Count -lt 2) { continue }
            $k = $kv[0].ToLowerInvariant()
            $v = [System.Uri]::UnescapeDataString($kv[1])
            if ($k -eq 'pid') { $pidVal = $v }
            if ($k -eq 'name') { $expectName = Normalize-ProcName $v }
        }
        if (-not $pidVal -or $pidVal -notmatch '^\d+$') {
            Send-OkToast -Title "杀进程" -Msg "缺少有效 PID"
        } else {
            $procId = [int]$pidVal
            if ($procId -le 0 -or $procId -eq $PID) {
                Send-OkToast -Title "杀进程" -Msg "拒绝该 PID"
            } else {
                $p = Get-Process -Id $procId -ErrorAction SilentlyContinue
                if (-not $expectName) {
                    Send-OkToast -Title "杀进程" -Msg "已拒绝：必须带进程名 (pid+name)，禁止仅 PID"
                } elseif (-not $p) {
                    Send-OkToast -Title "杀进程" -Msg "PID $procId 已不存在"
                } else {
                    $actual = Normalize-ProcName $p.Name
                    if ($actual -ne $expectName) {
                        Write-Host "KILL refused: expected=$expectName actual=$actual pid=$procId"
                        Send-OkToast -Title "杀进程" -Msg "已取消：现为 $actual，告警时为 $expectName"
                    } else {
                        try {
                            Stop-Process -Id $procId -Force -ErrorAction Stop
                            Write-Host "KILL ok pid=$procId name=$actual"
                            Send-OkToast -Title "杀进程" -Msg "已结束 $actual ($procId)"
                        } catch {
                            Send-OkToast -Title "杀进程" -Msg "失败: $($_.Exception.Message)"
                        }
                    }
                }
            }
        }
    } else {
        Write-Host "unknown uri: $Uri"
    }
    Stop-Transcript | Out-Null
} catch {
    Write-Host "handler error: $($_.Exception.Message)"
    try { Stop-Transcript | Out-Null } catch {}
}
