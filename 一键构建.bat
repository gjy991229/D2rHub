@echo off
chcp 65001 >nul
cd /d "%~dp0"
setlocal EnableExtensions
title D2RHub 一键构建

set "ROOT=%~dp0"
set "PROCESSOR_REPO=%ROOT%..\d2r-audio-mod"
set "PROCESSOR_REF=c7968e15014601f52aa3a95f9ee96300dffec0cc"
set "PROCESSOR_URL=https://github.com/gjy991229/d2r-audio-mod.git"

:MAIN
cls
echo ============================================================
echo   D2RHub 一键构建脚本
echo ============================================================
echo   项目目录   : %ROOT%
echo   加工器源码 : %PROCESSOR_REPO%
echo   固定提交   : %PROCESSOR_REF%
echo ------------------------------------------------------------
echo   [1] 安装／校验前端依赖              npm ci
echo   [2] 拉取或更新内置加工器源码        d2r-audio-mod
echo   [3] 构建内置加工器并生成 SHA-256 清单
echo   [4] 校验内置加工器
echo   [5] 构建 NSIS 安装包（使用已构建加工器）
echo   [6] 一键完整构建 = 1 + 2 + 3 + 4 + 5
echo   [7] 查看加工器诊断（期望/实际 SHA-256）
echo   [8] 从现成 d2r-audio-mod.exe 修复内置加工器
echo   [9] 启动前端开发模式                npm run dev
echo ------------------------------------------------------------
echo   [0] 退出
echo.
set "SEL="
set /p "SEL=请选择编号后回车: "
if "%SEL%"=="0" goto END
if "%SEL%"=="1" goto NPM_INSTALL
if "%SEL%"=="2" goto CLONE_PROCESSOR
if "%SEL%"=="3" goto BUILD_PROCESSOR
if "%SEL%"=="4" goto CHECK_PROCESSOR
if "%SEL%"=="5" goto BUILD_NSIS
if "%SEL%"=="6" goto FULL_BUILD
if "%SEL%"=="7" goto DIAG_PROCESSOR
if "%SEL%"=="8" goto REPAIR_PROCESSOR
if "%SEL%"=="9" goto DEV
goto MAIN

:NPM_INSTALL
call :RUN npm ci
if errorlevel 1 goto FAIL
goto DONE

:CLONE_PROCESSOR
echo.
echo   目标目录: %PROCESSOR_REPO%
if not exist "%PROCESSOR_REPO%\.git" (
  echo   未检测到本地仓库，正在克隆...
  call :RUN git clone "%PROCESSOR_URL%" "%PROCESSOR_REPO%"
  if errorlevel 1 goto FAIL
) else (
  call :RUN git -C "%PROCESSOR_REPO%" fetch origin
  if errorlevel 1 goto FAIL
)
call :RUN git -C "%PROCESSOR_REPO%" checkout --detach %PROCESSOR_REF%
if errorlevel 1 goto FAIL
goto DONE

:BUILD_PROCESSOR
if not exist "%PROCESSOR_REPO%" (
  echo [失败] 找不到加工器源码目录: %PROCESSOR_REPO%
  echo         请先选 [2] 拉取源码。
  goto FAIL
)
set "D2RHUB_PROCESSOR_REPO=%PROCESSOR_REPO%"
set "D2RHUB_PROCESSOR_PREBUILT="
call :RUN npm run build:processor
set "RC=%errorlevel%"
set "D2RHUB_PROCESSOR_REPO="
set "D2RHUB_PROCESSOR_PREBUILT="
if not "%RC%"=="0" goto FAIL
goto DONE

:CHECK_PROCESSOR
if not exist "%PROCESSOR_REPO%" (
  echo [失败] 找不到加工器源码目录: %PROCESSOR_REPO%
  echo         请先选 [2] 拉取源码。
  goto FAIL
)
set "D2RHUB_PROCESSOR_REPO=%PROCESSOR_REPO%"
set "D2RHUB_PROCESSOR_PREBUILT=1"
call :RUN npm run build:processor -- --check-compatibility
set "RC=%errorlevel%"
set "D2RHUB_PROCESSOR_REPO="
set "D2RHUB_PROCESSOR_PREBUILT="
if not "%RC%"=="0" goto FAIL
goto DONE

:BUILD_NSIS
if not exist "%ROOT%src-tauri\processor\d2r-audio-mod.exe" (
  echo [失败] 缺少内置加工器: %ROOT%src-tauri\processor\d2r-audio-mod.exe
  echo         请先选 [3] 构建或 [8] 修复，否则安装包会提示加工器缺失。
  goto FAIL
)
set "D2RHUB_PROCESSOR_PREBUILT=1"
call :RUN npm run build:nsis
set "RC=%errorlevel%"
set "D2RHUB_PROCESSOR_PREBUILT="
if not "%RC%"=="0" goto FAIL
echo.
echo   安装包目录: %ROOT%src-tauri\target\release\bundle\nsis
goto DONE

