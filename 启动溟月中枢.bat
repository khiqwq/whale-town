@echo off
chcp 65001 >nul
cd /d "%~dp0"

if exist "mingyue.exe" (
    echo [散装目录模式 · Rust 极速引擎] 启动溟月中枢（首次运行自动弹出浏览器 OOBE 向导）...
    "mingyue.exe" %*
    goto :end
)

if exist "target\release\mingyue.exe" (
    echo [散装目录模式 · Rust 极速引擎] 启动溟月中枢（默认观察演练模式；切实盘可在看板切换或加 --live）...
    "target\release\mingyue.exe" %*
    goto :end
)

where cargo >nul 2>nul
if %ERRORLEVEL% EQU 0 (
    echo [首次启动] 检测到 Rust 工具链，正在编译原生极速版 mingyue.exe...
    cargo build --release -p mingyue-server
    if exist "target\release\mingyue.exe" (
        "target\release\mingyue.exe" %*
        goto :end
    )
)

echo [提示] 未找到 mingyue.exe 或 Rust 编译环境（cargo）。
echo 请从 GitHub Releases 下载预编译 mingyue.exe 放入当前散装目录，或安装 Rust: https://rustup.rs

:end
if not "%MINGYUE_NO_PAUSE%"=="1" pause
