#!/usr/bin/env python3
"""Generate the Hestia app icons from the brand mark.

The design (dp, 2026-12-12): the Hestia mark (the circle and the person) drawn as an outline
on a black background. The Tauri app's outline is the dashboard's sage green, the Slint app's is
white, so the two apps can be told apart in a menu or a dock when both are installed.

Source: tools/app_icons/hestia-mark-white-master.png, the 1176 x 1172 white-on-transparent
export of the Illustrator master (dp-web4/4-gov source/brand/masters/hestia-mark-white.png,
commit 88b67c0). Every size is drawn from it by downscaling, never by upscaling a small PNG.

Small sizes: the outline is about 3% of the mark's width, which is under one pixel at 32 px
and smaller. Below that the outline is widened (a max filter on a supersampled canvas) so it
stays at least MIN_STROKE_PX wide after downscaling. From 64 px up the mark is drawn as is.

Usage (needs Pillow; run from the repository root):
    python3 tools/app_icons.py tauri    # app/src-tauri/icons/*, iOS set, Android mipmaps
    python3 tools/app_icons.py slint    # app-slint/icons/*
    python3 tools/app_icons.py preview DIR   # 1024 and 512 px masters of both, for looking at
"""

import os
import sys

from PIL import Image, ImageDraw, ImageFilter

HERE = os.path.dirname(os.path.abspath(__file__))
MASTER = os.path.join(HERE, "app_icons", "hestia-mark-white-master.png")

# The dashboard's --accent-glow (core/src/server/dashboard/index.html; Theme.accent-glow in
# app-slint/ui/app.slint): the brand sage (#509982, --accent) one step brighter. The brand
# sage itself reads dull as a thin outline on black at dock sizes; this is the same hue.
SAGE = (0x5F, 0xB8, 0x9A)
WHITE = (0xFF, 0xFF, 0xFF)
BLACK = (0, 0, 0)

# The mark's width as a share of the icon (the mock-ups use 70%). Small sizes get a little
# more, because every pixel counts there.
MARK_FRACTION = 0.70
MARK_FRACTION_SMALL = 0.78  # at 48 px and below
STROKE_SHARE = 37 / 1176  # outline width / mark width, measured on the master
MIN_STROKE_PX = 1.35
SUPERSAMPLE = 8


