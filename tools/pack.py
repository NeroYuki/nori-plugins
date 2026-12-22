#!/usr/bin/env python3
"""Builds plugins for wasm32-wasip2 and packs each as dist/<name>-<version>.noriplugin (its plugin.wasm, its
strings/, and its icon.png and README.md if it has them); the version is the one the SDK's plugin! wrote into the wasm.

    tools/pack.py [name ...]             every plugin, or those named
    tools/pack.py name --release         and adds that version to index.json, the repo nori reads, at
                                         the URL of the release tagged <name>-<version>
    tools/pack.py --links                points index.json at each plugin's README and icon, builds nothing

A release is made by the release workflow when a tag <name>-<version> is pushed; index.json is never
written by hand."""

import datetime
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import tomllib
import zipfile

root = pathlib.Path(__file__).resolve().parent.parent
dist = root / "dist"


def points(bits):
    """The extension points in a manifest's bits."""
    return [p for k, p in enumerate(POINTS) if bits & (1 << k)]


def links(name):
    """Plugin `name`'s README and icon on the main branch: what a repo's page shows of every version."""
    raw = f"https://raw.githubusercontent.com/norifm/nori-plugins/main/{name}"
    return {key: f"{raw}/{file}" for key, file in (("readme", "README.md"), ("icon", "icon.png")) if (root / name / file).exists()}


def leb(b, at):
    """An unsigned LEB128 at `at`: its value and where it ends."""
    v, shift = 0, 0
    while True:
        byte = b[at]
        at += 1
        v |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return v, at


def section(wasm, name):
    """The first custom section `name` in a module or component, nested modules and components included."""
    at = 8
    while at < len(wasm):
        kind, size_at = wasm[at], at + 1
        size, start = leb(wasm, size_at)
        body = wasm[start:start + size]
        if kind == 0:
            n, s = leb(body, 0)
            if body[s:s + n].decode() == name:
                return body[s + n:]
        # A component's nested core module (1) or component (4).
        elif wasm[4:8] == b"\x0d\x00\x01\x00" and kind in (1, 4):
            found = section(body, name)
            if found is not None:
                return found
        at = start + size
    return None


def manifest(wasm):
    """The id, version, API version, extension point bits, hosts and category the SDK's plugin! wrote.

    Reads format 2 (and older format 1 sections): groups after a plugin's last are absent, and the
    category defaults to Other when the section predates it."""
    b = section(wasm, "nori:plugin")
    if b is None:
        sys.exit("no nori:plugin section: built without the SDK's plugin!")
    if not b or b[0] not in (1, 2):
        sys.exit("unreadable nori:plugin manifest")
    at = 1
    def take(n):
        nonlocal at
        at += n
        return b[at - n:at]
    def u16():
        return int.from_bytes(take(2), "little")
    def text():
        return take(u16()).decode()
    def texts():
        return [text() for _ in range(u16())]
    plugin_id, version = text(), text()
    api, bits = int.from_bytes(take(4), "little"), int.from_bytes(take(4), "little")
    take(1)  # the stage
    net, _signin, _overrides = texts(), texts(), texts()
    for _ in range(u16()):  # rows: id, kind, options, four numbers, hint, unit, decimals, url
        text(), take(1), texts(), take(32), text(), text(), take(1), text()
    for _ in range(u16()):  # menu actions: id, glyph, kinds
        text(), take(1), take(u16())
    take(u16())  # places
    if at < len(b):  # absent from a plugin built before devices
        for _ in range(u16()):  # devices: name, service, vendor
            text(), text(), take(4)
    if at < len(b):  # a plugin built before the remaining fields ends here
        take(u16()), take(u16()), take(u16())  # permissions, hooks, wakes
        texts(), take(4)  # commands, the cache's quota
        for _ in range(u16()):  # assets: name, url, size, sha256
            text(), text(), take(8), text()
    if at < len(b):  # each row's page and glyph, from API 5 on
        for _ in range(u16()):
            text(), take(1)
    # Absent from a plugin built before categories, which is Other.
    category = CATEGORIES[min(b[at], len(CATEGORIES) - 1)] if at < len(b) else CATEGORIES[-1]
    return plugin_id, version, api, bits, net, category


