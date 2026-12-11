@echo off
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0launch-preset.ps1" -Name serie-x %*
pause
