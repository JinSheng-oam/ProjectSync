#Requires -Version 7.0

[CmdletBinding()]
param(
    [ValidateSet('DebugIncremental', 'Debug', 'ReleaseIncremental')]
    [string]$Scope = 'DebugIncremental',
    [switch]$Execute
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$segments = switch ($Scope) {
    'DebugIncremental' { @('src-tauri', 'target', 'debug', 'incremental') }
    'Debug' { @('src-tauri', 'target', 'debug') }
    'ReleaseIncremental' { @('src-tauri', 'target', 'release', 'incremental') }
}

# Refuse links at every level: a relocated cache must be cleaned separately.
$targetPath = [System.IO.Path]::GetFullPath($PSScriptRoot)
$rootItem = Get-Item -LiteralPath $targetPath -Force
if (($rootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
    throw "项目目录是重解析点，已停止：$targetPath"
}
foreach ($segment in $segments) {
    $targetPath = Join-Path $targetPath $segment
    if (-not (Test-Path -LiteralPath $targetPath)) {
        Write-Host "没有需要清理的目录：$targetPath"
        return
    }
    $item = Get-Item -LiteralPath $targetPath -Force
    if (-not $item.PSIsContainer -or ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "路径不是普通目录或包含重解析点，已停止：$targetPath"
    }
}

function Measure-Cache([string]$Path) {
    $pending = [System.Collections.Generic.Stack[string]]::new()
    $pending.Push($Path)
    [long]$bytes = 0
    [long]$files = 0
    while ($pending.Count -gt 0) {
        $directory = $pending.Pop()
        foreach ($entry in [System.IO.Directory]::EnumerateFileSystemEntries($directory)) {
            $attributes = [System.IO.File]::GetAttributes($entry)
            if (($attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "缓存中包含重解析点，未进行清理：$entry"
            }
            if (($attributes -band [System.IO.FileAttributes]::Directory) -ne 0) {
                $pending.Push($entry)
            } else {
                $bytes += [System.IO.FileInfo]::new($entry).Length
                $files++
            }
        }
    }
    return @{ Bytes = $bytes; Files = $files }
}

Write-Host "正在统计 $Scope，请稍候…"
$measurement = Measure-Cache -Path $targetPath
Write-Host "目标目录：$targetPath"
Write-Host ("文件：{0:N0} 个；逻辑大小：{1:N2} GiB（硬链接可能重复计数）" -f $measurement.Files, ($measurement.Bytes / 1GB))
Write-Host '清理后下次构建需要重新编译；发布安装包和同步数据不在此范围。'

if (-not $Execute) {
    Write-Host "当前仅预览。确认需要清理时运行：pwsh -NoProfile -File .\clean-build-cache.ps1 -Scope $Scope -Execute"
    return
}

function Assert-NoRustBuild {
    $running = @(Get-Process -Name cargo, rustc -ErrorAction SilentlyContinue)
    if ($running.Count -gt 0) {
        throw '检测到 Cargo 或 Rust 编译进程。请先关闭所有构建和开发运行，再重试；未删除任何文件。'
    }
}
Assert-NoRustBuild
if ((Read-Host '输入 DELETE 永久清理上述目录，其他输入取消') -cne 'DELETE') {
    Write-Host '已取消，未删除任何文件。'
    return
}

# Recheck after confirmation, including every descendant, before deleting.
foreach ($segment in @($PSScriptRoot) + $segments) {
    if ($segment -eq $PSScriptRoot) { $checked = [System.IO.Path]::GetFullPath($PSScriptRoot) }
    else { $checked = Join-Path $checked $segment }
    $item = Get-Item -LiteralPath $checked -Force
    if (-not $item.PSIsContainer -or ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "路径发生变化或包含重解析点，已停止：$checked"
    }
}
$null = Measure-Cache -Path $targetPath
Assert-NoRustBuild
Remove-Item -LiteralPath $targetPath -Recurse -Force -ErrorAction Stop
if (Test-Path -LiteralPath $targetPath) { throw "目录仍然存在，请检查权限：$targetPath" }
Write-Host "已清理：$targetPath"
