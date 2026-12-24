@echo off
rem Builds the macOS launcher and optimizer on Windows (2026-12-01): one universal file each, for
rem Intel Macs (macOS 10.12 or newer) and Apple Silicon Macs (macOS 11 or newer).
rem One-time setup:
rem   pip install ziglang cargo-zigbuild
rem   cargo install --locked apple-codesign --bin rcodesign     (optional, see below)
rem Output: MotionCSR-macos, optimize-macos and MotionCSR_macos.zip (execute bit set; with
rem "Motion CSR.app", the icon for the Finder and the Dock, which opens MotionCSR-macos) in this folder.
rem rcodesign gives both halves an ad-hoc signature, so the macOS firewall can remember that Motion CSR
rem may accept connections.  Without it the Apple Silicon half keeps the signature zig's linker gives
rem it (required there) and the Intel half stays unsigned (it still runs).
setlocal
set "ROOT=%~dp0"
where cargo-zigbuild >nul 2>&1 || goto :setup
rem a Python for the merge step, and for zig when zig is not on PATH (see build_motion_csr_linux.bat)
set "PY="
for %%P in (python3 python py) do (
  if not defined PY %%P -c "import sys" >nul 2>&1 && set "PY=%%P"
)
if not defined PY (
  echo Python was not found ^(python3, python or py^); it is needed to merge the two halves.
  exit /b 1
)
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
rustup target add x86_64-apple-darwin aarch64-apple-darwin >nul || goto :fail
cd /d "%ROOT%engine" || goto :fail
rem each half with the oldest macOS Rust supports for it (the default would be the newest SDK's)
echo Building for Intel Macs (macOS 10.12+)...
set "MACOSX_DEPLOYMENT_TARGET=10.12"
rem room in the Mach-O header for the code signature rcodesign adds (zig's linker leaves none in the
rem Intel half; the Apple Silicon half gets its signature from the linker): a link option only
set "CARGO_TARGET_X86_64_APPLE_DARWIN_RUSTFLAGS=-C link-arg=-Wl,-headerpad_max_install_names"
cargo zigbuild --release --locked -p csr2-core --bin csr2-optimize --bin motion-csr --target x86_64-apple-darwin || goto :fail
echo Building for Apple Silicon Macs (macOS 11+)...
set "MACOSX_DEPLOYMENT_TARGET=11.0"
cargo zigbuild --release --locked -p csr2-core --bin csr2-optimize --bin motion-csr --target aarch64-apple-darwin || goto :fail
set "T=%ROOT%engine\target"
%PY% "%ROOT%tools\macos_universal.py" merge "%T%\x86_64-apple-darwin\release\motion-csr" "%T%\aarch64-apple-darwin\release\motion-csr" "%ROOT%MotionCSR-macos" || goto :fail
%PY% "%ROOT%tools\macos_universal.py" merge "%T%\x86_64-apple-darwin\release\csr2-optimize" "%T%\aarch64-apple-darwin\release\csr2-optimize" "%ROOT%optimize-macos" || goto :fail
where rcodesign >nul 2>&1 || goto :unsigned
rcodesign sign --binary-identifier com.nitro4csr.motioncsr "%ROOT%MotionCSR-macos" || goto :fail
rcodesign sign --binary-identifier com.nitro4csr.motioncsr.optimize "%ROOT%optimize-macos" || goto :fail
goto :pack
:unsigned
echo rcodesign was not found: the Intel half stays unsigned (install: cargo install --locked apple-codesign --bin rcodesign)
:pack
%PY% "%ROOT%tools\macos_universal.py" zip "%ROOT%MotionCSR_macos.zip" "%ROOT%MotionCSR-macos" "%ROOT%optimize-macos" --app "%ROOT%app_icon.icns" || goto :fail
echo Done. Copy MotionCSR_macos.zip to the Mac, open it there, and open Motion CSR (or MotionCSR-macos)
echo (it runs in Terminal).  A download from the internet is quarantined by macOS: allow it once in
echo System Settings - Privacy ^& Security ("Open Anyway"), or run  xattr -dr com.apple.quarantine FOLDER
exit /b 0
:setup
echo cargo-zigbuild was not found. Install it once with:  pip install ziglang cargo-zigbuild
exit /b 1
:fail
echo macOS build, merge or packing failed.
exit /b 1
