@echo off
setlocal
set "SCRIPT_DIR=%~dp0"
set "KEY_FILE=%~1"

if "%KEY_FILE%"=="" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT_DIR%setup_org_secrets.ps1"
) else (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT_DIR%setup_org_secrets.ps1" -KeyFile "%KEY_FILE%"
)
