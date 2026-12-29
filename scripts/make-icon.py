#!/usr/bin/env python3
"""Makes assets/winminal.ico from assets/icon.png. Needs Pillow."""
import io, struct, sys
from pathlib import Path
from PIL import Image, ImageDraw

assets = Path(__file__).resolve().parent.parent / "assets"
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]


picture = Image.open(assets / "icon.png").convert("RGBA")
images = [picture.resize((s, s), Image.LANCZOS) for s in SIZES]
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
        for im in (images[0], images[2], images[3], images[5]):
            big = im.resize((160, 160), Image.NEAREST)
            sheet.paste(big, (x, y + 150), big)
            x += 180
    sheet.save(sys.argv[1])
