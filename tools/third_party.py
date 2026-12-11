"""Writes THIRD_PARTY_LICENSES.txt: every library built into xl.exe and the installer, with its license files.

Run from the repo root after changing dependencies:  python tools/third_party.py
"""
import json, os, subprocess, sys

meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--filter-platform", "x86_64-pc-windows-msvc"], text=True))
pkgs = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
ours = {p["id"] for p in meta["packages"] if p["source"] is None}

# Libraries reachable from our crates through normal (shipped) dependencies; build-only tools are left out.
seen, stack = set(), list(ours)
while stack:
    for d in nodes[stack.pop()]["deps"]:
        if any(k["kind"] is None for k in d["dep_kinds"]) and d["pkg"] not in seen:
            seen.add(d["pkg"])
            stack.append(d["pkg"])

NAMES = ("license", "licence", "copying", "notice", "copyright", "unlicense", "ofl", "ufl")
out = ["Third-party software in XL",
       "=" * 26,
       "",
       "XL itself is under the PolyForm Noncommercial License 1.0.0 (see LICENSE).",
       "It is built with the open-source libraries below, which keep their own licenses.",
       ""]
for p in sorted((pkgs[i] for i in seen), key=lambda p: (p["name"], p["version"])):
    root = os.path.dirname(p["manifest_path"])
    out += ["-" * 78, f'{p["name"]} {p["version"]}  ({p.get("license") or "see files below"})']
    if p.get("repository"):
        out.append(p["repository"])
    files = []
    for d in (root, os.path.join(root, "fonts")):
        if os.path.isdir(d):
            files += [os.path.join(d, f) for f in sorted(os.listdir(d))
                      if os.path.isfile(os.path.join(d, f)) and f.lower().startswith(NAMES)]
    for f in files:
        out += ["", f"--- {os.path.basename(f)} ---", open(f, encoding="utf-8", errors="replace").read().strip()]
    if not files:
        out += ["", "(No license file in the package; its license is the one named above.)"]
    out.append("")

open("THIRD_PARTY_LICENSES.txt", "w", encoding="utf-8", newline="\n").write("\n".join(out))
print(f"{len(seen)} libraries written to THIRD_PARTY_LICENSES.txt")
