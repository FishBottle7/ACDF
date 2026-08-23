# ACDF 一键安装引导 (下载最新 Release -> 解压 -> 启动安装向导)
#
# 用法:
#   irm https://raw.githubusercontent.com/FishBottle7/ACDF/master/get.ps1 | iex
# 带参数 (例如关闭 ETW):
#   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/FishBottle7/ACDF/master/get.ps1))) -NoEtwDisk

[CmdletBinding()]
param(
    [string]$Tag = 'latest',
    [string]$Destination = (Join-Path $env:LOCALAPPDATA 'Programs\ACDF'),
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$InstallArgs
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try {
    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {}

$repo = 'FishBottle7/ACDF'

# 1) 解析版本号 (API 被限流时退回 releases/latest 的重定向地址)
if ($Tag -eq 'latest') {
    Write-Host "查询最新版本..." -ForegroundColor Cyan
    try {
        $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/latest" -UseBasicParsing
        $Tag = $rel.tag_name
    } catch {
        $req = [Net.HttpWebRequest]::Create("https://github.com/$repo/releases/latest")
        $req.AllowAutoRedirect = $false
        $req.Timeout = 15000
        $resp = $req.GetResponse()
        $Tag = $resp.Headers['Location'].Split('/')[-1]
        $resp.Close()
    }
}
if (-not $Tag) { throw '无法确定版本号' }

# 2) 下载发布包
$name = "ACDF-$Tag-windows-x64.zip"
$url = "https://github.com/$repo/releases/download/$Tag/$name"
$tmpZip = Join-Path ([IO.Path]::GetTempPath()) $name
Write-Host "下载 $name ..." -ForegroundColor Cyan
Invoke-WebRequest -Uri $url -OutFile $tmpZip -UseBasicParsing

# 3) 解压到安装目录 (保留仓库布局, Install.ps1 按相对路径找二进制)
$tmpDir = Join-Path ([IO.Path]::GetTempPath()) ('ACDF-' + [Guid]::NewGuid().ToString('N'))
Expand-Archive -LiteralPath $tmpZip -DestinationPath $tmpDir -Force
Remove-Item -LiteralPath $tmpZip -Force

$src = Join-Path $tmpDir 'ACDF'
if (-not (Test-Path -LiteralPath $src)) { $src = $tmpDir }

New-Item -ItemType Directory -Force -Path $Destination | Out-Null
Copy-Item -Path (Join-Path $src '*') -Destination $Destination -Recurse -Force
Remove-Item -LiteralPath $tmpDir -Recurse -Force

# 4) 启动安装向导 (当前是 Windows PowerShell 时转交 pwsh)
$installer = Join-Path $Destination 'Install.ps1'
if ($PSVersionTable.PSVersion.Major -ge 6) {
    & $installer @InstallArgs
} elseif (Get-Command pwsh -ErrorAction SilentlyContinue) {
    & pwsh -NoProfile -ExecutionPolicy Bypass -File $installer @InstallArgs
} else {
    throw '需要 PowerShell 7 (pwsh) 才能完成安装'
}

Write-Host ""
Write-Host "安装目录: $Destination"
Write-Host "卸载:     pwsh -File `"$installer`" -Uninstall"
Write-Host "升级:     重新运行本命令即可覆盖更新"
