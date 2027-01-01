# VPKeeper 一键发布到 GitHub Releases：测试 -> 编译 release -> 复制到 dist -> 创建/更新 Release 并上传 VPKeeper.exe 与 latest.json
#
# 用法（在项目根目录）：
#   $env:GITHUB_TOKEN = "ghp_xxx"; .\deploy-github.ps1
#   .\deploy-github.ps1 -SkipTests -Notes "本次更新说明"
#   .\deploy-github.ps1 -NoBuild -Notes "只重传附件"
#
# Token：GitHub → Settings → Developer settings → Personal access tokens (classic)，勾选 repo 权限。
# 只接受环境变量或 -Token 传入，不写入任何文件。
param(
    [switch]$SkipTests,
    [switch]$NoBuild,
    [switch]$NoUpload,
    [string]$Notes = '',
    [string]$Token = '',
    [string]$Owner = 'Moyan121',
    [string]$Repo = 'VPKeeper'
)

$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $Root

function Fail([string]$msg) {
    Write-Host "[失败] $msg" -ForegroundColor Red
    exit 1
}

# 让 GitHub API 调用绕开本机代理（如设置了代理请自行调整）
try { [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 } catch {}

$token = if ($Token) { $Token } else { $env:GITHUB_TOKEN }
if (-not $NoUpload -and -not $token) {
    Fail '缺少 GitHub Token：请设置环境变量 GITHUB_TOKEN（需 repo 权限）后重试'
}

# ---- 1. 构建 ----
$distDir = Join-Path $Root 'dist'
$distExe = Join-Path $distDir 'VPKeeper.exe'
New-Item -ItemType Directory -Force -Path $distDir | Out-Null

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
    if ($LASTEXITCODE -ne 0) { Fail 'cargo build --release 失败' }
    $built = Join-Path $Root 'target\release\vpkeeper.exe'
    try {
        Copy-Item -LiteralPath $built -Destination $distExe -Force
    } catch {
        Write-Host "[提示] 无法覆盖 dist\VPKeeper.exe（可能正在运行），改为直接上传 target\release\vpkeeper.exe" -ForegroundColor Yellow
        $distExe = $built
    }
    if (-not $NoUpload) {
        # 用带图标资源的构建覆盖 dist 方便下次直接分发
    }
}

if (-not (Test-Path $distExe)) { Fail "找不到可发布的 exe：$distExe" }
if ($NoUpload) {
    Write-Host "已构建：$distExe" -ForegroundColor Green
    exit 0
}

# ---- 2. 版本与校验值 ----
$toml = Get-Content -LiteralPath (Join-Path $Root 'Cargo.toml') -Raw -Encoding UTF8
$m = [regex]::Match($toml, '(?m)^version\s*=\s*"([^"]+)"')
if (-not $m.Success) { Fail '无法从 Cargo.toml 读取版本号' }
$version = $m.Groups[1].Value
$sha = (Get-FileHash -LiteralPath $distExe -Algorithm SHA256).Hash.ToLower()
$size = (Get-Item -LiteralPath $distExe).Length
$downloadUrl = "https://github.com/$Owner/$Repo/releases/latest/download/VPKeeper.exe"
$manifestUrl = "https://github.com/$Owner/$Repo/releases/latest/download/latest.json"

$manifest = [ordered]@{
    version = $version
    url     = $downloadUrl
    sha256  = $sha
    size    = $size
    date    = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd')
}
if ($Notes) { $manifest['notes'] = $Notes }
$manifestPath = Join-Path $distDir 'latest.json'
$manifestJson = $manifest | ConvertTo-Json -Depth 4
[IO.File]::WriteAllText($manifestPath, $manifestJson, (New-Object System.Text.UTF8Encoding($false)))

Write-Host "版本 v$version  sha256 $sha  size $size" -ForegroundColor Cyan

# ---- 3. 发布到 GitHub Release ----
$base = "https://api.github.com/repos/$Owner/$Repo"
$headers = @{
    Authorization          = "Bearer $token"
    Accept                 = 'application/vnd.github+json'
    'User-Agent'           = 'VPKeeper-deploy'
    'X-GitHub-Api-Version' = '2022-11-28'
}

function Api([string]$method, [string]$url, $body = $null) {
    $p = @{ Method = $method; Uri = $url; Headers = $headers; TimeoutSec = 60 }
    if ($null -ne $body) {
        $p['Body'] = ($body | ConvertTo-Json -Depth 6 -Compress)
        $p['ContentType'] = 'application/json; charset=utf-8'
    }
    Invoke-RestMethod @p
}

$tag = "v$version"
Write-Host "==> 查找/创建 Release $tag" -ForegroundColor Cyan
$release = $null
try {
    $release = Api 'GET' "$base/releases/tags/$tag"
} catch {
    $release = Api 'POST' "$base/releases" @{
        tag_name         = $tag
        target_commitish = 'main'
        name             = "VPKeeper v$version"
        body             = if ($Notes) { $Notes } else { "VPKeeper v$version" }
        draft            = $false
        prerelease       = $false
    }
}
$releaseId = $release.id
if (-not $releaseId) { Fail '无法获取 Release id' }

# 删除同名旧附件（同名覆盖）
foreach ($asset in @($release.assets)) {
    if ($asset.name -in @('VPKeeper.exe', 'latest.json')) {
        try { Api 'DELETE' "$base/releases/assets/$($asset.id)" | Out-Null } catch {}
    }
}

function UploadAsset([string]$path, [string]$name, [string]$contentType) {
    Write-Host "==> 上传 $name ($([math]::Round((Get-Item -LiteralPath $path).Length / 1MB, 2)) MB)" -ForegroundColor Cyan
    $uploadBase = if ($release.upload_url) { $release.upload_url } else { "https://uploads.github.com/repos/$Owner/$Repo/releases/$releaseId/assets{?name,label}" }
    $uploadUrl = ($uploadBase -replace '\{.*$', '') + "?name=$name"
    $h = @{
        Authorization = "Bearer $token"
        Accept        = 'application/vnd.github+json'
        'User-Agent'  = 'VPKeeper-deploy'
    }
    for ($i = 1; $i -le 3; $i++) {
        try {
            $bytes = [IO.File]::ReadAllBytes($path)
            Invoke-RestMethod -Method Post -Uri $uploadUrl -Headers $h -ContentType $contentType -Body $bytes -TimeoutSec 300 | Out-Null
            return
        } catch {
            if ($i -eq 3) { throw }
            Write-Host "[重试 $i] $($_.Exception.Message)" -ForegroundColor Yellow
            Start-Sleep -Seconds 3
        }
    }
}

UploadAsset $distExe 'VPKeeper.exe' 'application/octet-stream'
UploadAsset $manifestPath 'latest.json' 'application/json'

# ---- 4. 校验 ----
Write-Host '==> 校验远端' -ForegroundColor Cyan
$check = Invoke-RestMethod -Uri $manifestUrl -Headers @{ 'Cache-Control' = 'no-cache' } -TimeoutSec 60
if ($check.version -ne $version) { Fail "远端 latest.json 版本为 $($check.version)，期望 $version" }
Write-Host "[完成] v$version 已发布" -ForegroundColor Green
Write-Host "下载链接: $downloadUrl"
Write-Host "更新清单: $manifestUrl"
