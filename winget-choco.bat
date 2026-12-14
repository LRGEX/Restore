@echo off
title LRGEX Restore - Winget + Chocolatey Submission
color 0E

echo ========================================
echo   LRGEX Restore - Package Submission
echo ========================================
echo.
echo This generates winget manifests + chocolatey package
echo for the CURRENTLY DEPLOYED version.
echo.
echo Make sure deploy.ps1 has been run first!
echo.
echo Press any key to continue...
pause >nul

echo.
echo Running winget-choco.ps1...
echo.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0winget-choco.ps1"

echo.
echo ========================================
echo   Done. Check the report above.
echo ========================================
echo.
echo Press any key to close...
pause >nul
