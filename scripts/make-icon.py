#!/usr/bin/env python3
"""Makes assets/winminal.ico from assets/icon.png. Needs Pillow.

Small sizes get a simpler drawing: the same cube with a large prompt, because
the details of the picture melt into a dark spot there."""
import io, struct, sys
from pathlib import Path
from PIL import Image, ImageChops, ImageDraw, ImageFilter

assets = Path(__file__).resolve().parent.parent / "assets"
SMALL, LARGE = [16, 20, 24, 32, 40, 48], [64, 128, 256]


def blend(a, b, k):
    return tuple(round(x + (y - x) * k) for x, y in zip(a, b))


def slope(n, colors):
    """Colors from the top left to the bottom right corner."""
    small = Image.new("RGB", (64, 64))
    for y in range(64):
        for x in range(64):
            k = (x + y) / 126 * (len(colors) - 1)
            i = min(int(k), len(colors) - 2)
            small.putpixel((x, y), blend(colors[i], colors[i + 1], k - i))
    return small.resize((n, n), Image.BICUBIC)


def simple(size):
    n = size * 16
    u = n / 64
    mask = lambda: Image.new("L", (n, n))
    at = lambda *p: [(x * u, y * u) for x, y in p]

    def line(m, points, width, value=255):
        d = ImageDraw.Draw(m)
        d.line(at(*points), fill=value, width=round(width * u), joint="curve")
        for x, y in points:
            d.ellipse([(x - width / 2) * u, (y - width / 2) * u, (x + width / 2) * u, (y + width / 2) * u], fill=value)

    cube = [(32, 3), (58, 17), (58, 47), (32, 61), (6, 47), (6, 17)]
    # Lines are at least about a pixel wide.
    edge = max(3.0, 1.15 * 64 / size)
    shape = mask()
    ImageDraw.Draw(shape).polygon(at(*cube), fill=255)
    line(shape, cube + cube[:1], edge)
    rim = mask()
    line(rim, cube + cube[:1], edge)
    out = Image.new("RGB", (n, n))
    out.paste(slope(n, [(36, 82, 92), (24, 34, 58), (62, 36, 88)]))
    out.paste(slope(n, [(92, 214, 214), (110, 130, 200), (176, 96, 220)]), mask=rim)
    prompt = mask()
    wide = max(6.4, 1.9 * 64 / size)
    line(prompt, [(18, 21), (30, 32), (18, 43)], wide)
    line(prompt, [(34, 44), (46, 44)], wide)
    glow = prompt.filter(ImageFilter.GaussianBlur(3 * u)).point(lambda v: v // 2)
    ink = slope(n, [(110, 250, 240), (150, 215, 255), (226, 140, 255)])
    out.paste(ink, mask=ImageChops.multiply(glow, shape))
    out.paste(ink, mask=prompt)
    out.putalpha(shape)
    return out.resize((size, size), Image.LANCZOS)


picture = Image.open(assets / "icon.png").convert("RGBA")
images = [simple(s) for s in SMALL] + [picture.resize((s, s), Image.LANCZOS) for s in LARGE]
data = []
for im in images:
    if im.width < 256:
        # Plain bitmaps, which every part of Windows can read.
        b = im.transpose(Image.FLIP_TOP_BOTTOM).tobytes("raw", "BGRA")
        head = struct.pack("<IiiHHIIiiII", 40, im.width, im.height * 2, 1, 32, 0, len(b), 0, 0, 0, 0)
        data.append(head + b + bytes((im.width + 31) // 32 * 4 * im.height))
    else:
        f = io.BytesIO()
        im.save(f, "PNG", optimize=True)
        data.append(f.getvalue())
offset = 6 + 16 * len(images)
out = struct.pack("<HHH", 0, 1, len(images))
for im, d in zip(images, data):
    out += struct.pack("<BBBBHHII", im.width % 256, im.height % 256, 0, 0, 1, 32, len(d), offset)
    offset += len(d)
(assets / "winminal.ico").write_bytes(out + b"".join(data))
if len(sys.argv) > 1:
    sheet = Image.new("RGB", (900, 660), (32, 32, 32))
    ImageDraw.Draw(sheet).rectangle([0, 330, 900, 660], fill=(243, 243, 243))
    for y in (0, 330):
        x = 8
        for im in images[:-1]:
            sheet.paste(im, (x, y + 8), im)
            x += im.width + 10
        x = 8
        for im in (images[0], images[2], images[3]):
            big = im.resize((160, 160), Image.NEAREST)
            sheet.paste(big, (x, y + 150), big)
            x += 180
        big = images[-1].resize((170, 170), Image.LANCZOS)
        sheet.paste(big, (x, y + 150), big)
    sheet.save(sys.argv[1])
