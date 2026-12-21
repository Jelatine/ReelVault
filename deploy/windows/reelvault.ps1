<#
.SYNOPSIS
  在 Windows 上原生运行 ReelVault（单文件 Rust 二进制），或注册为登录后自动启动的后台任务。

.EXAMPLE
  .\deploy\windows\start.cmd                          # 前台运行，数据在 %USERPROFILE%\ReelVault
  .\deploy\windows\start.cmd -DataDir D:\ReelVault    # 指定数据目录
  .\deploy\windows\start.cmd -Install -DataDir D:\ReelVault   # 登录后自动在后台运行
  .\deploy\windows\start.cmd -Uninstall               # 删除后台任务

  其他配置（如 REELVAULT_WORKERS、REELVAULT_LOCAL_NO_AUTH、REELVAULT_FFMPEG）写在数据目录的
  reelvault.env 中，每行一个 NAME=value。
#>
param(
    [string]$DataDir = (Join-Path $env:USERPROFILE "ReelVault"),
    [int]$Port = 34123,
    [switch]$Install,
    [switch]$Uninstall,
    [switch]$Background
)

$ErrorActionPreference = "Stop"
$TaskName = "ReelVault"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$ServerDir = Join-Path $Root "server"
$DataDir = [System.IO.Path]::GetFullPath($DataDir)
$Log = Join-Path $DataDir "reelvault.log"

function Fail([string]$Message) {
    if ($Background) { Add-Content -Encoding UTF8 -Path $Log -Value $Message }
    Write-Host $Message -ForegroundColor Red
    exit 1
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

if ($Uninstall) {
    if (Stop-Task) {
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
        Write-Host "已删除后台任务 $TaskName"
    } else {
        Write-Host "没有找到后台任务 $TaskName"
    }
    exit 0
}

# ------------------------------------------------------------------ checks

New-Item -ItemType Directory -Force -Path $DataDir | Out-Null
$EnvFile = Join-Path $DataDir "reelvault.env"
if (Test-Path $EnvFile) {
    foreach ($line in Get-Content -Encoding UTF8 $EnvFile) {
        $line = $line.Trim()
        if ($line -and -not $line.StartsWith("#") -and $line.Contains("=")) {
            $name, $value = $line.Split("=", 2)
            Set-Item -Path "Env:$($name.Trim())" -Value $value.Trim().Trim('"')
        }
    }
}

foreach ($tool in @("ffmpeg", "ffprobe")) {
    $configured = [Environment]::GetEnvironmentVariable("REELVAULT_$($tool.ToUpper())")
    if (-not ($configured -or (Get-Command $tool -ErrorAction SilentlyContinue))) {
        Fail ("找不到 $tool。安装：winget install --id Gyan.FFmpeg -e，然后重新打开终端；" +
              "或在 $EnvFile 中设置 REELVAULT_$($tool.ToUpper())=完整路径")
    }
}

$StaticDir = @(
    (Join-Path $Root "static"),
    (Join-Path $Root "frontend\dist")
) | Where-Object { Test-Path (Join-Path $_ "index.html") } | Select-Object -First 1
if (-not $StaticDir) {
    Fail "尚未构建前端。使用发布包，或在源码目录运行：cd frontend; npm ci; npm run build"
}

$Binary = @(
    (Join-Path $Root "reelvault.exe"),
    (Join-Path $ServerDir "target\release\reelvault.exe")
) | Where-Object { Test-Path $_ } | Select-Object -First 1

if (-not $Binary) {
    if (-not (Test-Path (Join-Path $ServerDir "Cargo.toml"))) {
        Fail "找不到 reelvault.exe 或 server\Cargo.toml，请使用发布包或完整仓库。"
    }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Fail "未找到预编译的 reelvault.exe，且缺少 cargo。请安装 Rust (https://rustup.rs) 后重新运行。"
    }
    Write-Host "正在编译 reelvault.exe（首次编译需要几分钟）..."
    Push-Location $ServerDir
    try {
        & cargo build --release
        if ($LASTEXITCODE -ne 0) { Fail "cargo build --release 失败。" }
    } finally {
        Pop-Location
    }
    $Binary = Join-Path $ServerDir "target\release\reelvault.exe"
}

# ------------------------------------------------------------------ install

if ($Install) {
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
    Write-Host "ReelVault 已在后台运行，登录后自动启动：http://localhost:$Port"
    Write-Host "数据目录：$DataDir   日志：$Log"
    exit 0
}

# ------------------------------------------------------------------ run

$env:REELVAULT_DATA_DIR = $DataDir
$env:REELVAULT_STATIC_DIR = $StaticDir
$env:REELVAULT_PORT = "$Port"

while ($true) {
    if ($Background) {
        if (Test-Path $Log) { Move-Item -Force $Log "$Log.1" }
        $process = Start-Process -FilePath $Binary -NoNewWindow -Wait -PassThru `
            -WorkingDirectory $Root `
            -RedirectStandardOutput "$Log.out" -RedirectStandardError $Log
        $code = $process.ExitCode
    } else {
        Write-Host "ReelVault：http://localhost:$Port   数据目录：$DataDir   Ctrl+C 停止"
        Push-Location $Root
        try {
            & $Binary
            $code = $LASTEXITCODE
        } finally {
            Pop-Location
        }
    }
    if ($Background -and $code -ne 0) {
        Start-Sleep -Seconds 5
    } else {
        exit $code
    }
}
