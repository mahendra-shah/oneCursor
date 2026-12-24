#!/usr/bin/env python3
"""Drive a private, off-screen test copy of oneCursor (Windows, debug builds).

  python scripts/ui-drive.py <folder> [--exe onecursor.exe] [--settings start.toml] "command" ["command" ...]

The copy lives in <folder> (its own settings and log), touches no Bluetooth, never
captures input and is started when needed. State is kept between calls. Commands:

  open | close | quit              the window; the whole app
  snap <file.png>                  picture of the window (relative names go into <folder>)
  targets                          everything clickable now, with coordinates
  click X Y | move X Y             in the coordinates `targets` and pictures use
  tap TEXT                         click the first thing that says TEXT
  drag X0 Y0 X1 Y1 [hold]          press, move, release (hold: stay pressed)
  wheel X Y N                      scroll at a spot (N > 0 up, N < 0 down)
  choose N                         pick from an open drop-down
  key enter|esc|tab|space|left|…   one key
  text …  | clear                  type into the box with the caret; empty it
  size W H                         window size
  tray                             what the tray icon's tooltip and menu show
  menu N                           choose a tray menu entry
  pair <name>                      a device finishes Bluetooth pairing under this name
  devices | link ID on|off         list; a device connects or drops
  cross ID                         the pointer goes onto a device (0: back)
  bluetooth on|off | adapter ok|none|norole
  wait MS
"""
import os, struct, subprocess, sys, time, zlib


def shrink(path):
    """Compress the app's uncompressed PNG in place."""
    try:
        d = open(path, "rb").read()
        w, h = struct.unpack(">II", d[16:24])
        i, idat = 8, b""
        while i < len(d):
            n = struct.unpack(">I", d[i:i + 4])[0]
            if d[i + 4:i + 8] == b"IDAT":
                idat += d[i + 8:i + 8 + n]
            i += 12 + n
        raw = zlib.decompress(idat)
        rows = bytearray()
        for y in range(h):
            r = raw[y * (w * 4 + 1) + 1:(y + 1) * (w * 4 + 1)]
            rgb = bytearray(w * 3)
            rgb[0::3], rgb[1::3], rgb[2::3] = r[0::4], r[1::4], r[2::4]
            rows += b"\0" + rgb
        chunk = lambda k, b: struct.pack(">I", len(b)) + k + b + struct.pack(">I", zlib.crc32(k + b))
        open(path, "wb").write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(bytes(rows), 6)) + chunk(b"IEND", b""))
    except Exception as e:
        print(f"(could not compress {path}: {e})")


def main():
    a = sys.argv[1:]
    if len(a) < 2:
        sys.exit(__doc__)
    folder, a = os.path.abspath(a[0]), a[1:]
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    exe = os.environ.get("ONECURSOR_EXE", os.path.join(root, "target", "debug", "onecursor.exe"))
    settings = None
    while a and a[0].startswith("--"):
        if a[0] == "--exe":
            exe = a[1]
        elif a[0] == "--settings":
            settings = a[1]
        a = a[2:]
    os.makedirs(folder, exist_ok=True)
    cfg, alive = os.path.join(folder, "config.toml"), os.path.join(folder, "pid")
    inp, out = os.path.join(folder, "in.txt"), os.path.join(folder, "out.txt")

    def running():
        try:
            pid = open(alive).read().strip()
            r = subprocess.run(["tasklist", "/FI", f"PID eq {pid}", "/NH"], capture_output=True, text=True).stdout
            return pid in r.split()
        except OSError:
            return False

    if not running():
        for f in (inp, out):
            if os.path.exists(f):
                os.remove(f)
        if settings and not os.path.exists(cfg):
            open(cfg, "w", encoding="utf-8").write(open(settings, encoding="utf-8").read())
        env = dict(os.environ, ONECURSOR_DRIVE=folder, ONECURSOR_SETTINGS=cfg)
        p = subprocess.Popen([exe], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL, creationflags=0x208)
        open(alive, "w").write(str(p.pid))
        time.sleep(1.2)
    cmds = ["snap " + os.path.join(folder, c[5:].strip()) if c.startswith("snap ") else c for c in a]
    tmp = inp + ".tmp"
    open(tmp, "w", encoding="utf-8").write("\n".join(cmds) + "\n")
    os.replace(tmp, inp)
    for _ in range(600):
        if os.path.exists(out):
            time.sleep(0.02)
            sys.stdout.reconfigure(encoding="utf-8")
            print(open(out, encoding="utf-8").read())
            os.remove(out)
            break
        if any(c == "quit" for c in cmds) and not running():
            print("the test copy quit")
            break
        time.sleep(0.05)
    else:
        sys.exit("no answer: the test copy may have crashed; see oneCursor.log in " + folder)
    for c in cmds:
        if c.startswith("snap ") and os.path.exists(c[5:]):
            shrink(c[5:])


main()
