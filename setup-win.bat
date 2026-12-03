@echo off
setlocal
cd /d "%~dp0"

if not exist "uv.exe" (
    echo [1/2] Downloading uv.exe...
    powershell -NoProfile -ExecutionPolicy Bypass -Command ^
        "Invoke-WebRequest -Uri 'https://github.com/astral-sh/uv/releases/latest/download/uv-x86_64-pc-windows-msvc.zip' -OutFile 'uv.zip'; Expand-Archive -Path 'uv.zip' -DestinationPath '.' -Force; Remove-Item 'uv.zip'"
    if errorlevel 1 (
        echo Failed to download uv. Check your internet connection.
        pause
        exit /b 1
    )
)

echo [2/2] Syncing Python environment...
.\uv.exe sync

echo Done! Start the app with: .\uv.exe run tello-llm
pause