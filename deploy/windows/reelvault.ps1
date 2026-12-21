<#
.SYNOPSIS
  在 Windows 上一键检测环境、询问/自动安装缺失工具（支持普通用户免管理员权限）、
  自动构建前端与 Rust 后端并原生运行 ReelVault，或注册为登录后自动启动的后台任务。

.EXAMPLE
  .\deploy\windows\start.cmd                                  # 检测 -> 缺失时询问安装 -> 自动构建 -> 启动
  .\deploy\windows\start.cmd -AutoInstall                     # 缺失依赖时自动以普通用户权限安装（免确认）
  .\deploy\windows\start.cmd -DataDir D:\ReelVault            # 指定数据目录
  .\deploy\windows\start.cmd -Port 34124                      # 指定端口
  .\deploy\windows\start.cmd -LocalNoAuth                     # 仅本机回环免登录模式
  .\deploy\windows\start.cmd -Rebuild                         # 强制重新编译前端与后端
  .\deploy\windows\start.cmd -CheckOnly                       # 仅执行环境/构建诊断，不安装也不启动
  .\deploy\windows\start.cmd -Install -DataDir D:\ReelVault   # 登录后自动在后台运行
  .\deploy\windows\start.cmd -Uninstall                       # 停止并删除后台任务

  其他配置（如 REELVAULT_WORKERS、REELVAULT_LOCAL_NO_AUTH、REELVAULT_FFMPEG）可写在
  数据目录的 reelvault.env 中，每行一个 NAME=value。
#>
param(
    [string]$DataDir = (Join-Path $env:USERPROFILE "ReelVault"),
    [int]$Port = 34123,
    [switch]$Install,
    [switch]$Uninstall,
    [switch]$Background,
    [switch]$Rebuild,
    [switch]$CheckOnly,
    [switch]$LocalNoAuth,
    [switch]$AutoInstall
)

$ErrorActionPreference = "Stop"

try {
    [Console]::InputEncoding = New-Object System.Text.UTF8Encoding $false
    [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
} catch { }
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch { }

$TaskName = "ReelVault"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$ServerDir = Join-Path $Root "server"
$FrontendDir = Join-Path $Root "frontend"
$ToolsDir = Join-Path $env:LOCALAPPDATA "ReelVault\tools"
$DataDir = [System.IO.Path]::GetFullPath($DataDir)
$Log = Join-Path $DataDir "reelvault.log"
$MinRustVersion = [Version]"1.85.0"
$MinNodeVersion = [Version]"20.19.0"

# ------------------------------------------------------------------ helpers

function Write-Step([string]$Tag, [string]$Message) {
    if (-not $Background) {
        Write-Host "[$Tag] $Message" -ForegroundColor Cyan
    }
}

function Write-Ok([string]$Message) {
    if (-not $Background) {
        Write-Host "  [OK] $Message" -ForegroundColor Green
    }
}

function Write-Warn([string]$Message) {
    if ($Background) {
        try { Add-Content -Encoding UTF8 -Path $Log -Value "[WARN] $Message" } catch { }
    } else {
        Write-Host "  [提示] $Message" -ForegroundColor Yellow
    }
}

function Test-CanPrompt {
    if ($Background -or $CheckOnly) { return $false }
    if ($AutoInstall) { return $true }
    try {
        if (-not [Environment]::UserInteractive) { return $false }
        if ([Console]::IsInputRedirected) { return $false }
        return $true
    } catch {
        return $false
    }
}

function Confirm-Action([string]$Question) {
    if ($AutoInstall) {
        Write-Host "  -> [自动安装] $Question -> 是" -ForegroundColor Yellow
        return $true
    }
    if (-not (Test-CanPrompt)) { return $false }
    Write-Host ""
    $ans = Read-Host "  $Question [Y/n]"
    if ([string]::IsNullOrWhiteSpace($ans)) { return $true }
    return ($ans.Trim() -match '^(y|yes|是)$')
}

function Select-Option([string]$Title, [string[]]$Options, [int]$DefaultIndex = 1) {
    if ($AutoInstall) {
        Write-Host "  -> [自动安装] $Title -> 选择 [$DefaultIndex]" -ForegroundColor Yellow
        return $DefaultIndex
    }
    if (-not (Test-CanPrompt)) { return 0 }
    Write-Host ""
    Write-Host "  $Title" -ForegroundColor Yellow
    for ($i = 0; $i -lt $Options.Count; $i++) {
        Write-Host "    [$($i + 1)] $($Options[$i])"
    }
    $ans = Read-Host "  请输入序号 [默认 $DefaultIndex]"
    if ([string]::IsNullOrWhiteSpace($ans)) { return $DefaultIndex }
    $parsed = 0
    if ([int]::TryParse($ans.Trim(), [ref]$parsed) -and $parsed -ge 1 -and $parsed -le $Options.Count) {
        return $parsed
    }
    return 0
}

function Test-LaunchedFromExplorer {
    if ($Background -or $CheckOnly -or $Install -or $Uninstall) { return $false }
    try {
        $me = Get-CimInstance Win32_Process -Filter "ProcessId = $PID" -ErrorAction SilentlyContinue
        if (-not $me) { return $false }
        $parent = Get-CimInstance Win32_Process -Filter "ProcessId = $($me.ParentProcessId)" -ErrorAction SilentlyContinue
        if (-not $parent) { return $false }
        if ($parent.Name -ieq "explorer.exe") { return $true }
        if ($parent.Name -ieq "cmd.exe") {
            $grand = Get-CimInstance Win32_Process -Filter "ProcessId = $($parent.ParentProcessId)" -ErrorAction SilentlyContinue
            if ($grand -and $grand.Name -ieq "explorer.exe") { return $true }
        }
    } catch { }
    return $false
}

function Fail([string]$Title, [string[]]$Details = @(), [string[]]$Actions = @()) {
    $lines = New-Object System.Collections.Generic.List[string]
    $lines.Add("")
    $lines.Add("============================================================")
    $lines.Add("启动失败：$Title")
    $lines.Add("============================================================")
    foreach ($d in $Details) {
        if ($d) { $lines.Add("  原因：$d") }
    }
    if ($Actions.Count -gt 0) {
        $lines.Add("")
        $lines.Add("解决步骤：")
        $idx = 1
        foreach ($a in $Actions) {
            if ($a) {
                $lines.Add("  $idx. $a")
                $idx++
            }
        }
    }
    $lines.Add("")
    $text = $lines -join [Environment]::NewLine

    if ($Background) {
        try {
            if (-not (Test-PathSafe $DataDir)) { New-Item -ItemType Directory -Force -Path $DataDir | Out-Null }
            Add-Content -Encoding UTF8 -Path $Log -Value $text
        } catch { }
    }
    Write-Host $text -ForegroundColor Red
    if (Test-LaunchedFromExplorer) {
        try { Read-Host "按回车键关闭窗口" | Out-Null } catch { }
    }
    exit 1
}

function Test-PathSafe([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) { return $false }
    try {
        return [bool](Test-Path -LiteralPath $Path -ErrorAction SilentlyContinue)
    } catch {
        return $false
    }
}

function Prepend-PathDir([string]$Dir) {
    if (-not (Test-PathSafe $Dir)) { return }
    $clean = (Resolve-Path -LiteralPath $Dir).Path
    $parts = @($env:PATH -split ';' | Where-Object { $_ -and ($_ -ine $clean) })
    $env:PATH = (@($clean) + $parts) -join ';'
}

function Refresh-ProcessPath {
    $segments = New-Object System.Collections.Generic.List[string]
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)

    $addDir = {
        param([string]$Dir, [bool]$RequireExists)
        if ([string]::IsNullOrWhiteSpace($Dir)) { return }
        $clean = $Dir.Trim().Trim('"')
        if (-not $clean) { return }
        if ($RequireExists -and -not (Test-PathSafe $clean)) { return }
        if ($seen.Add($clean)) {
            $segments.Add($clean)
        }
    }

    # Portable user-space tools managed by this script take priority when present.
    foreach ($portable in @(
        (Join-Path $ToolsDir "node"),
        (Join-Path $ToolsDir "mingw64\bin"),
        (Join-Path $env:USERPROFILE ".cargo\bin")
    )) {
        & $addDir $portable $true
    }

    foreach ($p in ($env:PATH -split ';')) { & $addDir $p $false }
    foreach ($scope in @("User", "Machine")) {
        try {
            $regPath = [Environment]::GetEnvironmentVariable("Path", $scope)
            if ($regPath) {
                foreach ($p in ($regPath -split ';')) { & $addDir $p $false }
            }
        } catch { }
    }
    foreach ($extra in @(
        (Join-Path $env:ProgramFiles "nodejs"),
        (Join-Path $env:LOCALAPPDATA "Microsoft\WinGet\Links"),
        (Join-Path $env:ProgramData "chocolatey\bin")
    )) {
        & $addDir $extra $true
    }

    $env:PATH = ($segments -join ';')
}