:FULL_BUILD
call :NPM_INSTALL_SILENT
if errorlevel 1 goto FAIL
call :CLONE_PROCESSOR_SILENT
if errorlevel 1 goto FAIL
call :BUILD_PROCESSOR_SILENT
if errorlevel 1 goto FAIL
call :CHECK_PROCESSOR_SILENT
if errorlevel 1 goto FAIL
call :BUILD_NSIS_SILENT
if errorlevel 1 goto FAIL
goto DONE

:NPM_INSTALL_SILENT
call :RUN npm ci
exit /b %errorlevel%

:CLONE_PROCESSOR_SILENT
if not exist "%PROCESSOR_REPO%\.git" (
  call :RUN git clone "%PROCESSOR_URL%" "%PROCESSOR_REPO%"
  if errorlevel 1 exit /b 1
) else (
  call :RUN git -C "%PROCESSOR_REPO%" fetch origin
  if errorlevel 1 exit /b 1
)
call :RUN git -C "%PROCESSOR_REPO%" checkout --detach %PROCESSOR_REF%
exit /b %errorlevel%

:BUILD_PROCESSOR_SILENT
set "D2RHUB_PROCESSOR_REPO=%PROCESSOR_REPO%"
set "D2RHUB_PROCESSOR_PREBUILT="
call :RUN npm run build:processor
set "RC=%errorlevel%"
set "D2RHUB_PROCESSOR_REPO="
set "D2RHUB_PROCESSOR_PREBUILT="
exit /b %RC%

:CHECK_PROCESSOR_SILENT
set "D2RHUB_PROCESSOR_REPO=%PROCESSOR_REPO%"
set "D2RHUB_PROCESSOR_PREBUILT=1"
call :RUN npm run build:processor -- --check-compatibility
set "RC=%errorlevel%"
set "D2RHUB_PROCESSOR_REPO="
set "D2RHUB_PROCESSOR_PREBUILT="
exit /b %RC%

:BUILD_NSIS_SILENT
set "D2RHUB_PROCESSOR_PREBUILT=1"
call :RUN npm run build:nsis
set "RC=%errorlevel%"
set "D2RHUB_PROCESSOR_PREBUILT="
if not "%RC%"=="0" exit /b %RC%
echo.
echo   安装包目录: %ROOT%src-tauri\target\release\bundle\nsis
exit /b 0

:DIAG_PROCESSOR
echo.
echo   ---- 期望清单 ----
if exist "%ROOT%src-tauri\processor\d2r-audio-mod.json" (
  type "%ROOT%src-tauri\processor\d2r-audio-mod.json"
) else (
  echo   缺少清单: %ROOT%src-tauri\processor\d2r-audio-mod.json
)
echo.
echo   ---- 实际 SHA-256 ----
if exist "%ROOT%src-tauri\processor\d2r-audio-mod.exe" (
  certutil -hashfile "%ROOT%src-tauri\processor\d2r-audio-mod.exe" SHA256
) else (
  echo   缺少加工器: %ROOT%src-tauri\processor\d2r-audio-mod.exe
)
echo.
echo   绿色版 d2rhub.exe 不带资源目录，请把整个安装目录一起复制，
echo   或直接用 NSIS 安装包，否则会报“加工器缺失/损坏”。
goto DONE

:REPAIR_PROCESSOR
set "SRC="
set /p "SRC=请输入现成 d2r-audio-mod.exe 的完整路径（直接回车取消）: "
if not defined SRC goto MAIN
if not exist "%SRC%" (
  echo [失败] 文件不存在: %SRC%
  goto FAIL
)
call :RUN python "%ROOT%scripts\repair-bundled-processor.py" "%SRC%"
if errorlevel 1 goto FAIL
goto DONE

:DEV
call :RUN npm run dev
if errorlevel 1 goto FAIL
goto DONE

:RUN
echo.
echo   ^> %*
%*
set "RC=%errorlevel%"
if not "%RC%"=="0" goto RUN_FAIL
exit /b 0

:RUN_FAIL
echo.
echo [失败] 上一步返回码: %RC%
exit /b 1

:FAIL
echo.
echo   构建失败。修好上面的问题后重试。
pause
goto MAIN

:DONE
echo.
echo   操作完成。
pause
goto MAIN

:END
endlocal
exit /b 0
