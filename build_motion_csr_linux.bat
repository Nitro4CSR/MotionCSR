@echo off
rem Builds the Linux launcher and optimizer on Windows without WSL, using cargo-zigbuild.
rem One-time setup:  pip install ziglang cargo-zigbuild
rem The binaries need glibc 2.17 or newer (every mainstream distribution since 2014).
setlocal
set "ROOT=%~dp0"
set "TARGET=x86_64-unknown-linux-gnu"
where cargo-zigbuild >nul 2>&1 || goto :setup
rem cargo-zigbuild looks for "python3 -m ziglang" and then "zig" on PATH.  Windows Python is
rem usually "python" or "py", and pip's ziglang puts no zig on PATH, so point it at them.
if defined CARGO_ZIGBUILD_ZIG_PATH goto :zig_ok
if defined CARGO_ZIGBUILD_PYTHON_PATH goto :zig_ok
where zig >nul 2>&1 && goto :zig_ok
for %%P in (python3 python py) do (
  %%P -m ziglang version >nul 2>&1 && (set "CARGO_ZIGBUILD_PYTHON_PATH=%%P" & goto :zig_ok)
)
echo zig was not found: neither "zig" on PATH nor the ziglang package for python3, python or py.
echo Install it with:  pip install ziglang   (or set CARGO_ZIGBUILD_ZIG_PATH to zig.exe)
exit /b 1
:zig_ok
rustup target add %TARGET% >nul || goto :fail
cd /d "%ROOT%engine" || goto :fail
echo Building the Linux optimizer and web launcher...
cargo zigbuild --release --locked -p csr2-core --bin csr2-optimize --bin motion-csr --target %TARGET%.2.17 || goto :fail
copy /y "%ROOT%engine\target\%TARGET%\release\motion-csr" "%ROOT%MotionCSR" >nul || goto :fail
copy /y "%ROOT%engine\target\%TARGET%\release\csr2-optimize" "%ROOT%optimize" >nul || goto :fail
echo Done. Copy MotionCSR and optimize to the Linux machine, run "chmod +x MotionCSR", then "./MotionCSR"
echo (the launcher gives optimize its execute bit itself; "chmod +x optimize" does the same).
exit /b 0
:setup
echo cargo-zigbuild was not found. Install it once with:  pip install ziglang cargo-zigbuild
exit /b 1
:fail
echo Linux build or copy failed.
exit /b 1
