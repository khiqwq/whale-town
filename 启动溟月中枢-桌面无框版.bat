@echo off
chcp 65001 >nul
cd /d "%~dp0"

if exist "target\release\mingyue-desktop.exe" (
    start "" "target\release\mingyue-desktop.exe" %*
    exit /b 0
)

if exist "dist\windows\mingyue-desktop.exe" (
    start "" "dist\windows\mingyue-desktop.exe" %*
    exit /b 0
)

where cargo >nul 2>nul
if %ERRORLEVEL% EQU 0 (
    echo [首次启动] 正在编译零控制台 DWM 安全桌面端 mingyue-desktop.exe...
    cargo build --release -p mingyue-server --bin mingyue-desktop
    if exist "target\release\mingyue-desktop.exe" (
        start "" "target\release\mingyue-desktop.exe" %*
        exit /b 0
    )
)

echo 未找到 mingyue-desktop.exe，回退至标准启动器...
call "%~dp0启动溟月中枢.bat" %*
