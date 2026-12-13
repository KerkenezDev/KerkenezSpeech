@echo off
setlocal enabledelayedexpansion

echo =========================================================
echo   KerkenezSpeech - Rust Release Build ^& Packaging Script
echo =========================================================
echo.

where cargo >nul 2>&1
if %errorlevel% neq 0 (
    echo [ERROR] Cargo / Rust toolchain not found in PATH.
    exit /b 1
)

echo [1/4] Running unit and FFI tests...
cargo test
if %errorlevel% neq 0 (
    echo [ERROR] Tests failed.
    exit /b %errorlevel%
)

echo.
echo [2/4] Building KerkenezSpeech (Release)...
cargo build --release
if %errorlevel% neq 0 (
    echo [ERROR] Release build failed.
    exit /b %errorlevel%
)

echo.
echo [3/4] Staging binaries into .\publish\...
if not exist publish mkdir publish
copy /y target\release\KerkenezSpeech.exe publish\KerkenezSpeech.exe >nul
copy /y app.ico publish\app.ico >nul

set "NUGET_NATIVE=%USERPROFILE%\.nuget\packages\org.k2fsa.sherpa.onnx.runtime.win-x64\1.13.5\runtimes\win-x64\native"
if not exist publish\onnxruntime.dll (
    if exist "%NUGET_NATIVE%\onnxruntime.dll" (
        copy /y "%NUGET_NATIVE%\onnxruntime.dll" publish\onnxruntime.dll >nul
    )
)
if not exist publish\sherpa-onnx-c-api.dll (
    if exist "%NUGET_NATIVE%\sherpa-onnx-c-api.dll" (
        copy /y "%NUGET_NATIVE%\sherpa-onnx-c-api.dll" publish\sherpa-onnx-c-api.dll >nul
    )
)

echo.
echo [4/4] Verifying staged files...
dir /b publish

echo.
echo =========================================================
echo   [SUCCESS] KerkenezSpeech Rust Build Completed!
echo =========================================================
echo   Daemon / CLI Binary : .\publish\KerkenezSpeech.exe
echo   Install Command     : .\publish\KerkenezSpeech.exe --install
echo.