function Resolve-Tool([string]$Name, [string]$ConfiguredPath, [string[]]$WingetPackageGlobs = @()) {
    if (-not [string]::IsNullOrWhiteSpace($ConfiguredPath)) {
        if (Test-PathSafe $ConfiguredPath) {
            return (Resolve-Path -LiteralPath $ConfiguredPath).Path
        }
        $cmd = Get-Command $ConfiguredPath -ErrorAction SilentlyContinue
        if ($cmd) { return $cmd.Source }
        return $null
    }

    $found = Get-Command $Name -ErrorAction SilentlyContinue
    if ($found) { return $found.Source }

    # Fallback: scan WinGet Packages directory in case links haven't refreshed yet.
    $wingetRoot = Join-Path $env:LOCALAPPDATA "Microsoft\WinGet\Packages"
    if ((Test-PathSafe $wingetRoot) -and $WingetPackageGlobs.Count -gt 0) {
        foreach ($glob in $WingetPackageGlobs) {
            $pkgs = Get-ChildItem -LiteralPath $wingetRoot -Directory -Filter $glob -ErrorAction SilentlyContinue
            foreach ($pkg in $pkgs) {
                $exe = Get-ChildItem -LiteralPath $pkg.FullName -Recurse -File -Filter "$Name.exe" -ErrorAction SilentlyContinue |
                    Select-Object -First 1
                if ($exe) { return $exe.FullName }
            }
        }
    }
    return $null
}

function Invoke-NativeCommand([string]$FilePath, [string[]]$Arguments, [string]$WorkingDirectory, [switch]$CaptureOutput) {
    $prevAction = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    Push-Location $WorkingDirectory
    try {
        if ($CaptureOutput) {
            $output = & $FilePath @Arguments 2>&1 | Out-String
            return @{ ExitCode = $LASTEXITCODE; Output = $output }
        } else {
            & $FilePath @Arguments
            return @{ ExitCode = $LASTEXITCODE; Output = "" }
        }
    } finally {
        Pop-Location
        $ErrorActionPreference = $prevAction
    }
}

function Download-File([string]$Url, [string]$OutFile) {
    $prevProgress = $ProgressPreference
    $ProgressPreference = "SilentlyContinue"
    try {
        Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $OutFile
    } finally {
        $ProgressPreference = $prevProgress
    }
}

function Install-WingetPackage([string]$PackageId, [string]$DisplayName, [string[]]$ExtraArgs = @()) {
    $winget = Resolve-Tool -Name "winget" -ConfiguredPath ""
    if (-not $winget) {
        Write-Warn "未检测到 winget，无法自动安装 $DisplayName。"
        return $false
    }
    Write-Host "  -> 正在通过 winget 安装 $DisplayName（$PackageId）..." -ForegroundColor Yellow
    $args = @("install", "--id", $PackageId, "-e", "--accept-source-agreements", "--accept-package-agreements") + $ExtraArgs
    $res = Invoke-NativeCommand -FilePath $winget -Arguments $args -WorkingDirectory $Root
    Refresh-ProcessPath
    return ($res.ExitCode -eq 0)
}

function Install-PortableNodeJs {
    $arch = if ($env:PROCESSOR_ARCHITECTURE -ieq "ARM64") { "arm64" } else { "x64" }
    Write-Host "  -> 正在查询 Node.js LTS 便携版（win-$arch，无需管理员权限）..." -ForegroundColor Yellow
    try {
        $prevProgress = $ProgressPreference
        $ProgressPreference = "SilentlyContinue"
        try {
            $indexJson = (Invoke-WebRequest -UseBasicParsing -Uri "https://nodejs.org/dist/index.json").Content
        } finally {
            $ProgressPreference = $prevProgress
        }
        $releases = $indexJson | ConvertFrom-Json
        $chosen = $null
        foreach ($rel in $releases) {
            if ($rel.lts -and $rel.lts -ne $false) {
                $ver = Parse-SemVer ([string]$rel.version)
                if ($ver -and $ver -ge $MinNodeVersion) {
                    $chosen = $rel
                    break
                }
            }
        }
        if (-not $chosen) {
            Write-Warn "未能在 nodejs.org 找到 >= v$MinNodeVersion 的 LTS 版本。"
            return $false
        }
        $verTag = [string]$chosen.version
        $zipName = "node-$verTag-win-$arch.zip"
        $url = "https://nodejs.org/dist/$verTag/$zipName"
        $tmpZip = Join-Path $env:TEMP ("rv-$zipName")
        $tmpExtract = Join-Path $env:TEMP ("rv-node-extract-" + [guid]::NewGuid().ToString("n"))
        $nodeDest = Join-Path $ToolsDir "node"

        Write-Host "  -> 正在下载 $url ..." -ForegroundColor Yellow
        Download-File -Url $url -OutFile $tmpZip

        Write-Host "  -> 正在解压到 $nodeDest ..." -ForegroundColor Yellow
        $prevProgress = $ProgressPreference
        $ProgressPreference = "SilentlyContinue"
        try {
            Expand-Archive -LiteralPath $tmpZip -DestinationPath $tmpExtract -Force
        } finally {
            $ProgressPreference = $prevProgress
        }

        $extractedDir = Get-ChildItem -LiteralPath $tmpExtract -Directory | Select-Object -First 1
        if (-not $extractedDir) { return $false }

        New-Item -ItemType Directory -Force -Path $ToolsDir | Out-Null
        if (Test-PathSafe $nodeDest) { Remove-Item -LiteralPath $nodeDest -Recurse -Force }
        Move-Item -LiteralPath $extractedDir.FullName -Destination $nodeDest
        Remove-Item -LiteralPath $tmpZip -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $tmpExtract -Recurse -Force -ErrorAction SilentlyContinue

        Prepend-PathDir $nodeDest
        Write-Ok "便携版 Node.js $verTag 安装完成：$nodeDest"
        return (Test-PathSafe (Join-Path $nodeDest "node.exe"))
    } catch {
        Write-Warn "自动安装便携版 Node.js 失败：$($_.Exception.Message)"
        return $false
    }
}

