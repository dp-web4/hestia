#!/usr/bin/env bash
# What a person gets from installing a Hestia desktop app's .deb, checked in CI.
#
# Installs the deb on the runner, then:
#   1. the menu entry: /usr/share/applications/<id>.desktop exists, passes desktop-file-validate,
#      has a main category (an empty Categories= puts the app in no menu section on some
#      desktops), and its Icon= names an icon the package installed under hicolor;
#   2. the icon: the installed 256 px icon is byte-identical to the repository's;
#   3. the launch: the app is started the way a menu click starts it (gtk-launch reads the
#      .desktop file, Exec= and all) on a virtual display with a window manager and a taskbar.
#      Its window must appear, carry its own icon (_NET_WM_ICON, decoded and saved), and a WM_CLASS matching the
#      entry's StartupWMClass, which is how an X11 dock ties the running window to the entry.
#      The whole screen and the taskbar strip are saved as PNGs.
#
# usage: tools/linux_desktop_check.sh DEB DESKTOP_ID ICON_NAME REFERENCE_256_PNG WINDOW_TITLE OUT_DIR
# Runs on a disposable CI runner: it installs packages with sudo.
set -euo pipefail

deb="$(realpath "$1")"
id="$2"
icon="$3"
ref="$(realpath "$4")"
title="$5"
out="$6"
mkdir -p "$out"
out="$(realpath "$out")"

sudo apt-get install -y --no-install-recommends \
  desktop-file-utils libgtk-3-bin openbox tint2 x11-utils xdotool imagemagick xvfb dbus-x11 >/dev/null
sudo apt-get install -y "$deb"

entry="/usr/share/applications/$id.desktop"
echo "--- $entry"
cat "$entry" | tee "$out/$id.desktop"
echo "--- desktop-file-validate (exits non-zero on an error)"
desktop-file-validate "$entry" 2>&1 | tee "$out/desktop-file-validate.txt"
grep -qx 'Type=Application' "$entry"
grep -qE '^Categories=[A-Za-z]+;' "$entry"
grep -qx "Icon=$icon" "$entry"
exe="$(sed -n 's/^Exec=//p' "$entry" | head -1 | cut -d' ' -f1)"
command -v "$exe"

echo "--- installed icons named $icon"
find /usr/share/icons/hicolor -name "$icon.png" | sort | tee "$out/icons.txt"
for s in 32x32 48x48 128x128 256x256; do
  test -f "/usr/share/icons/hicolor/$s/apps/$icon.png" || { echo "::error::no $s icon"; exit 1; }
done
cmp "/usr/share/icons/hicolor/256x256/apps/$icon.png" "$ref"
echo "the installed 256x256 icon is the repository's"

echo "--- launch from the menu entry"
export HOME="$(mktemp -d)"
Xvfb :97 -screen 0 1280x800x24 >/dev/null 2>&1 &
export DISPLAY=:97
sleep 2
eval "$(dbus-launch --sh-syntax)"
openbox >/dev/null 2>&1 &
sleep 1
tint2 >/dev/null 2>&1 &
sleep 2
gtk-launch "$id"
win=""
for _ in $(seq 1 90); do
  win="$(xdotool search --onlyvisible --name "^${title}\$" 2>/dev/null | head -1 || true)"
  [ -n "$win" ] && break
  sleep 0.5
done
if [ -z "$win" ]; then
  import -window root "$out/no-window.png"
  echo "::error::launching $id from its menu entry opened no window titled $title"
  exit 1
fi
sleep 5
import -window root "$out/desktop.png"
convert "$out/desktop.png" -gravity south -crop 1280x60+0+0 +repage "$out/taskbar.png"

xprop -id "$win" WM_CLASS | tee "$out/wm-class.txt"
startup="$(sed -n 's/^StartupWMClass=//p' "$entry" | head -1)"
if [ -n "$startup" ] && ! grep -q "\"$startup\"" "$out/wm-class.txt"; then
  echo "::error::WM_CLASS does not contain StartupWMClass=$startup"
  exit 1
fi
# The window's own icon. A window manager may write a default icon onto a window that has
# none (openbox does, 48 x 48), so presence proves nothing: the first icon is decoded, saved
# as window-icon.png, and must be the app's (opaque black corner, as every Hestia icon has).
xprop -id "$win" -notype 32c _NET_WM_ICON >"$out/net-wm-icon.raw" || true
python3 - "$out/net-wm-icon.raw" "$out/window-icon.png" <<'PY'
import struct, sys, zlib
text = open(sys.argv[1]).read()
if "=" not in text:
    sys.exit("::error::the window carries no icon (_NET_WM_ICON)")
v = [int(x) for x in text.split("=", 1)[1].replace(",", " ").split()]
w, h = v[0], v[1]
px = v[2:2 + w * h]
rows = b"".join(b"\x00" + b"".join(struct.pack(">BBBB", (p >> 16) & 255, (p >> 8) & 255, p & 255, p >> 24)
                                    for p in px[y * w:(y + 1) * w]) for y in range(h))
def chunk(t, d):
    return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
png = (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
       + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
open(sys.argv[2], "wb").write(png)
print(f"window icon: {w} x {h}, corner pixel ARGB {px[0]:#010x}")
if px[0] != 0xFF000000:
    sys.exit("::error::the window's icon is not the app's (corner is not opaque black): "
             "a window-manager default, or a dropped icon")
PY
rm -f "$out/net-wm-icon.raw"

pid="$(xdotool getwindowpid "$win" 2>/dev/null || true)"
[ -n "$pid" ] && kill "$pid" 2>/dev/null || true
echo "desktop integration OK: $id"
