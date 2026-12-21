@echo off
setlocal
rem Switch console to UTF-8 so Chinese diagnostics display cleanly in cmd.exe.
chcp 65001 >nul 2>&1

where powershell.exe >nul 2>&1
if errorlevel 1 (
    echo [ReelVault] 找不到 powershell.exe，无法运行启动脚本。
    echo 请确认系统 PATH 包含 %%SystemRoot%%\System32\WindowsPowerShell\v1.0。
    exit /b 1
)

rem Runs reelvault.ps1 without changing the system PowerShell execution policy.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0reelvault.ps1" %*
set "RV_EXIT=%ERRORLEVEL%"
exit /b %RV_EXIT%