def _mark_alpha():
    """The master's alpha, padded to a square, centred."""
    src = Image.open(MASTER).convert("RGBA").getchannel("A")
    side = max(src.size)
    sq = Image.new("L", (side, side), 0)
    sq.paste(src, ((side - src.width) // 2, (side - src.height) // 2))
    return sq


_ALPHA = None


def mark_alpha():
    global _ALPHA
    if _ALPHA is None:
        _ALPHA = _mark_alpha()
    return _ALPHA


def draw_mark(size, fraction, min_stroke=MIN_STROKE_PX):
    """An L image `size` x `size`: the mark's coverage, centred, widened if it would be thin."""
    mark_px = size * fraction
    stroke_px = STROKE_SHARE * mark_px
    big = size * SUPERSAMPLE
    big_mark = max(1, round(mark_px * SUPERSAMPLE))
    alpha = mark_alpha().resize((big_mark, big_mark), Image.LANCZOS)
    canvas = Image.new("L", (big, big), 0)
    off = (big - big_mark) // 2
    canvas.paste(alpha, (off, off))
    if stroke_px < min_stroke:
        grow = (min_stroke - stroke_px) * SUPERSAMPLE  # extra outline width, supersampled px
        k = int(round(grow)) | 1  # MaxFilter takes an odd size; it widens by k - 1
        if k >= 3:
            canvas = canvas.filter(ImageFilter.MaxFilter(k))
    return canvas.resize((size, size), Image.BOX if size * SUPERSAMPLE == big else Image.LANCZOS)


def shape_mask(size, shape):
    """Coverage of the background shape, anti-aliased."""
    if shape == "square":
        return Image.new("L", (size, size), 255)
    big = size * SUPERSAMPLE
    m = Image.new("L", (big, big), 0)
    d = ImageDraw.Draw(m)
    if shape == "circle":
        d.ellipse((0, 0, big - 1, big - 1), fill=255)
    elif shape == "macos":
        # Apple's macOS icon grid: an 824/1024 rounded square, centred, radius ~22.5%.
        inset = big * 100 / 1024
        r = (big - 2 * inset) * 0.225
        d.rounded_rectangle((inset, inset, big - inset - 1, big - inset - 1), radius=r, fill=255)
    else:
        raise ValueError(shape)
    return m.resize((size, size), Image.LANCZOS)


def icon(size, color, shape="square", fraction=None, opaque=False, min_stroke=MIN_STROKE_PX):
    """The mark in `color` on black, inside `shape`; shape None means no background."""
    if fraction is None:
        fraction = MARK_FRACTION_SMALL if size <= 48 else MARK_FRACTION
    if shape == "macos":
        fraction = fraction * 824 / 1024
    mark = draw_mark(size, fraction, min_stroke)
    if shape is None:
        out = Image.new("RGBA", (size, size), color + (0,))
        out.putalpha(mark)
        return out
    bg = shape_mask(size, shape)
    out = Image.new("RGBA", (size, size), BLACK + (0,))
    out.putalpha(bg)
    fg = Image.new("RGBA", (size, size), color + (255,))
    fg.putalpha(Image.composite(mark, Image.new("L", (size, size), 0), bg))
    out = Image.alpha_composite(out, fg)
    if opaque:  # iOS: no alpha channel at all
        out = out.convert("RGB")
    return out


def save(img, path):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    img.save(path, optimize=True)
    print(f"{path}  {img.size[0]}x{img.size[1]} {img.mode}")


def gen_tauri(root):
    icons = os.path.join(root, "app", "src-tauri", "icons")
    c = SAGE
    # Desktop PNGs. tauri.conf.json lists these; on Linux each one is installed into
    # /usr/share/icons/hicolor/<w>x<h>/apps/hestia-app.png by the deb and the AppImage.
    # The FIRST PNG in that list becomes the window icon on Linux, and it must be 256x256 or
    # smaller: GTK3 drops an X11 _NET_WM_ICON over 262144 longs (512x512 is 262146), silently,
    # and the window manager then shows a generic icon.
    for n in (16, 24, 32, 48, 64, 128, 256):
        save(icon(n, c), os.path.join(icons, f"{n}x{n}.png"))
    save(icon(256, c), os.path.join(icons, "128x128@2x.png"))
    save(icon(512, c), os.path.join(icons, "icon.png"))
    # Windows (appx tiles; the NSIS installer and the exe use icon.ico).
    for n in (30, 44, 71, 89, 107, 142, 150, 284, 310):
        save(icon(n, c), os.path.join(icons, f"Square{n}x{n}Logo.png"))
    save(icon(50, c), os.path.join(icons, "StoreLogo.png"))
    ico_sizes = (16, 24, 32, 48, 64, 256)
    ico_imgs = [icon(n, c) for n in ico_sizes]
    ico_path = os.path.join(icons, "icon.ico")
    ico_imgs[-1].save(ico_path, format="ICO", sizes=[(n, n) for n in ico_sizes],
                      append_images=ico_imgs[:-1])
    print(f"{ico_path}  {ico_sizes}")
    # macOS: the rounded-square grid the Dock expects.
    icns_sizes = (16, 32, 64, 128, 256, 512, 1024)
    icns_imgs = [icon(n, c, shape="macos") for n in icns_sizes]
    icns_path = os.path.join(icons, "icon.icns")
    icns_imgs[-1].save(icns_path, format="ICNS", append_images=icns_imgs[:-1])
    print(f"{icns_path}  {icns_sizes}")
    # Tray: the mark alone on transparent. macOS draws it as a template (alpha only), so a
    # black square here would show as a solid block in the menu bar; sage reads on light and
    # dark panels elsewhere.
    # Panels draw it at about 22 px, so the outline is widened for that size.
    tray = icon(64, c, shape=None, fraction=0.94, min_stroke=1.5 * 64 / 22)
    save(tray, os.path.join(icons, "tray.png"))
    # iOS: full square, no alpha (iOS masks the corners itself).
    ios = os.path.join(icons, "ios")
    for name, n in (
        ("AppIcon-20x20@1x.png", 20), ("AppIcon-20x20@2x.png", 40), ("AppIcon-20x20@2x-1.png", 40),
        ("AppIcon-20x20@3x.png", 60), ("AppIcon-29x29@1x.png", 29), ("AppIcon-29x29@2x.png", 58),
        ("AppIcon-29x29@2x-1.png", 58), ("AppIcon-29x29@3x.png", 87), ("AppIcon-40x40@1x.png", 40),
        ("AppIcon-40x40@2x.png", 80), ("AppIcon-40x40@2x-1.png", 80), ("AppIcon-40x40@3x.png", 120),
        ("AppIcon-60x60@2x.png", 120), ("AppIcon-60x60@3x.png", 180), ("AppIcon-76x76@1x.png", 76),
        ("AppIcon-76x76@2x.png", 152), ("AppIcon-83.5x83.5@2x.png", 167), ("AppIcon-512@2x.png", 1024),
    ):
        save(icon(n, c, opaque=True), os.path.join(ios, name))
    # Android: an adaptive icon (black background colour + transparent foreground) and the
    # legacy square and round launcher PNGs. Foreground canvas is 108 dp of which 72 dp show;
    # the mark keeps the same 70% of the visible part as on the desktop.
    res = os.path.join(root, "app", "src-tauri", "gen", "android", "app", "src", "main", "res")
    for bucket, legacy, fg in (("mdpi", 48, 108), ("hdpi", 72, 162), ("xhdpi", 96, 216),
                               ("xxhdpi", 144, 324), ("xxxhdpi", 192, 432)):
        d = os.path.join(res, f"mipmap-{bucket}")
        save(icon(legacy, c), os.path.join(d, "ic_launcher.png"))
        save(icon(legacy, c, shape="circle"), os.path.join(d, "ic_launcher_round.png"))
        save(icon(fg, c, shape=None, fraction=MARK_FRACTION * 72 / 108),
             os.path.join(d, "ic_launcher_foreground.png"))
    bg_xml = os.path.join(res, "values", "ic_launcher_background.xml")
    with open(bg_xml, "w") as f:
        f.write('<?xml version="1.0" encoding="utf-8"?>\n<resources>\n'
                '  <color name="ic_launcher_background">#000000</color>\n</resources>\n')
    print(bg_xml)


def gen_slint(root):
    base = os.path.join(root, "app-slint", "icons")
    c = WHITE
    # hicolor sizes the deb installs as hestia-app-slint.png.
    for n in (16, 24, 32, 48, 64, 128, 256, 512):
        save(icon(n, c), os.path.join(base, "hicolor", f"{n}x{n}", "hestia-app-slint.png"))
    # The window icon, as raw RGBA bytes: the app is built without Slint's image decoders, so
    # src/ui.rs hands these pixels to the window as they are (include_bytes!).
    win = icon(128, c)
    raw = os.path.join(base, "window-icon-128.rgba")
    with open(raw, "wb") as f:
        f.write(win.tobytes())
    print(f"{raw}  128x128 RGBA raw, {128 * 128 * 4} bytes")


def gen_preview(out):
    os.makedirs(out, exist_ok=True)
    for name, c in (("tauri", SAGE), ("slint", WHITE)):
        for n in (1024, 512, 256, 64, 48, 32, 24, 16):
            save(icon(n, c), os.path.join(out, f"hestia-{name}-icon-{n}.png"))
        save(icon(1024, c, shape="macos"), os.path.join(out, f"hestia-{name}-icon-macos-1024.png"))


def main(argv):
    root = os.path.dirname(HERE)
    if len(argv) >= 2 and argv[1] == "tauri":
        gen_tauri(root)
    elif len(argv) >= 2 and argv[1] == "slint":
        gen_slint(root)
    elif len(argv) == 3 and argv[1] == "preview":
        gen_preview(argv[2])
    else:
        print(__doc__)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
