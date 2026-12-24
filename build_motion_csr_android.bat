@echo off
rem Builds android\MotionCSR-arm64.apk (phones) and android\MotionCSR-x86_64.apk (emulators, x86 Chromebooks).
rem Missing Android tools are installed once into tools\android after asking.  See android\README.md.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0android\build_apk.ps1"
pause
