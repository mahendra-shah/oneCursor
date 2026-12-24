#!/usr/bin/env python3
"""Write licences.txt: the licence of every third-party crate in the Windows build.

  python packaging/windows/make-licences.py        (needs cargo; run after dependencies change)
"""
import json, os, subprocess

here = os.path.dirname(os.path.abspath(__file__))
root = os.path.dirname(os.path.dirname(here))
meta = json.loads(subprocess.run(
    ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", "x86_64-pc-windows-msvc"],
    cwd=root, capture_output=True, check=True).stdout)
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}

# What ends up in the program: normal dependencies only, from the app down.
todo = [i for i, p in packages.items() if p["name"] == "onecursor"]
seen = set()
while todo:
    i = todo.pop()
    if i in seen:
        continue
    seen.add(i)
    todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]

texts, used = {}, []
for i in sorted(seen, key=lambda i: packages[i]["name"]):
    p = packages[i]
    if p["source"] is None:
        continue
    folder = os.path.dirname(p["manifest_path"])
    files = sorted(f for f in os.listdir(folder) if f.lower().startswith(("license", "licence", "copying", "unlicense")))
    # "MIT OR Apache-2.0": MIT is the one taken.
    mit = [f for f in files if "mit" in f.lower()]
    text = "\n\n".join(open(os.path.join(folder, f), encoding="utf-8", errors="replace").read().strip() for f in (mit or files) if os.path.isfile(os.path.join(folder, f)))
    used.append((p["name"], p["version"], p["license"], p.get("repository") or ""))
    texts.setdefault(text or f"(No licence file in the package. Licence: {p['license']}.)", []).append(p["name"])

own = open(os.path.join(root, "LICENSE"), encoding="utf-8").read().strip()
out = ["oneCursor", "", own, "", "", "Third-party software in this program", "=" * 36, ""]
out += [f"{n} {v}  ({l})  {r}".rstrip() for n, v, l, r in used]
for text, names in texts.items():
    out += ["", "", ", ".join(sorted(set(names))), "-" * 36, text]
data = "\r\n".join("\n".join(out).replace("\r\n", "\n").split("\n")) + "\r\n"
open(os.path.join(here, "licences.txt"), "w", encoding="utf-8", newline="").write(data)
print(f"licences.txt: {len(used)} packages, {len(texts)} different licence texts")
