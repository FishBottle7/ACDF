# ACDF protocol handler
# whitelist?proc=NAME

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
    } else {
        Write-Host "unknown uri: $Uri"
    }
    Stop-Transcript | Out-Null
} catch {
    Write-Host "handler error: $($_.Exception.Message)"
    try { Stop-Transcript | Out-Null } catch {}
}
