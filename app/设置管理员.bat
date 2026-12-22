@echo off
setlocal
call "%~dp0run.cmd" password
set "RESULT=%errorlevel%"
pause
exit /b %RESULT%
