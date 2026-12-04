param(
    [string]$Version = "",
    [string]$Toolchain = "",
    [switch]$SkipBuild,
    [switch]$SkipInstaller
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$CargoToml = Join-Path $RepoRoot "Cargo.toml"

if ([string]::IsNullOrWhiteSpace($Version)) {
    $tomlText = Get-Content -Raw -Encoding UTF8 $CargoToml
    if ($tomlText -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        $Version = "0.9.0"
    }
}
$CleanVersion = $Version.TrimStart('v', 'V')

Write-Host "==> Linux.do Desktop Windows 打包脚本 (版本: v$CleanVersion)"

if (-not $SkipBuild) {
    Write-Host "==> 编译 Release 二进制..."
    if ([string]::IsNullOrWhiteSpace($Toolchain)) {
        & cargo build --manifest-path $CargoToml --release -p linuxdo-desktop
    } else {
        & cargo "+$Toolchain" build --manifest-path $CargoToml --release -p linuxdo-desktop
    }
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release 失败（退出码 $LASTEXITCODE）"
    }
}

$ExePath = Join-Path $RepoRoot "target\release\linuxdo-desktop.exe"
if (-not (Test-Path $ExePath)) {
    throw "未找到 Release 可执行文件: $ExePath"
}

$DistRoot = Join-Path $RepoRoot "dist"
$PortableDir = Join-Path $DistRoot "portable"
if (Test-Path $PortableDir) {
    Remove-Item -Recurse -Force $PortableDir
}
New-Item -ItemType Directory -Force -Path $DistRoot | Out-Null
New-Item -ItemType Directory -Force -Path $PortableDir | Out-Null

Copy-Item -Force $ExePath (Join-Path $PortableDir "linuxdo-desktop.exe")

$ReadmePath = Join-Path $RepoRoot "README.md"
if (Test-Path $ReadmePath) {
    Copy-Item -Force $ReadmePath (Join-Path $PortableDir "README.md")
}
$LicensePath = Join-Path $RepoRoot "LICENSE"
if (Test-Path $LicensePath) {
    Copy-Item -Force $LicensePath (Join-Path $PortableDir "LICENSE")
}

$PortableZip = Join-Path $DistRoot "linuxdo-desktop-v$CleanVersion-windows-x64-portable.zip"
if (Test-Path $PortableZip) {
    Remove-Item -Force $PortableZip
}
Write-Host "==> 生成便携版压缩包: $PortableZip"
Compress-Archive -Path (Join-Path $PortableDir "*") -DestinationPath $PortableZip -CompressionLevel Optimal

$Artifacts = @($PortableZip)

if (-not $SkipInstaller) {
    $IssScript = Join-Path $RepoRoot "packaging\windows\linuxdo-desktop.iss"
    $IsccCandidates = @(
        (Get-Command "ISCC.exe" -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -ErrorAction SilentlyContinue),
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe"
    ) | Where-Object { $_ -and (Test-Path $_) }

    $IsccPath = $IsccCandidates | Select-Object -First 1
    if ($IsccPath -and (Test-Path $IssScript)) {
        Write-Host "==> 检测到 Inno Setup ($IsccPath)，开始编译安装程序..."
        & $IsccPath "/DMyAppVersion=$CleanVersion" "/DDistDir=$PortableDir" $IssScript
        if ($LASTEXITCODE -ne 0) {
            throw "ISCC.exe 编译安装程序失败（退出码 $LASTEXITCODE）"
        }
        $SetupExe = Join-Path $DistRoot "linuxdo-desktop-v$CleanVersion-windows-x64-setup.exe"
        if (Test-Path $SetupExe) {
            $Artifacts += $SetupExe
        }
    } else {
        Write-Warning "未检测到 ISCC.exe（Inno Setup 6），已跳过安装程序编译，仅输出便携版 ZIP。"
    }
}

$SumsPath = Join-Path $DistRoot "SHA256SUMS.txt"
$SumLines = foreach ($file in $Artifacts) {
    $hash = (Get-FileHash -Algorithm SHA256 -Path $file).Hash.ToLowerInvariant()
    $name = [System.IO.Path]::GetFileName($file)
    "$hash  $name"
}
[System.IO.File]::WriteAllLines($SumsPath, $SumLines, [System.Text.UTF8Encoding]::new($false))
Write-Host "==> 打包完成，校验清单已写入: $SumsPath"
$SumLines | ForEach-Object { Write-Host "    $_" }
