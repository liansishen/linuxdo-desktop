param(
    [Parameter(Mandatory = $true)]
    [string]$Version,
    [string]$ChangelogPath = "CHANGELOG.md",
    [string]$ChecksumsPath = "dist\SHA256SUMS.txt",
    [string]$OutputPath = "dist\RELEASE_NOTES.md"
)

$ErrorActionPreference = "Stop"

$CleanVersion = $Version.Trim().TrimStart('v', 'V')
if ([string]::IsNullOrWhiteSpace($CleanVersion)) {
    throw "无效的版本号参数: $Version"
}

$Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$SectionBody = ""

if (Test-Path $ChangelogPath) {
    $Content = [System.IO.File]::ReadAllText($ChangelogPath, $Utf8NoBom)
    $Normalized = $Content -replace "`r`n", "`n"
    $EscapedVersion = [regex]::Escape($CleanVersion)
    $Pattern = "(?ms)^##\s+\[$EscapedVersion\][^\n]*\n(.*?)(?=^##\s+\[|\z)"
    $Match = [regex]::Match($Normalized, $Pattern)
    if ($Match.Success) {
        $SectionBody = $Match.Groups[1].Value.Trim()
        # 若段落末尾紧邻参考链接定义（如 [0.9.0]: https://...），则剥离以保持 Release 正文整洁
        $SectionBody = ($SectionBody -replace "(?ms)\n+\[[^\]]+\]:\s*https?://\S+.*$", "").Trim()
    }
}

if ([string]::IsNullOrWhiteSpace($SectionBody)) {
    $SectionBody = @"
### Linux.do Desktop v$CleanVersion

本版本包含桌面端功能迭代、稳定性优化及安全性修复。详见仓库内的 `CHANGELOG.md` 与提交历史。
"@.Trim()
}

$Builder = [System.Text.StringBuilder]::new()
[void]$Builder.Append($SectionBody)

if (-not [string]::IsNullOrWhiteSpace($ChecksumsPath) -and (Test-Path $ChecksumsPath)) {
    $ChecksumLines = [System.IO.File]::ReadAllLines($ChecksumsPath, $Utf8NoBom) |
        Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    if ($ChecksumLines.Count -gt 0) {
        [void]$Builder.Append("`n`n### 校验和（SHA-256）`n`n``````text`n")
        [void]$Builder.Append(($ChecksumLines -join "`n"))
        [void]$Builder.Append("`n``````")
    }
}

$ParentDir = Split-Path -Parent $OutputPath
if (-not [string]::IsNullOrWhiteSpace($ParentDir) -and -not (Test-Path $ParentDir)) {
    New-Item -ItemType Directory -Force -Path $ParentDir | Out-Null
}

$FinalText = ($Builder.ToString().TrimEnd() -replace "`r?`n", "`n") + "`n"
[System.IO.File]::WriteAllText($OutputPath, $FinalText, $Utf8NoBom)
Write-Host "==> 已生成 Release 发布日志 (v$CleanVersion): $OutputPath"
