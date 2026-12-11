@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0tools\launch-preset.ps1" -Name serie-x %*
pause
