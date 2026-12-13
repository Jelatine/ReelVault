<#
.SYNOPSIS
  在 Windows 上原生运行 ReelVault，或注册为登录后自动启动的后台任务。

.EXAMPLE
  .\deploy\windows\start.cmd                          # 前台运行，数据在 %USERPROFILE%\ReelVault
  .\deploy\windows\start.cmd -DataDir D:\ReelVault    # 指定数据目录
  .\deploy\windows\start.cmd -Install -DataDir D:\ReelVault   # 登录后自动在后台运行
  .\deploy\windows\start.cmd -Uninstall               # 删除后台任务

  其他配置（如 REELVAULT_WORKERS、REELVAULT_FFMPEG）写在数据目录的 reelvault.env 中，
  每行一个 NAME=value。后台任务不使用终端里临时添加的 PATH；uv 或 ffmpeg
  不在系统 PATH 中时，用 REELVAULT_UV、REELVAULT_FFMPEG、REELVAULT_FFPROBE 指定完整路径。
#>
param(
    [string]$DataDir = (Join-Path $env:USERPROFILE "ReelVault"),
    [int]$Port = 34123,
    [switch]$Install,
    [switch]$Uninstall,
    # Used by the scheduled task: write output to log files instead of the console.
    [switch]$Background
)

$ErrorActionPreference = "Stop"
$TaskName = "ReelVault"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$Backend = Join-Path $Root "backend"
$DataDir = [System.IO.Path]::GetFullPath($DataDir)
$Log = Join-Path $DataDir "reelvault.log"

function Fail([string]$Message) {
    # A hidden background task has no console; leave the reason in the log.
    if ($Background) { Add-Content -Encoding UTF8 -Path $Log -Value $Message }
    Write-Host $Message -ForegroundColor Red
    exit 1
}

function Stop-Task {
    if (-not (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue)) { return $false }
    Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
    # Stopping the task ends PowerShell; the server it started may outlive it.
    Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue |
        ForEach-Object { Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue } |
        Where-Object { $_.ProcessName -eq "python" } |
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

$Uv = if ($env:REELVAULT_UV) { $env:REELVAULT_UV } else { "uv" }
if (-not (Get-Command $Uv -ErrorAction SilentlyContinue)) {
    Fail ("找不到 uv。安装：winget install --id astral-sh.uv -e，然后重新打开终端；" +
          "或在 $EnvFile 中设置 REELVAULT_UV=完整路径")
}

foreach ($tool in @("ffmpeg", "ffprobe")) {
    $configured = [Environment]::GetEnvironmentVariable("REELVAULT_$($tool.ToUpper())")
    if (-not ($configured -or (Get-Command $tool -ErrorAction SilentlyContinue))) {
        Fail ("找不到 $tool。安装：winget install --id Gyan.FFmpeg -e，然后重新打开终端；" +
              "或在 $EnvFile 中设置 REELVAULT_$($tool.ToUpper())=完整路径")
    }
}

$static = @(
    (Join-Path $Backend "reelvault\static\index.html"),
    (Join-Path $Root "frontend\dist\index.html")
) | Where-Object { Test-Path $_ }
if (-not $static) {
    Fail "尚未构建前端。使用发布包，或在源码目录运行：cd frontend; npm ci; npm run build"
}

$Native = Join-Path $Root "native"
$NativeLib = Join-Path $Native "src\lib.rs"
$NativeMedia = Join-Path $Native "src\media.rs"
if (-not (Test-Path (Join-Path $Native "Cargo.toml"))) {
    Fail "缺少 native 目录。请下载包含 native 源码的完整发布包或仓库，解压后重新运行 deploy\windows\start.cmd。"
}
if (-not (Test-Path $NativeMedia) -or -not (Select-String -Path $NativeLib -Pattern "serve_media" -Quiet)) {
    Fail @"
native 源码过旧或不完整（缺少 serve_media / media.rs）。
请在仓库根目录执行 git pull 获取最新代码后再启动。
"@
}

Set-Location $Backend
$env:CARGO_NET_OFFLINE = "true"
$Python = Join-Path $Backend ".venv\Scripts\python.exe"
# Avoid `uv sync` on every launch: it would remove the separately installed native wheel.
if (-not (Test-Path $Python)) {
    Write-Host "正在创建 Python 环境..."
    & $Uv sync --offline --frozen --no-dev
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $Python)) {
        Fail "uv sync 失败，未找到 backend\.venv\Scripts\python.exe。"
    }
}

# Match native/pyproject.toml's uv cache keys. Include paths to detect renames.
$hashCode = @'
import hashlib
import sys
from pathlib import Path

root = Path(sys.argv[1])
digest = hashlib.sha256()
files = [root / name for name in ('Cargo.toml', 'Cargo.lock', 'pyproject.toml')]
for path in files + sorted((root / 'src').rglob('*.rs')):
    digest.update(path.relative_to(root).as_posix().encode('utf-8') + b'\0')
    digest.update(hashlib.sha256(path.read_bytes()).digest())
print(digest.hexdigest())
'@
$sourceHash = & $Python -c $hashCode $Native
if ($LASTEXITCODE -ne 0 -or $sourceHash -notmatch '^[0-9a-f]{64}$') {
    Fail "无法计算 Rust 源码哈希，服务未启动。"
}
$stamp = Join-Path $Backend ".venv\reelvault-native.sha256"
$installedHash = if (Test-Path -LiteralPath $stamp) { Get-Content -LiteralPath $stamp -Raw }