def imports(wasm):
    """The host interfaces a component imports, by name, from its import sections (10)."""
    found, at = set(), 8
    while at < len(wasm):
        kind = wasm[at]
        size, start = leb(wasm, at + 1)
        if kind == 10:
            found.update(n.decode() for n in re.findall(rb"nori:plugin/([a-z-]+)@", wasm[start:start + size]))
        at = start + size
    return sorted(found)


def needs(wasm):
    """What an index says a plugin reaches for, which a client judges it by, and the page it is listed on."""
    _, _, _, bits, net, category = manifest(wasm)
    return {"points": points(bits), "imports": imports(wasm), "net": net, "category": category}



REPO = "https://github.com/norifm/nori-plugins"
# nori's `section::CATEGORIES`, in the order the SDK writes them.
CATEGORIES = ["service", "device", "playback", "other"]
# nori's `POINTS`, in the order of its manifest's bits.
POINTS = ["lifecycle", "hooks", "provider", "sound-stage", "preparation", "automix", "deciders", "slots", "device-control", "lyrics", "scrobbler", "notification", "account", "onboard-eq"]

args = [a for a in sys.argv[1:] if not a.startswith("--")]
release = "--release" in sys.argv
names = args or [p.parent.name for p in sorted(root.glob("*/Cargo.toml"))]
if release and len(names) != 1:
    sys.exit("--release packs one plugin")
dist.mkdir(exist_ok=True)
# Panic messages keep source paths: named the same on every machine, a tag builds to the same bytes anywhere.
cargo_home = os.environ.get("CARGO_HOME", pathlib.Path.home() / ".cargo")
env = {**os.environ, "RUSTFLAGS": f"--remap-path-prefix={root}=nori-plugins --remap-path-prefix={cargo_home}=cargo"}
if "--links" in sys.argv:
    index_file = root / "index.json"
    index = json.loads(index_file.read_text())
    for entry in index["plugins"]:
        name = entry["source"].rsplit("/", 1)[1]
        entry.update(links(name))
        packed = sorted(dist.glob(f"{name}-[0-9]*.noriplugin"))
        if packed:
            entry.update(needs(zipfile.ZipFile(packed[-1]).read("plugin.wasm")))
    index_file.write_text(json.dumps(index, indent=2) + "\n")
    sys.exit()

for name in names:
    # One plugin per build, as its release builds it: several at once share their dependencies' features.
    subprocess.run(["cargo", "build", "-j4", "--release", "--target", "wasm32-wasip2", "-p", name], cwd=root, check=True, env=env)
    wasm = (root / "target/wasm32-wasip2/release" / f"{name.replace('-', '_')}.wasm").read_bytes()
    plugin_id, version, api, *_ = manifest(wasm)
    out = dist / f"{name}-{version}.noriplugin"
    files = [("plugin.wasm", wasm)] + [(f"strings/{s.name}", s.read_bytes()) for s in sorted((root / name / "strings").glob("*.toml"))]
    files += [(extra, (root / name / extra).read_bytes()) for extra in ("icon.png", "README.md") if (root / name / extra).exists()]
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        for path, data in files:
            # A fixed date: the same files pack to the same bytes, and the same sha256.
            z.writestr(zipfile.ZipInfo(path, date_time=(1980, 1, 1, 0, 0, 0)), data, zipfile.ZIP_DEFLATED)
    print(out.relative_to(root))
    if not release:
        continue
    tag = f"{name}-{version}"
    index_file = root / "index.json"
    index = json.loads(index_file.read_text()) if index_file.exists() else {"plugins": []}
    words = tomllib.loads((root / name / "strings/en.toml").read_text())
    entry = next((p for p in index["plugins"] if p["id"] == plugin_id), None)
    if entry is None:
        entry = {"id": plugin_id, "versions": []}
        index["plugins"].append(entry)
    # The newest release names the plugin; every version stays listed.
    entry.update({"name": words.get("name", plugin_id), "about": words.get("about"), "source": f"{REPO}/tree/{tag}/{name}", **needs(wasm), **links(name)})
    entry["versions"] = [v for v in entry["versions"] if v["version"] != version]
    entry["versions"].insert(0, {
        "version": version,
        "api": api,
        "released": datetime.date.today().isoformat(),
        "url": f"{REPO}/releases/download/{tag}/{out.name}",
        "sha256": hashlib.sha256(out.read_bytes()).hexdigest(),
    })
    index["plugins"].sort(key=lambda p: p["id"])
    index_file.write_text(json.dumps(index, indent=2) + "\n")
    print(index_file.relative_to(root))
