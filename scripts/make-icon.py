#!/usr/bin/env python3
"""Makes assets/winminal.ico from assets/icon.png. Needs Pillow.

In small sizes thin bright lines would melt into a dark spot, so they are made
wider before the picture is scaled down."""
import io, struct, sys
from pathlib import Path
from PIL import Image, ImageDraw, ImageEnhance, ImageFilter

assets = Path(__file__).resolve().parent.parent / "assets"
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]


def scaled(picture, size):
    if size > 64:
        return picture.resize((size, size), Image.LANCZOS)
    if size <= 24:
        big = picture.resize((size * 8, size * 8), Image.LANCZOS)
        color = big.convert("RGB")
        color = Image.blend(color, color.filter(ImageFilter.MaxFilter(5)), 0.65)
        # Darker sides, so that the edges stand out.
        color = ImageEnhance.Color(color.point(lambda v: round(255 * (v / 255) ** 1.35))).enhance(1.2)
        color.putalpha(big.getchannel("A").point(lambda v: max(0, min(255, (v - 110) * 255 // 110))))
        small = color.resize((size, size), Image.LANCZOS)
        out = ImageEnhance.Sharpness(small.convert("RGB")).enhance(1.6)
        out.putalpha(small.getchannel("A"))
        return out
    # Four times the final size: the filters work on whole pixels.
    big = picture.resize((size * 4, size * 4), Image.LANCZOS)
    alpha = big.getchannel("A")
    # The edge without the glow, which only blurs a small icon.
    alpha = alpha.point(lambda v: max(0, min(255, (v - 110) * 255 // 110)))
    color = big.convert("RGB")
    wide = color.filter(ImageFilter.MaxFilter(3))
    # The bigger the icon, the closer to the picture.
    color = Image.blend(color, wide, min(1, 28 / size))
    color = ImageEnhance.Color(ImageEnhance.Contrast(color).enhance(1.15)).enhance(1.15)
    color.putalpha(alpha)
    return color.resize((size, size), Image.LANCZOS)


picture = Image.open(assets / "icon.png").convert("RGBA")
images = [scaled(picture, s) for s in SIZES]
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