function Install-UserRust([string]$DefaultHost) {
    $archUrl = if ($env:PROCESSOR_ARCHITECTURE -ieq "ARM64" -and $DefaultHost -match 'aarch64') {
        "https://win.rustup.rs/aarch64"
    } else {
        "https://win.rustup.rs/x86_64"
    }
    $tmpDir = Join-Path $env:TEMP ("rv-rustup-" + [guid]::NewGuid().ToString("n"))
    $installer = Join-Path $tmpDir "rustup-init.exe"
    try {
        New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
        Write-Host "  -> 正在下载 rustup-init.exe（$archUrl，普通用户免管理员）..." -ForegroundColor Yellow
        Download-File -Url $archUrl -OutFile $installer

        Write-Host "  -> 正在安装 Rust 工具链（host: $DefaultHost，约需 1-2 分钟）..." -ForegroundColor Yellow
        $rustupArgs = @("-y", "--profile", "minimal")
        if ($DefaultHost) { $rustupArgs += @("--default-host", $DefaultHost) }
        $res = Invoke-NativeCommand -FilePath $installer -Arguments $rustupArgs -WorkingDirectory $Root
        if ($res.ExitCode -ne 0) {
            Write-Warn "rustup-init.exe 退出码：$($res.ExitCode)"
            return $false
        }
        Prepend-PathDir (Join-Path $env:USERPROFILE ".cargo\bin")
        Refresh-ProcessPath
        return $true
    } catch {
        Write-Warn "自动安装 Rust 失败：$($_.Exception.Message)"
        return $false
    } finally {
        Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Ensure-PortableMinGW {
    $gcc = Resolve-Tool -Name "gcc" -ConfiguredPath $env:REELVAULT_GCC -WingetPackageGlobs @("BrechtSanders.WinLibs.POSIX.MSVCRT*", "BrechtSanders.WinLibs*")
    if ($gcc) {
        Prepend-PathDir (Split-Path -Parent $gcc)
        return $gcc
    }
    if (Install-WingetPackage -PackageId "BrechtSanders.WinLibs.POSIX.MSVCRT" -DisplayName "便携版 MinGW-w64 (WinLibs MSVCRT，免管理员)") {
        $gcc = Resolve-Tool -Name "gcc" -ConfiguredPath "" -WingetPackageGlobs @("BrechtSanders.WinLibs.POSIX.MSVCRT*", "BrechtSanders.WinLibs*")
        if ($gcc) {
            Prepend-PathDir (Split-Path -Parent $gcc)
            Write-Ok "MinGW-w64 (gcc) 就绪：$gcc"
            return $gcc
        }
    }
    return $null
}

function Get-FilesDigest([string]$BaseDir, [string[]]$Files) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $utf8 = New-Object System.Text.UTF8Encoding $false
        $basePrefix = $BaseDir.TrimEnd('\', '/') + '\'
        $sorted = $Files | Where-Object { Test-PathSafe $_ } | Sort-Object -Unique
        foreach ($file in $sorted) {
            $full = (Resolve-Path -LiteralPath $file).Path
            $rel = if ($full.StartsWith($basePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
                $full.Substring($basePrefix.Length).Replace('\', '/')
            } else {
                [System.IO.Path]::GetFileName($full)
            }
            $relBytes = $utf8.GetBytes($rel + "`0")
            $sha.TransformBlock($relBytes, 0, $relBytes.Length, $relBytes, 0) | Out-Null
            $content = [System.IO.File]::ReadAllBytes($full)
            if ($content.Length -gt 0) {
                $sha.TransformBlock($content, 0, $content.Length, $content, 0) | Out-Null
            }
            $sep = [byte[]]@(0)
            $sha.TransformBlock($sep, 0, 1, $sep, 0) | Out-Null
        }
        $empty = [byte[]]@()
        $sha.TransformFinalBlock($empty, 0, 0) | Out-Null
        return ([System.BitConverter]::ToString($sha.Hash)).Replace('-', '').ToLowerInvariant()
    } finally {
        $sha.Dispose()
    }
}

function Read-Stamp([string]$Path) {
    if (-not (Test-PathSafe $Path)) { return "" }
    try { return (Get-Content -LiteralPath $Path -Raw -ErrorAction SilentlyContinue).Trim() } catch { return "" }
}

function Write-Stamp([string]$Path, [string]$Value) {
    $dir = Split-Path -Parent $Path
    if ($dir -and -not (Test-PathSafe $dir)) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
    }
    $utf8 = New-Object System.Text.UTF8Encoding $false
    [System.IO.File]::WriteAllText($Path, $Value, $utf8)
}

function Parse-SemVer([string]$Text) {
    if ($Text -match '(\d+)\.(\d+)\.(\d+)') {
        return [Version]("$($Matches[1]).$($Matches[2]).$($Matches[3])")
    }
    return $null
}

function Test-MsvcToolchain {
    if (Get-Command "cl.exe" -ErrorAction SilentlyContinue) { return $true }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-PathSafe $vswhere) {
        $res = Invoke-NativeCommand -FilePath $vswhere -Arguments @(
            "-latest", "-products", "*",
            "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property", "installationPath"
        ) -WorkingDirectory $Root -CaptureOutput
        if ($res.ExitCode -eq 0 -and -not [string]::IsNullOrWhiteSpace($res.Output)) {
            return $true
        }
        $resArm = Invoke-NativeCommand -FilePath $vswhere -Arguments @(
            "-latest", "-products", "*",
            "-requires", "Microsoft.VisualStudio.Component.VC.Tools.ARM64",
            "-property", "installationPath"
        ) -WorkingDirectory $Root -CaptureOutput
        if ($resArm.ExitCode -eq 0 -and -not [string]::IsNullOrWhiteSpace($resArm.Output)) {
            return $true
        }
    }
    return $false
}

function Get-PortOccupant([int]$ListenPort) {
    $conn = Get-NetTCPConnection -LocalPort $ListenPort -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $conn) { return $null }
    $proc = Get-Process -Id $conn.OwningProcess -ErrorAction SilentlyContinue
    return @{
        Pid  = $conn.OwningProcess
        Name = if ($proc) { $proc.ProcessName } else { "未知进程" }
    }
}

function Stop-Task {
    if (-not (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue)) { return $false }
    Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
    Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue |
        ForEach-Object { Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue } |
        Where-Object { $_.ProcessName -eq "reelvault" } |
        Stop-Process -Force -ErrorAction SilentlyContinue
    return $true
}

# ------------------------------------------------------------------ uninstall

if ($Uninstall) {
    if (Stop-Task) {
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
        Write-Host "已停止并删除后台任务 $TaskName" -ForegroundColor Green
    } else {
        Write-Host "没有找到后台任务 $TaskName"
    }
    exit 0
}

