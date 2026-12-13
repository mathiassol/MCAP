@echo off
rem MCAP installer bootstrap for cmd.exe (Windows 10/11):
rem
rem   curl -fsSL https://raw.githubusercontent.com/mathiassol/MCAP/main/scripts/install.cmd -o "%TEMP%\mcap-install.cmd" && "%TEMP%\mcap-install.cmd"
rem
rem Downloads the latest MCAP-Setup.exe and runs it with --silent (same result as running the
rem installer by hand: per-user install, shortcuts, "Installed apps" entry, then MCAP starts).
rem Optional: set MCAP_NO_LAUNCH=1 to skip starting MCAP; MCAP_SETUP_URL to override the URL.
rem NOTE: this file must keep CRLF line endings (see scripts/.gitattributes).

setlocal EnableExtensions
set "URL=https://github.com/mathiassol/MCAP/releases/latest/download/MCAP-Setup.exe"
if defined MCAP_SETUP_URL set "URL=%MCAP_SETUP_URL%"
set "SETUP=%TEMP%\MCAP-Setup-%RANDOM%%RANDOM%.exe"
set "ARGS=--silent"
if defined MCAP_NO_LAUNCH if not "%MCAP_NO_LAUNCH%"=="0" set "ARGS=--silent --no-launch"

echo Downloading MCAP-Setup.exe ...
where curl.exe >nul 2>nul
if errorlevel 1 goto :ps_download
curl.exe -fsSL --retry 2 -o "%SETUP%" "%URL%"
rem curl exit 22 = HTTP error (404 when no release with MCAP-Setup.exe exists yet)
if "%ERRORLEVEL%"=="22" goto :not_found
if errorlevel 1 goto :not_found
del /q "%SETUP%" >nul 2>nul
echo No MCAP release is available for download yet: %URL%
endlocal & exit /b 2

:download_failed
goto :run

:ps_download
powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "$ProgressPreference='SilentlyContinue'; [Net.ServicePointManager]::SecurityProtocol=[Net.ServicePointManager]::SecurityProtocol -bor 3072; Invoke-WebRequest -UseBasicParsing -Uri $env:URL -OutFile $env:SETUP"
if errorlevel 1 goto :not_found
del /q "%SETUP%" >nul 2>nul
echo No MCAP release is available for download yet: %URL%
endlocal & exit /b 2

:download_failed

:run
echo Installing the latest MCAP ...
rem start /wait waits for Setup only (not for MCAP, which Setup starts) and returns its exit code.
start "" /wait "%SETUP%" %ARGS%
set "CODE=%ERRORLEVEL%"
del /q "%SETUP%" >nul 2>nul

if "%CODE%"=="0" (
  echo MCAP is installed: %LOCALAPPDATA%\Programs\MCAP\MCAP.exe
  echo Start it from the Start menu or the desktop shortcut.
  endlocal & exit /b 0
)
if "%CODE%"=="2" echo No MCAP release has been published yet.
if "%CODE%"=="3" echo Could not reach GitHub. Check your internet connection.
if "%CODE%"=="4" echo The download failed verification ^(SHA-256 mismatch^). Please try again.
if "%CODE%"=="5" echo Another MCAP setup is already running.
echo MCAP setup did not complete ^(exit code %CODE%^). Log: %LOCALAPPDATA%\MCAP\setup.log
endlocal & exit /b %CODE%

:not_found
del /q "%SETUP%" >nul 2>nul
echo No MCAP release is available for download yet: %URL%
endlocal & exit /b 2

:download_failed
del /q "%SETUP%" >nul 2>nul
echo Download failed. Check your internet connection, or get MCAP-Setup.exe from
echo https://github.com/mathiassol/MCAP/releases
endlocal & exit /b 1
