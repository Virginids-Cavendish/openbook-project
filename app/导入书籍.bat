@echo off
setlocal
call "%~dp0run.cmd" import-interactive
set "RESULT=%errorlevel%"
pause
exit /b %RESULT%
