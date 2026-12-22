@echo off
setlocal
chcp 65001 >nul
title 开放书库
echo 正在连接开放书库…
call "%~dp0app\run.cmd" serve --open
if errorlevel 1 (
  echo 请保留上方提示，按任意键关闭窗口。
  pause >nul
  exit /b 1
)
exit /b 0
