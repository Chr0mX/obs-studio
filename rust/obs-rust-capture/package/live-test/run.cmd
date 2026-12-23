@echo off
rem Captures the primary display for 3 seconds without starting OBS.
rem Usage: run.cmd ["C:\path\to\obs-studio"]
setlocal
set "OBS=%~1"
if "%OBS%"=="" set "OBS=%ProgramFiles%\obs-studio"
if not exist "%OBS%\bin\64bit\obs.dll" (
  echo obs.dll not found in "%OBS%\bin\64bit". Pass the OBS folder as an argument.
  pause
  exit /b 1
)
set "PATH=%OBS%\bin\64bit;%PATH%"
"%~dp0live-test.exe" --include-ignored --nocapture --test-threads=1
pause
