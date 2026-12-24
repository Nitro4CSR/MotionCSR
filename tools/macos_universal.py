"""Merge an x86_64 and an arm64 macOS executable into one universal binary (as `lipo -create`),
and pack the macOS release zip with the execute bit set (2026-12-01).

    python tools/macos_universal.py merge X86_64_FILE ARM64_FILE OUT_FILE
    python tools/macos_universal.py zip OUT.zip FILE[=NAME_IN_ZIP] ... [--app ICON.icns]

Used by build_motion_csr_macos.bat, so a Windows PC can build for Intel and Apple Silicon Macs
without lipo.  The fat header and the slice alignment are the ones lipo writes: x86_64 slices on
4 KiB (2^12), arm64 slices on 16 KiB (2^14) boundaries; each slice is the thin file unchanged, so
its code signature stays valid.  The zip stores each file as mode 0755: the Finder's Archive
Utility and `unzip` keep it, so the programs run without `chmod +x`.

--app (2026-12-17) also puts "Motion CSR.app" in the zip: a small app bundle with the program icon
(ICON.icns, from tools/app_icon.py) for the Finder and the Dock.  Opening it opens MotionCSR-macos,
which must stay in the same folder, in Terminal, as double-clicking MotionCSR-macos does; the
program and its data stay where they are.  If macOS runs the app from a temporary copy (App
Translocation of a quarantined download), it cannot find MotionCSR-macos and says how to fix that.
"""
import os
import struct
import sys
import time
import zipfile

MH_MAGIC_64 = 0xFEEDFACF
FAT_MAGIC = 0xCAFEBABE
CPU = {0x01000007: ('x86_64', 12), 0x0100000C: ('arm64', 14)}


def thin(path):
    data = open(path, 'rb').read()
    magic, cputype, cpusubtype = struct.unpack_from('<IiI', data)
    if magic != MH_MAGIC_64 or (cputype & 0xFFFFFFFF) not in CPU:
        raise SystemExit(f'{path}: not a thin x86_64/arm64 Mach-O executable')
    return cputype & 0xFFFFFFFF, cpusubtype, data


def merge(x86, arm, out):
    slices = [thin(x86), thin(arm)]
    if [CPU[s[0]][0] for s in slices] != ['x86_64', 'arm64']:
        raise SystemExit('expected an x86_64 file, then an arm64 file')
    header = struct.pack('>II', FAT_MAGIC, len(slices))
    offset = 8 + 20 * len(slices)
    layout = []
    for cputype, sub, data in slices:
        align = CPU[cputype][1]
        offset = (offset + (1 << align) - 1) & ~((1 << align) - 1)
        layout.append((cputype, sub, offset, len(data), align, data))
        header += struct.pack('>IIIII', cputype, sub, offset, len(data), align)
        offset += len(data)
    blob = bytearray(offset)
    blob[:len(header)] = header
    for _, _, off, size, _, data in layout:
        blob[off:off + size] = data
    with open(out, 'wb') as f:
        f.write(blob)
    print(f'{out}: universal binary (x86_64 + arm64), {len(blob)} bytes')


APP = 'Motion CSR.app'
INFO_PLIST = """<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Motion CSR</string>
  <key>CFBundleDisplayName</key><string>Motion CSR</string>
  <key>CFBundleIdentifier</key><string>com.nitro4csr.motioncsr.app</string>
  <key>CFBundleExecutable</key><string>Motion CSR</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>10.12</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
"""
LAUNCHER = """#!/bin/sh
# Motion CSR.app: opens MotionCSR-macos, which sits beside this app, in Terminal.
APP=$(cd "$(dirname "$0")/../.." && pwd)
BIN="$(dirname "$APP")/MotionCSR-macos"
case "$APP" in
  */AppTranslocation/*)
    osascript -e 'display alert "Motion CSR needs one more step" message "macOS opened Motion CSR from a temporary copy, where it cannot find MotionCSR-macos. Move the Motion CSR folder to another place with the Finder (or run  xattr -dr com.apple.quarantine  on the folder in Terminal), then open Motion CSR again."'
    exit 1 ;;
esac
if [ ! -f "$BIN" ]; then
  osascript -e 'display alert "MotionCSR-macos not found" message "Keep Motion CSR.app in the same folder as MotionCSR-macos and optimize-macos."'
  exit 1
fi
exec open -a Terminal "$BIN"
"""


def pack(out, entries, icns=None):
    stamp = time.localtime()[:6]

    def add(z, name, data, mode):
        info = zipfile.ZipInfo(name, stamp)
        info.create_system = 3  # Unix, so the mode below is used
        info.external_attr = mode << 16
        info.compress_type = zipfile.ZIP_DEFLATED
        z.writestr(info, data)

    with zipfile.ZipFile(out, 'w', zipfile.ZIP_DEFLATED) as z:
        for entry in entries:
            src, _, name = entry.partition('=')
            info = zipfile.ZipInfo(name or src.replace('\\', '/').rsplit('/', 1)[-1],
                                   time.localtime(os.path.getmtime(src))[:6])
            info.create_system = 3  # Unix, so the mode below is used
            info.external_attr = (0o100755 << 16)
            info.compress_type = zipfile.ZIP_DEFLATED
            with open(src, 'rb') as f:
                z.writestr(info, f.read())
        if icns:
            for d in ('', 'Contents/', 'Contents/MacOS/', 'Contents/Resources/'):
                info = zipfile.ZipInfo(f'{APP}/{d}', stamp)
                info.create_system = 3
                info.external_attr = (0o040755 << 16) | 0x10
                z.writestr(info, b'')
            add(z, f'{APP}/Contents/Info.plist', INFO_PLIST.encode(), 0o100644)
            add(z, f'{APP}/Contents/PkgInfo', b'APPL????', 0o100644)
            add(z, f'{APP}/Contents/MacOS/Motion CSR', LAUNCHER.encode(), 0o100755)
            with open(icns, 'rb') as f:
                add(z, f'{APP}/Contents/Resources/AppIcon.icns', f.read(), 0o100644)
    print(f'{out}: {len(entries)} file(s), mode 0755' + (f', and {APP}' if icns else ''))


if __name__ == '__main__':
    if len(sys.argv) == 5 and sys.argv[1] == 'merge':
        merge(*sys.argv[2:5])
    elif len(sys.argv) >= 4 and sys.argv[1] == 'zip':
        args, icns = sys.argv[3:], None
        if '--app' in args:
            i = args.index('--app')
            icns = args[i + 1]
            args = args[:i] + args[i + 2:]
        pack(sys.argv[2], args, icns)
    else:
        raise SystemExit(__doc__)
