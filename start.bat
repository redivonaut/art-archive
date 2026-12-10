@echo off
cd /d "%~dp0"
where node >nul 2>nul
if errorlevel 1 (
  echo Node.js is not installed or not on PATH. Get it from https://nodejs.org
  pause
  exit /b 1
)
start "Art Archive Server" /MIN cmd /c "node server.js"
timeout /t 2 /nobreak >nul
start "" http://localhost:8787
echo Art Archive is running at http://localhost:8787
echo Close the minimized "Art Archive Server" window to stop it.
timeout /t 4 /nobreak >nul
