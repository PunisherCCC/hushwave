@echo off
rem Builds and runs the user-mode test of the driver's ring consumer with
rem MSVC (Windows counterpart of run.sh). Run from any prompt; it sets up the
rem Visual Studio x64 build environment itself.
setlocal
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
for /f "usebackq delims=" %%i in (`"%VSWHERE%" -latest -products * -property installationPath`) do set "VSDIR=%%i"
if not defined VSDIR (
  echo Visual Studio not found. Run tools\setup-dev.ps1 first.
  exit /b 1
)
rem vcvars64.bat looks for vswhere.exe on PATH.
set "PATH=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer;%PATH%"
call "%VSDIR%\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
cd /d "%~dp0"
if not exist out mkdir out
cl /nologo /std:c++17 /EHsc /W3 /O1 /Ifake /I..\Source\Utilities test_hushring.cpp /Fe:out\test_hushring.exe /Fo:out\ || exit /b 1
out\test_hushring.exe || exit /b 1
rem Same tests under AddressSanitizer: any out-of-bounds access aborts.
rem Needs the "C++ AddressSanitizer" component (in tools\hushwave.vsconfig).
for %%L in (clang_rt.asan_dynamic-x86_64.lib) do if "%%~$LIB:L"=="" (
  echo AddressSanitizer pass skipped: C++ AddressSanitizer is not installed. Re-run tools\setup-dev.ps1.
  exit /b 0
)
cl /nologo /std:c++17 /EHsc /W3 /Od /Zi /fsanitize=address /Ifake /I..\Source\Utilities test_hushring.cpp /Fe:out\test_hushring_asan.exe /Fo:out\asan_ /Fd:out\asan.pdb || exit /b 1
out\test_hushring_asan.exe
