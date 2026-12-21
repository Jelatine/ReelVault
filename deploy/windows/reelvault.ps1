<#
.SYNOPSIS
  在 Windows 上一键检测环境、自动构建前端/Rust 后端并原生运行 ReelVault，
  或注册为登录后自动启动的后台任务。尽量做到 git clone 后直接可用。

.EXAMPLE
  .\deploy\windows\start.cmd                                  # 检测/自动构建并前台运行
  .\deploy\windows\start.cmd -DataDir D:\ReelVault            # 指定数据目录
  .\deploy\windows\start.cmd -Port 34124                      # 指定端口
  .\deploy\windows\start.cmd -LocalNoAuth                     # 仅本机回环免登录模式
  .\deploy\windows\start.cmd -Rebuild                         # 强制重新编译前端与后端
  .\deploy\windows\start.cmd -CheckOnly                       # 仅执行环境/构建诊断，不启动服务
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
    [switch]$LocalNoAuth
)

$ErrorActionPreference = "Stop"

try {
    [Console]::InputEncoding = New-Object System.Text.UTF8Encoding $false
    [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false
} catch { }

$TaskName = "ReelVault"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$ServerDir = Join-Path $Root "server"
$FrontendDir = Join-Path $Root "frontend"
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
            if (-not (Test-Path $DataDir)) { New-Item -ItemType Directory -Force -Path $DataDir | Out-Null }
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

    foreach ($p in ($env:PATH -split ';')) { & $addDir $p $false }
    foreach ($scope in @("User", "Machine")) {
        try {
            $regPath = [Environment]::GetEnvironmentVariable("Path", $scope)
            if ($regPath) {
                foreach ($p in ($regPath -split ';')) { & $addDir $p $false }
            }
        } catch { }
    }
    # Common install locations if the user just installed tools via winget / rustup / installer.
    foreach ($extra in @(
        (Join-Path $env:USERPROFILE ".cargo\bin"),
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

function Get-FilesDigest([string]$BaseDir, [string[]]$Files) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $utf8 = New-Object System.Text.UTF8Encoding $false
        $basePrefix = $BaseDir.TrimEnd('\', '/') + '\'
        $sorted = $Files | Where-Object { Test-Path -LiteralPath $_ } | Sort-Object -Unique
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
    if (-not (Test-Path -LiteralPath $Path)) { return "" }
    try { return (Get-Content -LiteralPath $Path -Raw -ErrorAction SilentlyContinue).Trim() } catch { return "" }
}

function Write-Stamp([string]$Path, [string]$Value) {
    $dir = Split-Path -Parent $Path
    if ($dir -and -not (Test-Path -LiteralPath $dir)) {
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
        # Also allow ARM64 VC tools on Windows-on-ARM machines.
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
if (Test-Path -LiteralPath $EnvFile) {
    foreach ($line in Get-Content -Encoding UTF8 -LiteralPath $EnvFile) {
        $trimmed = $line.Trim()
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

$HasRootReleaseBin = Test-Path -LiteralPath (Join-Path $Root "reelvault.exe")
$HasRootReleaseStatic = Test-Path -LiteralPath (Join-Path $Root "static\index.html")
$HasServerSource = Test-Path -LiteralPath (Join-Path $ServerDir "Cargo.toml")
$HasFrontendSource = Test-Path -LiteralPath (Join-Path $FrontendDir "package.json")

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
foreach ($tool in @("ffmpeg", "ffprobe")) {
    $envName = "REELVAULT_$($tool.ToUpper())"
    $configured = [Environment]::GetEnvironmentVariable($envName)
    $exePath = Resolve-Tool -Name $tool -ConfiguredPath $configured -WingetPackageGlobs @("Gyan.FFmpeg*", "BtbN.FFmpeg*")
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
            "在 PowerShell 中安装：winget install --id Gyan.FFmpeg -e",
            "或在 https://www.gyan.dev/ffmpeg/builds/ 下载后将 bin 目录加入系统 PATH",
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
) | Where-Object { Test-Path -LiteralPath $_ }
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
        if (Test-Path -LiteralPath $p) { $feFiles.Add($p) }
    }
    foreach ($sub in @("src", "public")) {
        $subDir = Join-Path $FrontendDir $sub
        if (Test-Path -LiteralPath $subDir) {
            Get-ChildItem -LiteralPath $subDir -Recurse -File -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -notmatch '\.test\.[tj]sx?$' } |
                ForEach-Object { $feFiles.Add($_.FullName) }
        }
    }
    $feHash = Get-FilesDigest -BaseDir $FrontendDir -Files $feFiles.ToArray()
    $installedFeHash = Read-Stamp $FrontendStampFile

    $needFrontendBuild = $Rebuild -or (-not (Test-Path -LiteralPath $DistIndex)) -or (($installedFeHash -ne $feHash) -and (-not $Background))

    if (-not $needFrontendBuild) {
        $StaticDir = $DistDir
        Write-Ok "前端已是最新：$DistDir"
    } else {
        if ($CheckOnly) {
            Write-Warn "前端需要构建（$(if (-not (Test-Path -LiteralPath $DistIndex)) { '尚未构建 frontend\dist' } else { '检测到前端源码有更新' })）"
        }

        $nodeExe = Resolve-Tool -Name "node" -ConfiguredPath $env:REELVAULT_NODE
        $npmCmd = Resolve-Tool -Name "npm.cmd" -ConfiguredPath $env:REELVAULT_NPM
        if (-not $npmCmd) { $npmCmd = Resolve-Tool -Name "npm" -ConfiguredPath $env:REELVAULT_NPM }
        if (-not $nodeExe -or -not $npmCmd) {
            Fail "前端需要构建，但未找到 Node.js / npm" @(
                "未检测到预编译的 frontend\dist\index.html（或前端源码已更新），需要 Node.js ($MinNodeVersion+) 执行构建。"
            ) @(
                "在 PowerShell 中安装 Node.js LTS：winget install --id OpenJS.NodeJS.LTS -e",
                "或前往 https://nodejs.org/ 下载安装 LTS 版本后重新运行本脚本",
                "如果你不想安装 Node.js，可改用已预编译好的 Release 发布包（含 static\index.html）"
            )
        }

        $nodeVerRes = Invoke-NativeCommand -FilePath $nodeExe -Arguments @("-v") -WorkingDirectory $FrontendDir -CaptureOutput
        $nodeVer = Parse-SemVer $nodeVerRes.Output
        if ($nodeVer -and $nodeVer -lt $MinNodeVersion) {
            Fail "Node.js 版本过低：v$nodeVer（需要 >= v$MinNodeVersion）" @(
                "当前前端使用 Vite 8 / React 19，旧版 Node.js 无法完成构建。"
            ) @(
                "升级 Node.js LTS：winget upgrade --id OpenJS.NodeJS.LTS -e（或到 https://nodejs.org/ 下载最新 LTS）",
                "升级完成后重新运行 .\deploy\windows\start.cmd"
            )
        }
        Write-Ok "Node.js 就绪：$(($nodeVerRes.Output).Trim())"

        if (-not $CheckOnly) {
            $nodeModulesDir = Join-Path $FrontendDir "node_modules"
            $lockFile = Join-Path $FrontendDir "package-lock.json"
            $lockStampFile = Join-Path $nodeModulesDir ".reelvault-lock.sha256"
            $lockHash = if (Test-Path -LiteralPath $lockFile) { Get-FilesDigest -BaseDir $FrontendDir -Files @($lockFile) } else { "" }
            $installedLockHash = Read-Stamp $lockStampFile

            if (-not (Test-Path -LiteralPath $nodeModulesDir) -or ($lockHash -and $installedLockHash -ne $lockHash)) {
                Write-Host "  -> 正在安装前端依赖（npm ci，首次约需 30-60 秒）..." -ForegroundColor Yellow
                $npmArgs = if (Test-Path -LiteralPath $lockFile) { @("ci", "--no-audit", "--no-fund") } else { @("install", "--no-audit", "--no-fund") }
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
            if ($buildRes.ExitCode -ne 0 -or -not (Test-Path -LiteralPath $DistIndex)) {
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
        if (Test-Path -LiteralPath $p) { $rsFiles.Add($p) }
    }
    $srcDir = Join-Path $ServerDir "src"
    if (Test-Path -LiteralPath $srcDir) {
        Get-ChildItem -LiteralPath $srcDir -Recurse -File -Filter "*.rs" -ErrorAction SilentlyContinue |
            ForEach-Object { $rsFiles.Add($_.FullName) }
    }
    $rsHash = Get-FilesDigest -BaseDir $ServerDir -Files $rsFiles.ToArray()
    $installedRsHash = Read-Stamp $BackendStampFile

    $needBackendBuild = $Rebuild -or (-not (Test-Path -LiteralPath $ReleaseBin)) -or (($installedRsHash -ne $rsHash) -and (-not $Background))

    if (-not $needBackendBuild) {
        $Binary = $ReleaseBin
        Write-Ok "后端二进制已是最新：$ReleaseBin"
    } else {
        if ($CheckOnly) {
            Write-Warn "Rust 后端需要编译（$(if (-not (Test-Path -LiteralPath $ReleaseBin)) { '尚未编译 reelvault.exe' } else { '检测到 server 源码有更新' })）"
        }

        $cargoExe = Resolve-Tool -Name "cargo" -ConfiguredPath $env:REELVAULT_CARGO
        $rustcExe = Resolve-Tool -Name "rustc" -ConfiguredPath $env:REELVAULT_RUSTC
        if (-not $cargoExe -or -not $rustcExe) {
            Fail "后端需要编译，但未找到 Rust 工具链（cargo / rustc）" @(
                "未找到预编译的 reelvault.exe（或源码已更新），需要 Rust >= $MinRustVersion 编译单文件后端。"
            ) @(
                "安装 Rust：winget install --id Rustlang.Rustup -e（或访问 https://rustup.rs 下载 rustup-init.exe）",
                "安装 Visual Studio Build Tools（勾选「使用 C++ 的桌面开发」）：winget install --id Microsoft.VisualStudio.2022.BuildTools -e --interactive",
                "安装完成后重新打开终端并再次运行 .\deploy\windows\start.cmd"
            )
        }

        $rustcVerRes = Invoke-NativeCommand -FilePath $rustcExe -Arguments @("--version") -WorkingDirectory $ServerDir -CaptureOutput
        $rustcVer = Parse-SemVer $rustcVerRes.Output
        if ($rustcVer -and $rustcVer -lt $MinRustVersion) {
            Fail "Rust 版本过低：$rustcVer（需要 >= $MinRustVersion）" @(
                "server\Cargo.toml 使用 Rust 2024 edition，要求 rustc >= $MinRustVersion。"
            ) @(
                "在终端中升级工具链：rustup update stable",
                "升级完成后重新运行 .\deploy\windows\start.cmd"
            )
        }
        Write-Ok "Rust 工具链就绪：$(($rustcVerRes.Output).Trim())"

        # Check active host target; MSVC target requires Visual Studio C++ Build Tools (cl.exe / link.exe) for bundled SQLite.
        $hostInfo = Invoke-NativeCommand -FilePath $rustcExe -Arguments @("-vV") -WorkingDirectory $ServerDir -CaptureOutput
        $isMsvcTarget = ($hostInfo.Output -match 'host:\s*\S+msvc')
        if ($isMsvcTarget -and -not (Test-MsvcToolchain)) {
            Fail "未检测到 Visual Studio C++ 生成工具（MSVC / Windows SDK）" @(
                "当前 Rust 目标为 Windows MSVC，编译内置 SQLite（libsqlite3-sys）与链接二进制需要 cl.exe / link.exe 与 Windows SDK。"
            ) @(
                "运行安装：winget install --id Microsoft.VisualStudio.2022.BuildTools -e --interactive",
                "在 Visual Studio Installer 中勾选「使用 C++ 的桌面开发」（确保包含 MSVC v143 与 Windows SDK）",
                "安装完成后重新运行 .\deploy\windows\start.cmd"
            )
        }
        if ($isMsvcTarget) { Write-Ok "检测到 Visual Studio C++ (MSVC) 编译工具" }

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
            if (Test-Path -LiteralPath (Join-Path $ServerDir "Cargo.lock")) { $cargoArgs += "--locked" }
            $cargoRes = Invoke-NativeCommand -FilePath $cargoExe -Arguments $cargoArgs -WorkingDirectory $ServerDir
            if ($cargoRes.ExitCode -ne 0 -or -not (Test-Path -LiteralPath $ReleaseBin)) {
                Fail "Rust 后端编译失败（cargo build --release 退出码 $($cargoRes.ExitCode)）" @(
                    "请查看上方 cargo / rustc / link.exe 输出的具体错误。"
                ) @(
                    "若是 crates.io 下载超时/失败，请检查网络或代理，或在 %USERPROFILE%\.cargo\config.toml 配置镜像源",
                    "若是 link.exe / cl.exe / kernel32.lib 报错，请安装或修复 Visual Studio Build Tools 的「使用 C++ 的桌面开发」与 Windows SDK",
                    "若是 edition2024 报错，请执行 rustup update stable 升级到 Rust $MinRustVersion+",
                    "若提示 Access is denied / 拒绝访问，请确认没有旧的 reelvault.exe 在后台运行，并将目录加入 Windows Defender 排除项"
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
    if (Test-Path -LiteralPath $EnvFile) {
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
            if (Test-Path -LiteralPath $logCandidate) {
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
        if (Test-Path -LiteralPath $Log) { Move-Item -Force -LiteralPath $Log -Destination "$Log.1" }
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
