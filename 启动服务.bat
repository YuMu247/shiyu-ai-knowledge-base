@echo off
chcp 65001 >nul
cd /d "%~dp0"
echo.
echo  ============================================
echo    视频转文字 · Web 转录服务
echo  ============================================
echo.
echo   正在启动，请稍候...
echo   启动后请用浏览器打开:  http://localhost:8000
echo.
echo   提示：此窗口请保持开启，关闭窗口即停止服务
echo.
REM 优先用 PATH 里的 python;本机开发环境用 D:\python123(若存在)
set "PY=python"
if exist "D:\python123\tools\python.exe" set "PY=D:\python123\tools\python.exe"
"%PY%" run.py
pause
