"""The program icons, drawn from the logo of app_icon.svg (2026-12-17).

    python tools/app_icon.py          (needs: pip install cairocffi)

Writes, beside app_icon.svg:
  app_icon.ico   Windows (MotionCSR.exe, optimize.exe) and the Linux window icon: the white logo
                 on a transparent background at 256, 128, 64, 48, 32, 24 and 16 px, drawn as
                 app_icon.svg (its 20.48-unit view box) without resampling.  The 256 px entry is a
                 PNG, the others 32-bit BMPs: the usual layout since Windows Vista, which
                 gdk-pixbuf (the Linux window icon) also reads (it takes the 128 px entry; it cannot
                 read an all-PNG icon).  With all-BMP entries, Microsoft Defender's machine-learning
                 check flagged MotionCSR.exe as Trojan:Win32/Bearfoos.B!ml (2026-12-17, a false
                 positive: the same source with this layout scans clean).
  app_icon.icns  macOS (Motion CSR.app in MotionCSR_macos.zip): the white logo on the dark tile of
                 the Android app's default icon (#19191b), on Apple's 1024 px grid (tile 824 px at
                 100 px, corner radius 185 px, soft drop shadow), 16 to 1024 px PNG entries.

The logo here must match app_icon.svg (and the web UI's header logo); the script stops when the
paths in app_icon.svg are not the ones below.  The motion lines trail on the left: the M moves
left to right, as the cars do in the game's races.
"""
import io
import os
import struct

import cairocffi as cairo

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..')
M_PATH = 'M14 22V10l5 7 5-7v12'           # the M, 2.4 wide, round caps and joins
LINES_PATH = 'M7 13h4M7 16.5h5M8 20h3'    # the motion lines, 2 wide, round caps, 85 % opacity
M_POINTS = [(14, 22), (14, 10), (19, 17), (24, 10), (24, 22)]
LINES = [(7, 13, 4), (7, 16.5, 5), (8, 20, 3)]
VIEW_BOX = (5.36, 5.76, 20.48)            # app_icon.svg: the logo without its tile


def logo(c, rgb=(1, 1, 1)):
    """The logo in the 32-unit space of the web UI's icon (tile 1..31)."""
    c.set_line_cap(cairo.LINE_CAP_ROUND)
    c.set_line_join(cairo.LINE_JOIN_ROUND)
    c.new_path()
    c.move_to(*M_POINTS[0])
    for p in M_POINTS[1:]:
        c.line_to(*p)
    c.set_line_width(2.4)
    c.set_source_rgb(*rgb)
    c.stroke()
    c.push_group()
    for x, y, w in LINES:
        c.move_to(x, y)
        c.line_to(x + w, y)
    c.set_line_width(2)
    c.set_source_rgb(*rgb)
    c.stroke()
    c.pop_group_to_source()
    c.paint_with_alpha(0.85)


def bare(n):
    """The white logo on transparent, as app_icon.svg, n x n px."""
    s = cairo.ImageSurface(cairo.FORMAT_ARGB32, n, n)
    c = cairo.Context(s)
    x0, y0, size = VIEW_BOX
    c.scale(n / size, n / size)
    c.translate(-x0, -y0)
    logo(c)
    return s


