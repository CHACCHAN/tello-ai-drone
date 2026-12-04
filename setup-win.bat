@echo off
setlocal
cd /d "%~dp0"

rem Use python.org's signed NuGet Python in .python\ instead of uv-managed Python,
rem because Smart App Control blocks uv's unsigned python.exe.
set UV_PYTHON_DOWNLOADS=never

if not exist "uv.exe" (
    echo [1/3] Downloading uv.exe...
    powershell -NoProfile -ExecutionPolicy Bypass -Command ^
        "$ErrorActionPreference='Stop'; Invoke-WebRequest -Uri 'https://github.com/astral-sh/uv/releases/latest/download/uv-x86_64-pc-windows-msvc.zip' -OutFile 'uv.zip'; Expand-Archive -Path 'uv.zip' -DestinationPath '.' -Force; Remove-Item 'uv.zip'"
    if errorlevel 1 goto :fail_uv
)

if not exist ".python\python.exe" (
    echo [2/3] Downloading Python from python.org NuGet...
    powershell -NoProfile -ExecutionPolicy Bypass -Command ^
        "$ErrorActionPreference='Stop'; $minor=(Get-Content '.python-version' -TotalCount 1).Trim(); $pat='^'+[regex]::Escape($minor)+'\.\d+$'; $v=(Invoke-RestMethod 'https://api.nuget.org/v3-flatcontainer/python/index.json').versions | Where-Object { $_ -match $pat } | Sort-Object { [version]$_ } | Select-Object -Last 1; if (-not $v) { throw ('no Python ' + $minor + ' on NuGet') }; Write-Host ('  Python ' + $v); Invoke-WebRequest ('https://api.nuget.org/v3-flatcontainer/python/'+$v+'/python.'+$v+'.nupkg') -OutFile 'python.zip'; Expand-Archive 'python.zip' '.python-tmp' -Force; Move-Item '.python-tmp\tools' '.python'; Remove-Item -Recurse -Force '.python-tmp','python.zip'"
    if errorlevel 1 goto :fail_python
)

echo [3/3] Syncing Python environment...
.\uv.exe sync --python .python\python.exe
if errorlevel 1 goto :fail_sync

echo.
echo Done! Start the app with: .\uv.exe run python -m tello_llm.main
echo Models (first time):      .\uv.exe run python -m tello_llm.model_fetch
pause
exit /b 0

:fail_uv
echo Failed to download uv. Check your internet connection.
pause
exit /b 1

:fail_python
echo Failed to get Python. Check your internet connection.
pause
exit /b 1

:fail_sync
echo uv sync failed. If .venv was made with another Python, delete .venv and run this again.
pause
exit /b 1
