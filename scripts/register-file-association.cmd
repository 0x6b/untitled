@echo off
setlocal DisableDelayedExpansion
set "EXE=%~dp0guntitled.exe"
if not exist "%EXE%" (
  echo Place this script next to guntitled.exe before running it.
  exit /b 1
)

setlocal EnableDelayedExpansion
set "CLASS=HKCU\Software\Classes\untitled.Markdown"
set "CAPS=Software\untitled\Capabilities"
reg add "%CLASS%" /ve /d "Markdown Document" /f >nul || exit /b 1
reg add "%CLASS%\DefaultIcon" /ve /d "\"!EXE!\",0" /f >nul || exit /b 1
reg add "%CLASS%\shell\open\command" /ve /d "\"!EXE!\" \"%%1\"" /f >nul || exit /b 1
reg add "HKCU\Software\Classes\.md\OpenWithProgids" /v "untitled.Markdown" /t REG_NONE /d "" /f >nul || exit /b 1
reg add "HKCU\%CAPS%" /v ApplicationName /d untitled /f >nul || exit /b 1
reg add "HKCU\%CAPS%" /v ApplicationDescription /d "Markdown editor" /f >nul || exit /b 1
reg add "HKCU\%CAPS%\FileAssociations" /v .md /d untitled.Markdown /f >nul || exit /b 1
reg add "HKCU\Software\RegisteredApplications" /v untitled /d "%CAPS%" /f >nul || exit /b 1

echo Registered untitled for .md files. To make it the default, choose it in Windows Default Apps.