# ------------------------------------------------------------------ stage 1: config & env

if ($Port -lt 1 -or $Port -gt 65535) {
    Fail "端口号无效：$Port" @("端口必须在 1 到 65535 之间。") @("例如：.\deploy\windows\start.cmd -Port 34123")
}

Refresh-ProcessPath

Write-Step "1/5" "检查目录与环境配置..."
try {
    New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
    $probeFile = Join-Path $DataDir (".rv-write-test-{0}" -f ([guid]::NewGuid().ToString("n")))
    [System.IO.File]::WriteAllText($probeFile, "ok")
    Remove-Item -LiteralPath $probeFile -Force -ErrorAction SilentlyContinue
} catch {
    Fail "数据目录不可写：$DataDir" @(
        $_.Exception.Message
    ) @(
        "确认磁盘已挂载且当前用户对目录有写入权限",
        "或使用 -DataDir 指定其他目录，例如：.\deploy\windows\start.cmd -DataDir D:\ReelVault"
    )
}

$EnvFile = Join-Path $DataDir "reelvault.env"
if (Test-PathSafe $EnvFile) {
    foreach ($line in @(Get-Content -Encoding UTF8 -LiteralPath $EnvFile)) {
        $trimmed = ([string]$line).Trim()
        if ($trimmed -and -not $trimmed.StartsWith("#") -and $trimmed.Contains("=")) {
            $name, $value = $trimmed.Split("=", 2)
            $key = $name.Trim()
            $val = $value.Trim()
            if (($val.StartsWith('"') -and $val.EndsWith('"')) -or ($val.StartsWith("'") -and $val.EndsWith("'"))) {
                if ($val.Length -ge 2) { $val = $val.Substring(1, $val.Length - 2) }
            }
            if ($key) { Set-Item -Path "Env:$key" -Value $val }
        }
    }
    Write-Ok "已加载配置文件：$EnvFile"
} else {
    Write-Ok "数据目录就绪：$DataDir"
}

if ($LocalNoAuth) {
    $env:REELVAULT_LOCAL_NO_AUTH = "true"
}

$HasRootReleaseBin = Test-PathSafe (Join-Path $Root "reelvault.exe")
$HasRootReleaseStatic = Test-PathSafe (Join-Path $Root "static\index.html")
$HasServerSource = Test-PathSafe (Join-Path $ServerDir "Cargo.toml")
$HasFrontendSource = Test-PathSafe (Join-Path $FrontendDir "package.json")

if ($HasRootReleaseBin -and $HasRootReleaseStatic) {
    Write-Ok "检测到模式：预编译发布包"
} elseif ($HasServerSource -or $HasFrontendSource) {
    Write-Ok "检测到模式：Git 源码仓库（将自动检查前端与 Rust 编译状态）"
} else {
    Fail "目录结构不完整：$Root" @(
        "既未找到预编译发布包（reelvault.exe + static\index.html），也未找到源码目录（server\Cargo.toml / frontend\package.json）。"
    ) @(
        "请确认在完整的 ReelVault 仓库或解压后的 Release 发布包内运行 deploy\windows\start.cmd。"
    )
}

# ------------------------------------------------------------------ stage 2: FFmpeg / ffprobe

