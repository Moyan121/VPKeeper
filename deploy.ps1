# VPKeeper 一键发布：测试 -> 编译 release -> 复制到 dist -> 上传腾讯云 COS
#
# 用法（在项目根目录）：
#   .\deploy.ps1            测试 + 编译 + 上传，输出固定下载链接
#   .\deploy.ps1 -SkipTests 跳过单元测试
#   .\deploy.ps1 -NoUpload  只构建并更新 dist\VPKeeper.exe，不上传
#   .\deploy.ps1 -NoBuild   不重新编译，直接上传已有的 dist\VPKeeper.exe
#   .\deploy.ps1 -Notes "本次更新说明"   同时写入 latest.json 的更新说明
#
# 发布时会同时上传 latest.json（版本号 / 下载地址 / SHA-256），供应用内「检查更新」使用。
#
# 配置放在同目录 deploy.local.json（见 deploy.local.example.json，已加入 .gitignore）。
param(
    [switch]$SkipTests,
    [switch]$NoUpload,
    [switch]$NoBuild,
    [string]$Notes = ''
)

$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $Root

function Fail([string]$msg) {
    Write-Host "[失败] $msg" -ForegroundColor Red
    exit 1
}

# ---- 1. 读取上传配置 ----
$cfgPath = Join-Path $Root 'deploy.local.json'
$cfg = $null
if (Test-Path $cfgPath) {
    try {
        $cfg = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
    } catch {
        Fail "deploy.local.json 不是合法的 JSON：$($_.Exception.Message)"
    }
} elseif (-not $NoUpload) {
    Fail '缺少 deploy.local.json：请复制 deploy.local.example.json 为 deploy.local.json，并填入腾讯云 COS 的 secret_id / secret_key / bucket / region'
}

# ---- 2. 构建 ----
$distDir = Join-Path $Root 'dist'
$distExe = Join-Path $distDir 'VPKeeper.exe'
$uploadExe = $distExe

if (-not $NoBuild) {
    $cargo = (Get-Command cargo -ErrorAction SilentlyContinue).Source
    if (-not $cargo) {
        $candidate = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
        if (Test-Path $candidate) { $cargo = $candidate } else { Fail '找不到 cargo，请先安装 Rust 工具链' }
    }

    if (-not $SkipTests) {
        Write-Host '==> cargo test' -ForegroundColor Cyan
        & $cargo test -q
        if ($LASTEXITCODE -ne 0) { Fail '测试未通过，已中止发布' }
    }

    Write-Host '==> cargo build --release' -ForegroundColor Cyan
    & $cargo build --release
    if ($LASTEXITCODE -ne 0) { Fail '编译失败' }

    $srcExe = Join-Path $Root 'target\release\vpkeeper.exe'
    if (-not (Test-Path $srcExe)) { Fail '找不到 target\release\vpkeeper.exe' }
    if (-not (Test-Path $distDir)) { New-Item -ItemType Directory -Path $distDir | Out-Null }
    try {
        Copy-Item -LiteralPath $srcExe -Destination $distExe -Force
    } catch {
        if ($NoUpload) {
            Fail "无法写入 dist\VPKeeper.exe（VPKeeper 正在运行，请先关闭再重试）。详情：$($_.Exception.Message)"
        }
        Write-Host '[警告] dist\VPKeeper.exe 正在运行，无法覆盖；本次改为直接上传新编译的 exe（想让 dist 也更新，关闭 VPKeeper 后再发布一次）' -ForegroundColor Yellow
        $uploadExe = $srcExe
    }
}

if (-not (Test-Path $uploadExe)) { Fail '找不到可上传的 VPKeeper.exe，请去掉 -NoBuild 构建一次' }
$size = (Get-Item -LiteralPath $uploadExe).Length
Write-Host ("==> 上传文件  {0}  {1:N0} 字节" -f (Split-Path -Leaf $uploadExe), $size) -ForegroundColor Cyan

if ($NoUpload) {
    Write-Host '已跳过上传（-NoUpload）' -ForegroundColor Yellow
    exit 0
}

# ---- 3. 上传腾讯云 COS ----
$coscli = Join-Path $Root '.tools\coscli.exe'
if (-not (Test-Path $coscli)) { Fail '缺少 .tools\coscli.exe（腾讯云 COS 命令行工具）' }