$check = @"
import json, reelvault_native as n
assert hasattr(n, 'serve_media'), f'serve_media missing in {getattr(n, "__file__", n)}: {dir(n)}'
n.parse_timing(json.dumps(dict(frames=[])).encode())
print('ok', n.__file__)
"@
# Windows PowerShell treats native stderr as errors when ErrorActionPreference=Stop.
# Probe via a temp script + Start-Process: multiline `python -c` is mangled by ArgumentList.
function Test-NativeExtension([string]$Interpreter, [string]$Code) {
    $id = [guid]::NewGuid().ToString("n")
    $script = Join-Path $env:TEMP ("rv-native-check-{0}.py" -f $id)
    $out = Join-Path $env:TEMP ("rv-native-check-{0}.out" -f $id)
    $err = Join-Path $env:TEMP ("rv-native-check-{0}.err" -f $id)
    try {
        # PS 5.1 "UTF8" adds a BOM that can break `python -c`-style probes; write raw UTF-8.
        $utf8 = New-Object System.Text.UTF8Encoding $false
        [System.IO.File]::WriteAllText($script, $Code, $utf8)
        $p = Start-Process -FilePath $Interpreter -ArgumentList @($script) -Wait -PassThru `
            -NoNewWindow -RedirectStandardOutput $out -RedirectStandardError $err
        if ($null -eq $p.ExitCode) { return 1 }
        return $p.ExitCode
    } finally {
        Remove-Item -Force -ErrorAction SilentlyContinue $script, $out, $err
    }
}
if ($installedHash -ne $sourceHash -or (Test-NativeExtension $Python $check) -ne 0) {
    # A failed reinstall may leave a different wheel in the venv.
    if (Test-Path -LiteralPath $stamp) { Remove-Item -LiteralPath $stamp }
    Write-Host "正在编译并重装 Rust 扩展（含本地播放），首次或升级时需要几分钟..."
    # uv/maturin/cargo print progress on stderr; with Stop that becomes NativeCommandError.
    $prevAction = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        # Stale 0.1.0 wheels only had parse_timing; 0.2.0 includes serve_media.
        & $Uv cache clean reelvault-native | Out-Null
        Set-Location $Native
        if (Get-Command uvx -ErrorAction SilentlyContinue) {
            & uvx --offline maturin==1.16.0 build --locked --release -i $Python
        } else {
            & $Uv tool run --from maturin==1.16.0 maturin build --locked --release -i $Python
        }
        $buildCode = $LASTEXITCODE
        if ($buildCode -ne 0) {
            Fail @"
Rust 扩展编译失败，服务未启动。请在 PowerShell 中检查：
1. 安装 Rust：winget install --id Rustlang.Rustup -e
2. 安装 Visual Studio Build Tools：winget install --id Microsoft.VisualStudio.2022.BuildTools -e --interactive
   在安装器中勾选「使用 C++ 的桌面开发」，包含 MSVC 和 Windows SDK。
3. 重新打开终端，执行 cargo --version 与 rustc --version，再重试 start.cmd。
   若仍失败，请查看上方 maturin/cargo 的具体错误。
"@
        }
        Set-Location $Backend
        $wheels = Join-Path $Native "target\wheels"
        & $Uv pip install --python $Python --reinstall --no-index --find-links $wheels "reelvault-native==0.2.0"
        if ($LASTEXITCODE -ne 0) {
            Fail "Rust 扩展安装失败（reelvault-native==0.2.0）。请查看上方 uv pip 输出。"
        }
    } finally {
        $ErrorActionPreference = $prevAction
    }
    if ((Test-NativeExtension $Python $check) -ne 0) {
        $prevAction = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        try { & $Python -c $check } finally { $ErrorActionPreference = $prevAction }
        Fail "Rust 扩展已安装但仍缺少 serve_media。请把上面的 Python 报错完整复制以便排查。"
    }
    Set-Content -LiteralPath $stamp -Value $sourceHash -Encoding Ascii -NoNewline
}
Write-Host "Rust 扩展已就绪（含本地播放），HTTP 服务由 Python 提供。"
# Use the project venv (with the reinstalled native wheel), not --with path cache.
$uvArgs = @("run", "--offline", "--frozen", "--no-dev", "python", "-m", "reelvault")

# ------------------------------------------------------------------ install

if ($Install) {
    $arguments = "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass " +
        "-File `"$PSCommandPath`" -Background -DataDir `"$DataDir`" -Port $Port"
    $action = New-ScheduledTaskAction -Execute "powershell.exe" -Argument $arguments `
        -WorkingDirectory $Backend
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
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
$env:REELVAULT_PORT = "$Port"
# UTF-8 for logs and files, as on Linux.
$env:PYTHONUTF8 = "1"

while ($true) {
    if ($Background) {
        if (Test-Path $Log) { Move-Item -Force $Log "$Log.1" }
        # Windows PowerShell joins -ArgumentList unquoted; paths may contain spaces.
        $quoted = ($uvArgs | ForEach-Object { '"' + $_ + '"' }) -join " "
        $process = Start-Process -FilePath $Uv -ArgumentList $quoted -NoNewWindow -Wait -PassThru `
            -RedirectStandardOutput "$Log.out" -RedirectStandardError $Log
        $code = $process.ExitCode
    } else {
        Write-Host "ReelVault：http://localhost:$Port   数据目录：$DataDir   Ctrl+C 停止"
        & $Uv @uvArgs
        $code = $LASTEXITCODE
    }
    if ($Background -and $code -ne 0) {
        # Like systemd Restart=on-failure: retry after a crash, keep a clean stop.
        Start-Sleep -Seconds 5
    } else {
        exit $code
    }
}
