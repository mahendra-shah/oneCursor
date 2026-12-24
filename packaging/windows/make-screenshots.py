#!/usr/bin/env python3
"""Pictures for the Store listing, taken from a private test copy of the app.

  python packaging/windows/make-screenshots.py [--name "Reserved Name"] [--version 1.0.0]

Example devices only, nothing of this PC's own; results in packaging/windows/listing/screenshots.
"""
import os, shutil, subprocess, sys

here = os.path.dirname(os.path.abspath(__file__))
root = os.path.dirname(os.path.dirname(here))
arg = lambda k, d: sys.argv[sys.argv.index(k) + 1] if k in sys.argv else d
name, version = arg("--name", "oneCursor"), arg("--version", "1.0.0")
work = os.path.join(root, "target", "store-pictures")
out = os.path.join(here, "listing", "screenshots")
env = dict(os.environ, CARGO_TARGET_DIR=work, ONECURSOR_APP_NAME=name, ONECURSOR_APP_VERSION=version, COMPUTERNAME="STUDIO-PC")
subprocess.run(["cargo", "build", "-q", "-p", "onecursor"], cwd=root, env=env, check=True)
env["ONECURSOR_EXE"] = os.path.join(work, "debug", "onecursor.exe")
os.makedirs(out, exist_ok=True)


def drive(folder, *cmds):
    folder = os.path.join(work, folder)
    shutil.rmtree(folder, ignore_errors=True)
    r = subprocess.run([sys.executable, os.path.join(root, "scripts", "ui-drive.py"), folder, "--settings", os.path.join(here, "listing", "example-desk.toml"), *cmds, "quit"],
                       env=env, capture_output=True, text=True, encoding="utf-8")
    if r.returncode or "saved" not in r.stdout:
        sys.exit(r.stdout + r.stderr)


pic = lambda f: "snap " + os.path.join(out, f)
size = ["welcomed", "size 1440 900", "looks dark 1.15", "link 1 on", "link 2 on", "link 3 on", "wait 300"]
drive("a", *size, "wait 200", pic("1-arrange.png"), "tap iPad", "wait 100", pic("2-device.png"),
      "looks light 1.15", "wait 100", pic("5-light.png"))
drive("b", *size, "tap Add a device", "wait 100", "tap iPhone or iPad", "wait 100", pic("3-add.png"))
drive("c", *size, "tap Effects", "wait 100", pic("4-effects.png"), "tap Shortcuts", "wait 100", pic("6-shortcuts.png"))
print("pictures in " + out)