$bucket = [string]$cfg.bucket
$region = [string]$cfg.region
$key = 'VPKeeper.exe'
if ($cfg.PSObject.Properties.Name -contains 'object_key' -and $cfg.object_key) { $key = [string]$cfg.object_key }
if (-not $bucket -or -not $region -or -not $cfg.secret_id -or -not $cfg.secret_key) {
    Fail 'deploy.local.json 缺少 secret_id / secret_key / bucket / region'
}

$endpoint = "cos.$region.myqcloud.com"
$url = "https://$bucket.$endpoint/$key"
Write-Host "==> 上传到 cos://$bucket/$key ($endpoint)" -ForegroundColor Cyan

& $coscli cp $uploadExe "cos://$bucket/$key" `
    -e $endpoint `
    -i ([string]$cfg.secret_id) `
    -k ([string]$cfg.secret_key) `
    --meta 'Cache-Control:no-cache' `
    --acl public-read `
    --init-skip `
    --disable-log `
    --process-log=false `
    --fail-output=false
if ($LASTEXITCODE -ne 0) {
    Fail '上传失败：检查 deploy.local.json 的 secret_id / secret_key / bucket / region 是否正确，以及网络是否可达腾讯云 COS'
}

# ---- 4. 验证公开链接（失败只提示，不影响退出码）----
try {
    $resp = Invoke-WebRequest -Uri $url -Method Head -UseBasicParsing -TimeoutSec 15
    if ($resp.StatusCode -eq 200) {
        Write-Host '==> 链接验证通过（HTTP 200）' -ForegroundColor Cyan
    } else {
        Write-Host "==> 链接返回 HTTP $($resp.StatusCode)，请检查存储桶访问权限是否为「公有读私有写」" -ForegroundColor Yellow
    }
} catch {
    Write-Host "==> 链接验证失败（$($_.Exception.Message)）；如果刚建桶，请确认访问权限为「公有读私有写」" -ForegroundColor Yellow
}

# ---- 5. 生成并上传更新清单 latest.json（应用内「检查更新」读取）----
$cargoTomlPath = Join-Path $Root 'Cargo.toml'
$version = ''
if (Test-Path $cargoTomlPath) {
    $match = [regex]::Match((Get-Content -LiteralPath $cargoTomlPath -Raw), '(?m)^\s*version\s*=\s*"([^"]+)"')
    if ($match.Success) { $version = $match.Groups[1].Value }
}
if (-not $version) { Fail '无法从 Cargo.toml 读取版本号' }

$sha256 = (Get-FileHash -LiteralPath $uploadExe -Algorithm SHA256).Hash.ToLower()
$manifest = [ordered]@{
    version = $version
    url     = $url
    sha256  = $sha256
    size    = $size
    date    = (Get-Date -Format 'yyyy-MM-dd')
}
if ($Notes) { $manifest.notes = $Notes }
$manifestPath = Join-Path $distDir 'latest.json'
$manifestJson = ($manifest | ConvertTo-Json -Depth 3) + "`n"
[System.IO.File]::WriteAllText($manifestPath, $manifestJson, (New-Object System.Text.UTF8Encoding($false)))
$manifestKey = 'latest.json'
$manifestUrl = "https://$bucket.$endpoint/$manifestKey"
Write-Host "==> 上传更新清单 latest.json（版本 $version）" -ForegroundColor Cyan
& $coscli cp $manifestPath "cos://$bucket/$manifestKey" `
    -e $endpoint `
    -i ([string]$cfg.secret_id) `
    -k ([string]$cfg.secret_key) `
    --meta 'Cache-Control:no-cache' `
    --acl public-read `
    --init-skip `
    --disable-log `
    --process-log=false `
    --fail-output=false
if ($LASTEXITCODE -ne 0) { Fail '上传 latest.json 失败，请检查网络与 COS 配置' }
try {
    $mresp = Invoke-WebRequest -Uri $manifestUrl -UseBasicParsing -TimeoutSec 15
    if ($mresp.StatusCode -eq 200 -and $mresp.Content -match [regex]::Escape($version)) {
        Write-Host '==> 更新清单验证通过（HTTP 200，版本一致）' -ForegroundColor Cyan
    } else {
        Write-Host "==> 更新清单返回异常（HTTP $($mresp.StatusCode)），请检查 $manifestUrl" -ForegroundColor Yellow
    }
} catch {
    Write-Host "==> 更新清单验证失败（$($_.Exception.Message)）：$manifestUrl" -ForegroundColor Yellow
}

Write-Host ''
Write-Host '发布完成，固定下载链接：' -ForegroundColor Green
Write-Host "  $url"
Write-Host '更新清单（应用内检查更新）：' -ForegroundColor Green
Write-Host "  $manifestUrl"