def mac_tile(n):
    """The macOS icon, n x n px: Apple's grid scaled from 1024 px."""
    s = cairo.ImageSurface(cairo.FORMAT_ARGB32, n, n)
    c = cairo.Context(s)
    c.scale(n / 1024, n / 1024)

    def tile_path(x, y, w, r):
        c.new_path()
        c.arc(x + w - r, y + r, r, -1.5708, 0)
        c.arc(x + w - r, y + w - r, r, 0, 1.5708)
        c.arc(x + r, y + w - r, r, 1.5708, 3.1416)
        c.arc(x + r, y + r, r, 3.1416, 4.7124)
        c.close_path()

    # drop shadow: a few blurred layers under the tile
    for i, a in enumerate((0.05, 0.05, 0.05, 0.05, 0.05)):
        grow = 4 + i * 5
        tile_path(100 - grow / 2, 100 + 12 - grow / 2 + i, 824 + grow, 185 + grow / 2)
        c.set_source_rgba(0, 0, 0, a)
        c.fill()
    tile_path(100, 100, 824, 185)
    c.set_source_rgb(0x19 / 255, 0x19 / 255, 0x1b / 255)
    c.fill()
    # the logo as on the web UI's 30-unit tile: 824 px for units 1..31
    c.translate(100, 100)
    c.scale(824 / 30, 824 / 30)
    c.translate(-1, -1)
    logo(c)
    return s


def bmp_entry(surf, n):
    data, stride = surf.get_data(), surf.get_stride()
    px = bytearray()
    for y in range(n - 1, -1, -1):      # bottom-up rows, straight alpha
        row = data[y * stride:y * stride + n * 4]
        for x in range(n):
            b, g, r, a = row[4 * x:4 * x + 4]
            if a:
                b, g, r = ((v * 255 + a // 2) // a for v in (b, g, r))
                b, g, r = min(255, b), min(255, g), min(255, r)
            px += bytes((b, g, r, a))
    mask_row = ((n + 31) // 32) * 4      # AND mask: 1 = fully transparent
    mask = bytearray(mask_row * n)
    for y in range(n):
        for x in range(n):
            if px[(y * n + x) * 4 + 3] == 0:
                mask[y * mask_row + x // 8] |= 0x80 >> (x % 8)
    header = struct.pack('<IiiHHIIiiII', 40, n, 2 * n, 1, 32, 0, 0, 0, 0, 0, 0)
    return header + bytes(px) + bytes(mask)


def write_ico(path, sizes=(256, 128, 64, 48, 32, 24, 16), png_sizes=(256,)):
    entries = [png(bare(n)) if n in png_sizes else bmp_entry(bare(n), n) for n in sizes]
    head = struct.pack('<HHH', 0, 1, len(sizes))
    offset, dirs = 6 + 16 * len(sizes), b''
    for n, e in zip(sizes, entries):
        dirs += struct.pack('<BBBBHHII', n % 256, n % 256, 0, 0, 1, 32, len(e), offset)
        offset += len(e)
    with open(path, 'wb') as f:
        f.write(head + dirs + b''.join(entries))


def png(surf):
    out = io.BytesIO()
    surf.write_to_png(out)
    return out.getvalue()


def write_icns(path):
    # (type, pixels): 16, 32, 64 as @1x/@2x pairs, then 128..1024
    kinds = [(b'icp4', 16), (b'icp5', 32), (b'ic11', 32), (b'icp6', 64), (b'ic12', 64), (b'ic07', 128),
             (b'ic13', 256), (b'ic08', 256), (b'ic14', 512), (b'ic09', 512), (b'ic10', 1024)]
    cache, body = {}, b''
    for kind, n in kinds:
        if n not in cache:
            cache[n] = png(mac_tile(n))
        body += kind + struct.pack('>I', 8 + len(cache[n])) + cache[n]
    with open(path, 'wb') as f:
        f.write(b'icns' + struct.pack('>I', 8 + len(body)) + body)


def main():
    svg = open(os.path.join(ROOT, 'app_icon.svg'), encoding='utf-8').read()
    if M_PATH not in svg or LINES_PATH not in svg or 'viewBox="%g %g %g %g"' % (VIEW_BOX + (VIEW_BOX[2],)) not in svg:
        raise SystemExit('app_icon.svg does not have the logo of tools/app_icon.py: update one of them first')
    write_ico(os.path.join(ROOT, 'app_icon.ico'))
    write_icns(os.path.join(ROOT, 'app_icon.icns'))
    print('wrote app_icon.ico and app_icon.icns')


if __name__ == '__main__':
    main()
