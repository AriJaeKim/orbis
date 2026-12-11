@echo off
setlocal
set "SCRIPT_DIR=%~dp0"
if not exist "%SCRIPT_DIR%install.ps1" goto :missing
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT_DIR%install.ps1" %*
exit /b %ERRORLEVEL%

:missing
echo Orbis install.ps1 was not found next to install.cmd. >&2
echo Run from PowerShell: irm https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.ps1 ^| iex >&2
exit /b 1