Write-Step "2/5" "检查 FFmpeg 与 ffprobe..."
$ResolvedFfmpeg = @{}
$triedAutoFfmpeg = $false
foreach ($tool in @("ffmpeg", "ffprobe")) {
    $envName = "REELVAULT_$($tool.ToUpper())"
    $configured = [Environment]::GetEnvironmentVariable($envName)
    $exePath = Resolve-Tool -Name $tool -ConfiguredPath $configured -WingetPackageGlobs @("Gyan.FFmpeg*", "BtbN.FFmpeg*")

    if (-not $exePath -and [string]::IsNullOrWhiteSpace($configured) -and -not $triedAutoFfmpeg) {
        $triedAutoFfmpeg = $true
        if (Confirm-Action "未检测到 $tool，是否立即以普通用户权限自动安装 FFmpeg（winget: Gyan.FFmpeg，免管理员）？") {
            if (Install-WingetPackage -PackageId "Gyan.FFmpeg" -DisplayName "FFmpeg") {
                $exePath = Resolve-Tool -Name $tool -ConfiguredPath "" -WingetPackageGlobs @("Gyan.FFmpeg*", "BtbN.FFmpeg*")
            }
        }
    }

    if (-not $exePath) {
        if (-not [string]::IsNullOrWhiteSpace($configured)) {
            Fail "配置的 $envName 无法找到：$configured" @(
                "配置文件 $EnvFile 或环境变量中指定的 $tool 路径不存在或不可执行。"
            ) @(
                "检查 $EnvFile 中的 $envName 路径是否正确，或删去该行改用系统 PATH 中的 $tool。",
                "若尚未安装，可执行：winget install --id Gyan.FFmpeg -e"
            )
        }
        Fail "未找到必需组件：$tool" @(
            "ReelVault 依赖 FFmpeg 与 ffprobe 完成视频探测、缩略图生成和剪辑转码。"
        ) @(
            "以普通用户安装：winget install --id Gyan.FFmpeg -e",
            "或在 https://www.gyan.dev/ffmpeg/builds/ 下载便携 zip 后将 bin 目录加入用户 PATH",
            "也可在 $EnvFile 中手动指定：$envName=C:\path\to\$tool.exe",
            "安装完成后重新运行 .\deploy\windows\start.cmd"
        )
    }

    $verRes = Invoke-NativeCommand -FilePath $exePath -Arguments @("-version") -WorkingDirectory $Root -CaptureOutput
    if ($verRes.ExitCode -ne 0) {
        Fail "$tool 无法正常运行：$exePath" @(
            "执行 `"$exePath -version`" 返回退出码 $($verRes.ExitCode)。",
            ($verRes.Output.Trim() -split "`r?`n" | Select-Object -First 3) -join " "
        ) @(
            "检查该可执行文件是否损坏、被安全软件拦截，或缺少 DLL。",
            "重新安装：winget install --id Gyan.FFmpeg -e"
        )
    }
    $firstLine = ($verRes.Output -split "`r?`n" | Select-Object -First 1).Trim()
    $ResolvedFfmpeg[$tool] = $exePath
    if (-not $configured) {
        Set-Item -Path "Env:$envName" -Value $exePath
    }
    Write-Ok "$tool 就绪：$firstLine"
}

$FontCandidates = @(
    (Join-Path $Root "resources\fonts\NotoSansCJKsc-Regular.otf"),
    (Join-Path $ServerDir "resources\fonts\NotoSansCJKsc-Regular.otf")
) | Where-Object { Test-PathSafe $_ }
if (-not $FontCandidates) {
    Write-Warn "未找到内置中文字体 NotoSansCJKsc-Regular.otf，文字水印功能可能受影响（若使用 git clone 请确认未跳过大文件）。"
}

# ------------------------------------------------------------------ stage 3: frontend detection & build

Write-Step "3/5" "检查前端构建状态..."
$StaticDir = $null
if ($HasRootReleaseStatic -and -not $Rebuild) {
    $StaticDir = Join-Path $Root "static"
    Write-Ok "使用预编译前端：$StaticDir"
} elseif ($HasFrontendSource) {
    $DistDir = Join-Path $FrontendDir "dist"
    $DistIndex = Join-Path $DistDir "index.html"
    $FrontendStampFile = Join-Path $DistDir ".reelvault-build.sha256"

    $feFiles = New-Object System.Collections.Generic.List[string]
    foreach ($name in @("package.json", "package-lock.json", "index.html", "tsconfig.json", "tsconfig.app.json", "tsconfig.node.json", "vite.config.ts", "vite.config.mts")) {
        $p = Join-Path $FrontendDir $name
        if (Test-PathSafe $p) { $feFiles.Add($p) }
    }
    foreach ($sub in @("src", "public")) {
        $subDir = Join-Path $FrontendDir $sub
        if (Test-PathSafe $subDir) {
            Get-ChildItem -LiteralPath $subDir -Recurse -File -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -notmatch '\.test\.[tj]sx?$' } |
                ForEach-Object { $feFiles.Add($_.FullName) }
        }
    }
    $feHash = Get-FilesDigest -BaseDir $FrontendDir -Files $feFiles.ToArray()
    $installedFeHash = Read-Stamp $FrontendStampFile

    $needFrontendBuild = $Rebuild -or (-not (Test-PathSafe $DistIndex)) -or (($installedFeHash -ne $feHash) -and (-not $Background))

    if (-not $needFrontendBuild) {
        $StaticDir = $DistDir
        Write-Ok "前端已是最新：$DistDir"
    } else {
        if ($CheckOnly) {
            Write-Warn "前端需要构建（$(if (-not (Test-PathSafe $DistIndex)) { '尚未构建 frontend\dist' } else { '检测到前端源码有更新' })）"
        }

        $nodeExe = Resolve-Tool -Name "node" -ConfiguredPath $env:REELVAULT_NODE
        $npmCmd = Resolve-Tool -Name "npm.cmd" -ConfiguredPath $env:REELVAULT_NPM
        if (-not $npmCmd) { $npmCmd = Resolve-Tool -Name "npm" -ConfiguredPath $env:REELVAULT_NPM }

        $needPortableNode = (-not $nodeExe -or -not $npmCmd)
        $currentNodeVer = $null
        if (-not $needPortableNode) {
            $nodeVerRes = Invoke-NativeCommand -FilePath $nodeExe -Arguments @("-v") -WorkingDirectory $FrontendDir -CaptureOutput
            $currentNodeVer = Parse-SemVer $nodeVerRes.Output
            if ($currentNodeVer -and $currentNodeVer -lt $MinNodeVersion) {
                $needPortableNode = $true
            }
        }

        if ($needPortableNode) {
            $reasonMsg = if (-not $nodeExe -or -not $npmCmd) {
                "未检测到 Node.js / npm"
            } else {
                "当前 Node.js 版本为 v$currentNodeVer（需要 >= v$MinNodeVersion）"
            }
            if (Confirm-Action "$reasonMsg，是否立即以普通用户权限下载便携版 Node.js LTS 到 $ToolsDir\node（免管理员、不影响系统环境）？") {
                if (Install-PortableNodeJs) {
                    $nodeExe = Resolve-Tool -Name "node" -ConfiguredPath $env:REELVAULT_NODE
                    $npmCmd = Resolve-Tool -Name "npm.cmd" -ConfiguredPath $env:REELVAULT_NPM
                    if (-not $npmCmd) { $npmCmd = Resolve-Tool -Name "npm" -ConfiguredPath $env:REELVAULT_NPM }
                }
            }
        }

        if (-not $nodeExe -or -not $npmCmd) {
            Fail "前端需要构建，但未找到 Node.js / npm" @(
                "未检测到预编译的 frontend\dist\index.html（或前端源码已更新），需要 Node.js (v$MinNodeVersion+) 执行构建。"
            ) @(
                "重新运行并选择自动安装便携版 Node.js（免管理员），或直接执行：.\deploy\windows\start.cmd -AutoInstall",
                "或手动从 https://nodejs.org/ 下载 Windows zip 便携版解压并加入用户 PATH",
                "若不想安装 Node.js，可改用已预编译好的 Release 发布包（含 static\index.html）"
            )
        }

        $nodeVerRes = Invoke-NativeCommand -FilePath $nodeExe -Arguments @("-v") -WorkingDirectory $FrontendDir -CaptureOutput
        $nodeVer = Parse-SemVer $nodeVerRes.Output
        if ($nodeVer -and $nodeVer -lt $MinNodeVersion) {
            Fail "Node.js 版本过低：v$nodeVer（需要 >= v$MinNodeVersion）" @(
                "当前前端使用 Vite 8 / React 19，旧版 Node.js 无法完成构建。"
            ) @(
                "重新运行并在提示时选择下载便携版 Node.js LTS（普通用户免管理员）",
                "或前往 https://nodejs.org/ 升级 Node.js LTS 后重新运行 .\deploy\windows\start.cmd"
            )
        }
        Write-Ok "Node.js 就绪：$(($nodeVerRes.Output).Trim())"

        if (-not $CheckOnly) {
            $nodeModulesDir = Join-Path $FrontendDir "node_modules"
            $lockFile = Join-Path $FrontendDir "package-lock.json"
            $lockStampFile = Join-Path $nodeModulesDir ".reelvault-lock.sha256"
            $lockHash = if (Test-PathSafe $lockFile) { Get-FilesDigest -BaseDir $FrontendDir -Files @($lockFile) } else { "" }
            $installedLockHash = Read-Stamp $lockStampFile

            if (-not (Test-PathSafe $nodeModulesDir) -or ($lockHash -and $installedLockHash -ne $lockHash)) {
                Write-Host "  -> 正在安装前端依赖（npm ci，首次约需 30-60 秒）..." -ForegroundColor Yellow
                $npmArgs = if (Test-PathSafe $lockFile) { @("ci", "--no-audit", "--no-fund") } else { @("install", "--no-audit", "--no-fund") }
                $res = Invoke-NativeCommand -FilePath $npmCmd -Arguments $npmArgs -WorkingDirectory $FrontendDir
                if ($res.ExitCode -ne 0) {
                    Fail "前端依赖安装失败（npm $($npmArgs[0]) 退出码 $($res.ExitCode)）" @(
                        "可能是网络无法访问 npm registry、代理未配置，或 node_modules 被占用。"
                    ) @(
                        "检查网络连接；国内网络可先设置镜像：npm config set registry https://registry.npmmirror.com",
                        "若提示文件被占用，请关闭正在运行的编辑器/终端后删除 frontend\node_modules 重试",
                        "也可手动进入 frontend 目录执行 npm ci 查看完整报错"
                    )
                }
                if ($lockHash) { Write-Stamp $lockStampFile $lockHash }
            }

            Write-Host "  -> 正在构建前端（npm run build）..." -ForegroundColor Yellow
            $buildRes = Invoke-NativeCommand -FilePath $npmCmd -Arguments @("run", "build") -WorkingDirectory $FrontendDir
            if ($buildRes.ExitCode -ne 0 -or -not (Test-PathSafe $DistIndex)) {
                Fail "前端构建失败（npm run build 退出码 $($buildRes.ExitCode)）" @(
                    "未能生成 frontend\dist\index.html。"
                ) @(
                    "查看上方 TypeScript / Vite 报错信息",
                    "尝试删除 frontend\node_modules 与 frontend\dist 后重新运行 .\deploy\windows\start.cmd -Rebuild",
                    "确保 Node.js 版本 >= v$MinNodeVersion（当前：$(($nodeVerRes.Output).Trim())）"
                )
            }
            Write-Stamp $FrontendStampFile $feHash
            Write-Ok "前端构建完成：$DistDir"
        }
        $StaticDir = $DistDir
    }
} else {
    Fail "缺少前端构建产物" @(
        "未找到 static\index.html，也不存在 frontend\package.json 源码目录。"
    ) @(
        "请使用完整的 Release 发布包，或重新完整 git clone 仓库后重试。"
    )
}

# ------------------------------------------------------------------ stage 4: Rust backend detection & build

Write-Step "4/5" "检查 Rust 后端二进制与编译状态..."
$Binary = $null
if ($HasRootReleaseBin -and -not $Rebuild) {
    $Binary = Join-Path $Root "reelvault.exe"
    Write-Ok "使用预编译后端：$Binary"
} elseif ($HasServerSource) {
    $ReleaseDir = Join-Path $ServerDir "target\release"
    $ReleaseBin = Join-Path $ReleaseDir "reelvault.exe"
    $BackendStampFile = Join-Path $ReleaseDir ".reelvault-build.sha256"

    $rsFiles = New-Object System.Collections.Generic.List[string]
    foreach ($name in @("Cargo.toml", "Cargo.lock")) {
        $p = Join-Path $ServerDir $name
        if (Test-PathSafe $p) { $rsFiles.Add($p) }
    }
    $srcDir = Join-Path $ServerDir "src"
    if (Test-PathSafe $srcDir) {
        Get-ChildItem -LiteralPath $srcDir -Recurse -File -Filter "*.rs" -ErrorAction SilentlyContinue |
            ForEach-Object { $rsFiles.Add($_.FullName) }
    }
    $rsHash = Get-FilesDigest -BaseDir $ServerDir -Files $rsFiles.ToArray()
    $installedRsHash = Read-Stamp $BackendStampFile

    $needBackendBuild = $Rebuild -or (-not (Test-PathSafe $ReleaseBin)) -or (($installedRsHash -ne $rsHash) -and (-not $Background))

    if (-not $needBackendBuild) {
        $Binary = $ReleaseBin
        Write-Ok "后端二进制已是最新：$ReleaseBin"
    } else {
        if ($CheckOnly) {
            Write-Warn "Rust 后端需要编译（$(if (-not (Test-PathSafe $ReleaseBin)) { '尚未编译 reelvault.exe' } else { '检测到 server 源码有更新' })）"
        }

        $cargoExe = Resolve-Tool -Name "cargo" -ConfiguredPath $env:REELVAULT_CARGO
        $rustcExe = Resolve-Tool -Name "rustc" -ConfiguredPath $env:REELVAULT_RUSTC

        if (-not $cargoExe -or -not $rustcExe) {
            $hasMsvc = Test-MsvcToolchain
            if ($hasMsvc) {
                if (Confirm-Action "未检测到 Rust，但本机已有 Visual Studio C++，是否立即以普通用户权限安装 Rust（无需管理员）？") {
                    $defaultHost = if ($env:PROCESSOR_ARCHITECTURE -ieq "ARM64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }
                    if (Install-UserRust -DefaultHost $defaultHost) {
                        $cargoExe = Resolve-Tool -Name "cargo" -ConfiguredPath $env:REELVAULT_CARGO
                        $rustcExe = Resolve-Tool -Name "rustc" -ConfiguredPath $env:REELVAULT_RUSTC
                    }
                }
            } else {
                $choice = Select-Option "未检测到 Rust 与 Visual Studio C++，请选择安装方式：" @(
                    "【推荐・普通用户免管理员】自动安装 Rust (x86_64-pc-windows-gnu) + 便携 MinGW-w64 (WinLibs)",
                    "仅安装默认 Rust MSVC 工具链（之后自行用管理员权限安装 Visual Studio Build Tools）",
                    "暂不安装并退出"
                ) 1
                if ($choice -eq 1) {
                    if (Install-UserRust -DefaultHost "x86_64-pc-windows-gnu") {
                        Ensure-PortableMinGW | Out-Null
                        $cargoExe = Resolve-Tool -Name "cargo" -ConfiguredPath $env:REELVAULT_CARGO
                        $rustcExe = Resolve-Tool -Name "rustc" -ConfiguredPath $env:REELVAULT_RUSTC
                    }
                } elseif ($choice -eq 2) {
                    if (Install-UserRust -DefaultHost "") {
                        $cargoExe = Resolve-Tool -Name "cargo" -ConfiguredPath $env:REELVAULT_CARGO
                        $rustcExe = Resolve-Tool -Name "rustc" -ConfiguredPath $env:REELVAULT_RUSTC
                    }
                }
            }
        }

        if (-not $cargoExe -or -not $rustcExe) {
            Fail "后端需要编译，但未找到 Rust 工具链（cargo / rustc）" @(
                "未找到预编译的 reelvault.exe（或源码已更新），需要 Rust >= $MinRustVersion 编译单文件后端。"
            ) @(
                "【免管理员推荐】运行 .\deploy\windows\start.cmd -AutoInstall 自动安装 Rust GNU + 便携 MinGW-w64",
                "或手动安装 Rust（普通用户即可）：winget install --id Rustlang.Rustup -e（或访问 https://rustup.rs）",
                "无管理员权限时建议安装 GNU 工具链：rustup-init.exe -y --default-host x86_64-pc-windows-gnu，并执行 winget install --id BrechtSanders.WinLibs.POSIX.MSVCRT -e",
                "若有管理员权限且使用 MSVC，可安装 Visual Studio Build Tools（勾选「使用 C++ 的桌面开发」）"
            )
        }

        $rustcVerRes = Invoke-NativeCommand -FilePath $rustcExe -Arguments @("--version") -WorkingDirectory $ServerDir -CaptureOutput
        $rustcVer = Parse-SemVer $rustcVerRes.Output
        if ($rustcVer -and $rustcVer -lt $MinRustVersion) {
            $rustupExe = Resolve-Tool -Name "rustup" -ConfiguredPath ""
            if ($rustupExe -and (Confirm-Action "当前 Rust 版本为 $rustcVer（需要 >= $MinRustVersion），是否立即执行 rustup update stable 升级（普通用户免管理员）？")) {
                Write-Host "  -> 正在升级 Rust 工具链（rustup update stable）..." -ForegroundColor Yellow
                $upd = Invoke-NativeCommand -FilePath $rustupExe -Arguments @("update", "stable") -WorkingDirectory $ServerDir
                if ($upd.ExitCode -eq 0) {
                    $rustcVerRes = Invoke-NativeCommand -FilePath $rustcExe -Arguments @("--version") -WorkingDirectory $ServerDir -CaptureOutput
                    $rustcVer = Parse-SemVer $rustcVerRes.Output
                }
            }
        }
        if ($rustcVer -and $rustcVer -lt $MinRustVersion) {
            Fail "Rust 版本过低：$rustcVer（需要 >= $MinRustVersion）" @(
                "server\Cargo.toml 使用 Rust 2024 edition，要求 rustc >= $MinRustVersion。"
            ) @(
                "在终端中升级工具链：rustup update stable",
                "升级完成后重新运行 .\deploy\windows\start.cmd"
            )
        }
        Write-Ok "Rust 工具链就绪：$(($rustcVerRes.Output).Trim())"

        # Check C/C++ compiler matching the active Rust host target (required for bundled libsqlite3-sys + linking).
        $hostInfo = Invoke-NativeCommand -FilePath $rustcExe -Arguments @("-vV") -WorkingDirectory $ServerDir -CaptureOutput
        $isMsvcTarget = ($hostInfo.Output -match 'host:\s*\S+msvc')
        $isGnuTarget = ($hostInfo.Output -match 'host:\s*\S+gnu')

        if ($isMsvcTarget -and -not (Test-MsvcToolchain)) {
            $rustupExe = Resolve-Tool -Name "rustup" -ConfiguredPath ""
            $choice = Select-Option "当前 Rust 使用 MSVC 目标，但未检测到 Visual Studio C++ 生成工具（需要管理员权限安装）：" @(
                "【推荐・普通用户免管理员】切换到 Rust GNU 工具链（x86_64-pc-windows-gnu）并自动安装便携 MinGW-w64",
                "尝试通过 winget 启动 Visual Studio 2022 Build Tools 安装器（需要管理员 UAC 权限）",
                "暂不处理并退出"
            ) 1
            if ($choice -eq 1 -and $rustupExe) {
                Write-Host "  -> 正在安装并切换到 stable-x86_64-pc-windows-gnu（普通用户免管理员）..." -ForegroundColor Yellow
                $instRes = Invoke-NativeCommand -FilePath $rustupExe -Arguments @("toolchain", "install", "stable-x86_64-pc-windows-gnu", "--profile", "minimal") -WorkingDirectory $ServerDir
                if ($instRes.ExitCode -eq 0) {
                    $defRes = Invoke-NativeCommand -FilePath $rustupExe -Arguments @("default", "stable-x86_64-pc-windows-gnu") -WorkingDirectory $ServerDir
                    if ($defRes.ExitCode -eq 0) {
                        $isMsvcTarget = $false
                        $isGnuTarget = $true
                        Write-Ok "已切换到免管理员 Rust GNU 工具链：stable-x86_64-pc-windows-gnu"
                    }
                }
            } elseif ($choice -eq 2) {
                Install-WingetPackage -PackageId "Microsoft.VisualStudio.2022.BuildTools" -DisplayName "Visual Studio 2022 Build Tools" -ExtraArgs @("--interactive") | Out-Null
            }

            if ($isMsvcTarget -and -not (Test-MsvcToolchain)) {
                Fail "未检测到 Visual Studio C++ 生成工具（MSVC / Windows SDK）" @(
                    "当前 Rust 目标为 Windows MSVC，编译内置 SQLite（libsqlite3-sys）与链接二进制需要 cl.exe / link.exe 与 Windows SDK。"
                ) @(
                    "【免管理员推荐】切换为 GNU 工具链：rustup toolchain install stable-x86_64-pc-windows-gnu --profile minimal && rustup default stable-x86_64-pc-windows-gnu，并执行 winget install --id BrechtSanders.WinLibs.POSIX.MSVCRT -e",
                    "或（需管理员权限）安装：winget install --id Microsoft.VisualStudio.2022.BuildTools -e --interactive，勾选「使用 C++ 的桌面开发」",
                    "完成后重新运行 .\deploy\windows\start.cmd"
                )
            }
        }
        if ($isMsvcTarget) { Write-Ok "检测到 Visual Studio C++ (MSVC) 编译工具" }

        if ($isGnuTarget) {
            $gccExe = Resolve-Tool -Name "gcc" -ConfiguredPath $env:REELVAULT_GCC -WingetPackageGlobs @("BrechtSanders.WinLibs.POSIX.MSVCRT*", "BrechtSanders.WinLibs*")
            if ($gccExe) {
                Prepend-PathDir (Split-Path -Parent $gccExe)
            } elseif (Confirm-Action "当前 Rust 使用 GNU 工具链，编译内置 SQLite 需要 gcc（MinGW-w64），是否立即以普通用户权限自动安装便携 WinLibs（免管理员）？") {
                $gccExe = Ensure-PortableMinGW
            }
            if (-not $gccExe) {
                Fail "未找到 MinGW-w64 编译器（gcc.exe）" @(
                    "当前 Rust 使用 GNU 工具链，编译内置 SQLite（libsqlite3-sys）需要 gcc.exe。"
                ) @(
                    "普通用户免管理员安装：winget install --id BrechtSanders.WinLibs.POSIX.MSVCRT -e",
                    "或从 https://winlibs.com/ 下载 MSVCRT POSIX 便携版 zip 解压到 $ToolsDir\mingw64",
                    "完成后重新运行 .\deploy\windows\start.cmd"
                )
            }
            Write-Ok "检测到 MinGW-w64 (gcc)：$gccExe"
        }

        if (-not $CheckOnly) {
            # If reelvault.exe is currently running from target\release, linking would fail with Access Denied.
            $runningSelf = Get-Process -Name "reelvault" -ErrorAction SilentlyContinue |
                Where-Object {
                    try { $_.Path -and ([System.IO.Path]::GetFullPath($_.Path) -ieq [System.IO.Path]::GetFullPath($ReleaseBin)) } catch { $false }
                }
            if ($runningSelf) {
                $pids = ($runningSelf | ForEach-Object { $_.Id }) -join ", "
                Fail "无法覆盖正在运行的 reelvault.exe（PID: $pids）" @(
                    "检测到 server\target\release\reelvault.exe 正在运行，Windows 不允许在运行中重新编译覆盖。"
                ) @(
                    "请先停止正在运行的 ReelVault 窗口，或若已注册后台任务，先执行：.\deploy\windows\start.cmd -Uninstall",
                    "停止后重新运行 .\deploy\windows\start.cmd"
                )
            }

            Write-Host "  -> 正在编译 Rust 后端（cargo build --release，首次编译含 SQLite 约需 1-4 分钟）..." -ForegroundColor Yellow
            $cargoArgs = @("build", "--release")
            if (Test-PathSafe (Join-Path $ServerDir "Cargo.lock")) { $cargoArgs += "--locked" }
            $cargoRes = Invoke-NativeCommand -FilePath $cargoExe -Arguments $cargoArgs -WorkingDirectory $ServerDir
            if ($cargoRes.ExitCode -ne 0 -or -not (Test-PathSafe $ReleaseBin)) {
                Fail "Rust 后端编译失败（cargo build --release 退出码 $($cargoRes.ExitCode)）" @(
                    "请查看上方 cargo / rustc / linker 输出的具体错误。"
                ) @(
                    "若是 crates.io 下载超时/失败，请检查网络或代理，或在 %USERPROFILE%\.cargo\config.toml 配置镜像源",
                    "若是 link.exe / cl.exe / kernel32.lib 报错，可运行本脚本选择免管理员的 GNU 工具链，或修复 Visual Studio C++ 生成工具",
                    "若是 gcc.exe 找不到，请安装便携 MinGW-w64：winget install --id BrechtSanders.WinLibs.POSIX.MSVCRT -e",
                    "若是 edition2024 报错，请执行 rustup update stable 升级到 Rust $MinRustVersion+",
                    "若提示 Access is denied / 拒绝访问，请确认没有旧的 reelvault.exe 在后台运行，并将目录加入安全软件白名单"
                )
            }
            Write-Stamp $BackendStampFile $rsHash
            Write-Ok "Rust 后端编译完成：$ReleaseBin"
        }
        $Binary = $ReleaseBin
    }
} else {
    Fail "缺少后端程序" @(
        "既未找到 reelvault.exe，也未找到 server\Cargo.toml 源码目录。"
    ) @(
        "请使用完整的 Release 发布包，或重新完整 git clone 仓库后重试。"
    )
}

# ------------------------------------------------------------------ stage 5: port check & run/install

Write-Step "5/5" "检查端口与运行准备..."
$occupant = Get-PortOccupant -ListenPort $Port
if ($CheckOnly) {
    if ($occupant) {
        Write-Warn "端口 $Port 当前被进程占用：$($occupant.Name) (PID: $($occupant.Pid))"
    } else {
        Write-Ok "端口 $Port 可用"
    }
    Write-Host ""
    Write-Host "诊断完成：环境与构建检查已通过。" -ForegroundColor Green
    exit 0
}

if (-not $Install -and $occupant) {
    Fail "端口 $Port 已被占用" @(
        "占用进程：$($occupant.Name)（PID: $($occupant.Pid)）"
    ) @(
        "如果是旧的 ReelVault 实例，请先关闭该窗口，或执行 .\deploy\windows\start.cmd -Uninstall",
        "或改用其他端口启动：.\deploy\windows\start.cmd -Port 34124"
    )
}

if ($Install) {
    # Persist resolved ffmpeg/ffprobe paths in reelvault.env if not already present,
    # because Windows Scheduled Tasks do not inherit temporary terminal PATH changes.
    $envLines = New-Object System.Collections.Generic.List[string]
    if (Test-PathSafe $EnvFile) {
        foreach ($existingLine in @(Get-Content -Encoding UTF8 -LiteralPath $EnvFile)) {
            $envLines.Add([string]$existingLine)
        }
    }
    $envDirty = $false
    foreach ($tool in @("ffmpeg", "ffprobe")) {
        $key = "REELVAULT_$($tool.ToUpper())"
        $exists = $envLines | Where-Object { $_ -match "^\s*$key\s*=" }
        if (-not $exists -and $ResolvedFfmpeg[$tool]) {
            $envLines.Add("$key=$($ResolvedFfmpeg[$tool])")
            $envDirty = $true
        }
    }
    if ($LocalNoAuth -and -not ($envLines | Where-Object { $_ -match '^\s*REELVAULT_LOCAL_NO_AUTH\s*=' })) {
        $envLines.Add("REELVAULT_LOCAL_NO_AUTH=true")
        $envDirty = $true
    }
    if ($envDirty) {
        $utf8 = New-Object System.Text.UTF8Encoding $false
        [System.IO.File]::WriteAllLines($EnvFile, $envLines.ToArray(), $utf8)
    }

    $arguments = "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass " +
        "-File `"$PSCommandPath`" -Background -DataDir `"$DataDir`" -Port $Port"
    $action = New-ScheduledTaskAction -Execute "powershell.exe" -Argument $arguments `
        -WorkingDirectory $Root
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfOnBatteries `
        -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew
    Stop-Task | Out-Null
    Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger `
        -Settings $settings -Description "ReelVault video library" -Force | Out-Null
    Start-ScheduledTask -TaskName $TaskName

    # Wait briefly to verify the background server comes up healthy.
    $healthy = $false
    for ($i = 0; $i -lt 30; $i++) {
        try {
            $resp = Invoke-WebRequest -UseBasicParsing "http://127.0.0.1:$Port/healthz" -TimeoutSec 2
            if ($resp.StatusCode -eq 200) { $healthy = $true; break }
        } catch { }
        Start-Sleep -Milliseconds 500
    }
    if (-not $healthy) {
        $tail = @()
        foreach ($logCandidate in @($Log, "$Log.out")) {
            if (Test-PathSafe $logCandidate) {
                $tail += @(Get-Content -LiteralPath $logCandidate -Tail 15 -ErrorAction SilentlyContinue)
            }
        }
        Fail "后台任务已注册，但服务未在 15 秒内响应 http://127.0.0.1:$Port/healthz" @(
            "日志文件：$Log / $Log.out",
            ($tail -join " | ")
        ) @(
            "查看完整日志：Get-Content `"$Log.out`", `"$Log`" -Tail 50",
            "也可先用前台模式排查：.\deploy\windows\start.cmd -DataDir `"$DataDir`" -Port $Port"
        )
    }

    Write-Ok "ReelVault 已在后台运行，登录后自动启动：http://localhost:$Port"
    Write-Host "  数据目录：$DataDir"
    Write-Host "  日志文件：$Log"
    Write-Host "  卸载命令：.\deploy\windows\start.cmd -Uninstall"
    exit 0
}

# ------------------------------------------------------------------ run

$env:REELVAULT_DATA_DIR = $DataDir
$env:REELVAULT_STATIC_DIR = $StaticDir
$env:REELVAULT_PORT = "$Port"

while ($true) {
    if ($Background) {
        if (Test-PathSafe $Log) { Move-Item -Force -LiteralPath $Log -Destination "$Log.1" }
        $process = Start-Process -FilePath $Binary -NoNewWindow -Wait -PassThru `
            -WorkingDirectory $Root `
            -RedirectStandardOutput "$Log.out" -RedirectStandardError $Log
        $code = $process.ExitCode
    } else {
        Write-Host ""
        Write-Host "============================================================" -ForegroundColor Green
        Write-Host "  ReelVault 已启动：http://localhost:$Port" -ForegroundColor Green
        Write-Host "  数据目录：$DataDir" -ForegroundColor Gray
        Write-Host "  前端目录：$StaticDir" -ForegroundColor Gray
        if ($env:REELVAULT_LOCAL_NO_AUTH -match '^(1|true|yes|on)$') {
            Write-Host "  认证模式：本机回环免登录（REELVAULT_LOCAL_NO_AUTH=true）" -ForegroundColor Yellow
        }
        Write-Host "  按 Ctrl+C 停止服务" -ForegroundColor Gray
        Write-Host "============================================================" -ForegroundColor Green
        Write-Host ""
        $runRes = Invoke-NativeCommand -FilePath $Binary -Arguments @() -WorkingDirectory $Root
        $code = $runRes.ExitCode
        if ($code -ne 0) {
            Fail "ReelVault 进程异常退出（退出码 $code）" @(
                "请查看上方服务端日志输出。"
            ) @(
                "检查端口 $Port 是否被占用，或数据目录 $DataDir 下的 reelvault.db 是否被其他进程锁定",
                "可运行 .\deploy\windows\start.cmd -CheckOnly 复查环境与构建状态"
            )
        }
    }
    if ($Background -and $code -ne 0) {
        Start-Sleep -Seconds 5
    } else {
        exit $code
    }
}
