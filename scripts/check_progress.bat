@echo off
cd /d "%~dp0.."
python scripts\progress_report.py --open
if errorlevel 1 (
    echo.
    echo Progress check failed. Press any key to close...
    pause >nul
)
