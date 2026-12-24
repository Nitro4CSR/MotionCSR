@echo off
setlocal
set "ROOT=%~dp0"
cd /d "%ROOT%engine" || goto :fail
echo Building the Rust optimizer and web launcher...
cargo build --release --locked -p csr2-core --bin csr2-optimize --bin motion-csr
if errorlevel 1 goto :fail
copy /y "%ROOT%engine\target\release\motion-csr.exe" "%ROOT%MotionCSR.exe" >nul || goto :fail
copy /y "%ROOT%engine\target\release\csr2-optimize.exe" "%ROOT%optimize.exe" >nul || goto :fail
echo Done. Start "%ROOT%MotionCSR.exe".
pause
exit /b 0
:fail
echo Build or copy failed. Close the application before replacing its executables.
pause
exit /b 1
