@echo off
rem Installs the APK (android\MotionCSR-arm64.apk, x86_64: MotionCSR-x86_64.apk) on the USB-connected phone, runs its benchmark, compares the
rem results with this PC bit for bit and checks the phone web API.  See android\README.md.
rem Optional: android_test.bat -Lanes neon16,neon32  (also times each lane kernel; A/B tests)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0android\test_apk.ps1" %*
pause
