@echo off
cd /d "%~dp0"
set "EXE=art-archive.exe"
if not exist "%EXE%" set "EXE=target\release\art-archive.exe"
if not exist "%EXE%" (
  echo art-archive.exe not found.
  echo Build it once with:  cargo build --release
  pause
  exit /b 1
)
start "Art Archive Server" /MIN cmd /c "%EXE%"
timeout /t 2 /nobreak >nul
start "" http://localhost:8787
echo Art Archive is running at http://localhost:8787
echo Close the minimized "Art Archive Server" window to stop it.
timeout /t 4 /nobreak >nul
