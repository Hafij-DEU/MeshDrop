@echo off
rem meshdrop command line (installed in <MeshDrop>\bin, on PATH): the Rust program, or with MESHDROP_ENGINE=ts
rem (or without the program) cli.cjs run by the bundled Electron in Node mode.
setlocal
if "%MESHDROP_ENGINE%"=="ts" goto node
if not exist "%~dp0..\resources\core\meshdrop.exe" goto node
"%~dp0..\resources\core\meshdrop.exe" %*
exit /b %ERRORLEVEL%
:node
set ELECTRON_RUN_AS_NODE=1
"%~dp0..\MeshDrop.exe" "%~dp0..\resources\cli.cjs" %*
