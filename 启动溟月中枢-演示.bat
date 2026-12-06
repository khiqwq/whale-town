@echo off
chcp 65001 >nul
cd /d "%~dp0"
set PYTHONIOENCODING=utf-8

if exist "target\release\mingyue.exe" (
    echo [Rust 极速引擎 · 离线演示模式] 内置沙盒世界，不连真服，零网络亦可完整体验全链路。
    "target\release\mingyue.exe" --demo --port 8790 %*
    goto :end
)

if exist "dist\windows\mingyue.exe" (
    echo [Rust 极速引擎 · 离线演示模式] 内置沙盒世界，不连真服，零网络亦可完整体验全链路。
    "dist\windows\mingyue.exe" --demo --port 8790 %*
    goto :end
)

where cargo >nul 2>nul
if %ERRORLEVEL% EQU 0 (
    echo [首次启动] 正在编译原生极速版 mingyue.exe...
    cargo build --release -p mingyue-server --bin mingyue
    if exist "target\release\mingyue.exe" (
        "target\release\mingyue.exe" --demo --port 8790 %*
        goto :end
    )
)

echo 未找到预编译版 mingyue.exe 或 Rust 工具链（cargo）。请从 GitHub Releases 下载 mingyue.exe 或安装 Rustup。

:end
if not "%MINGYUE_NO_PAUSE%"=="1" pause
