#!/usr/bin/env python3
"""Builds an isolated personal plugin index from the packed artifacts in dist/.

    tools/personal_index.py --base-url https://plugins.example/personal

Only the seven personal packages are listed. The result is dist/personal-index.json; it never touches the
official index.json, release URLs or signing keys. Each package URL is `--base-url` plus the artifact's
actual basename, and each sha256 is computed from that artifact's bytes. Name and about come from the
plugin's strings/en.toml; API, extension points, imports, hosts and category come from the manifest packed
into the artifact. README and icon are left out: the repo's own source files are not reachable through the
static host's whitelist, so no `../` source reference is written. A deployable copy under the served
directory can be added later, after coordination, without changing this list.
"""

import argparse
import datetime
import hashlib
import json
import pathlib
import re
import sys
import tomllib
import urllib.parse
import zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
DIST = ROOT / "dist"
OUT = "personal-index.json"

# Exactly the personal packages. Their manifests must use `fm.nori.personal.<name>` so the official
# upstream packages with the same names are never replaced.
PERSONAL = (
    "playback-controls",
    "presence-relay",
    "resonance-companion",
    "resonance-dj",
    "resonance-studio",
    "music-assistant",
    "lyrics-controls",
)
PREFIX = "fm.nori.personal."

# nori's `section::CATEGORIES`, in the order the SDK writes them.
CATEGORIES = ["service", "device", "playback", "other"]
# nori's `POINTS`, in the order of its manifest's bits.
POINTS = ["lifecycle", "hooks", "provider", "sound-stage", "preparation", "automix", "deciders", "slots", "device-control", "lyrics", "scrobbler", "notification", "account", "onboard-eq"]


def leb(b, at):
    """An unsigned LEB128 at `at`: its value and where it ends."""
    value, shift = 0, 0
    while True:
        byte = b[at]
        at += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return value, at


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
        raise ValueError("no nori:plugin section: built without the SDK's plugin!")
    if not b or b[0] not in (1, 2):
        raise ValueError("unreadable nori:plugin manifest")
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
            found.update(name.decode() for name in re.findall(rb"nori:plugin/([a-z-]+)@", wasm[start:start + size]))
        at = start + size
    return sorted(found)


def points(bits):
    return [point for k, point in enumerate(POINTS) if bits & (1 << k)]


def version_numbers(v):
    return [int(part) if part.isdigit() else 0 for part in re.split(r"[.-]", v)]


def package_url(base_url, filename):
    """`base_url` and an artifact's basename, joined once."""
    base = base_url.strip().rstrip("/")
    if base == ".":
        return urllib.parse.quote(filename)
    if not (base.startswith("http://") or base.startswith("https://")):
        raise ValueError("--base-url must be '.' or start with http:// or https://")
    return f"{base}/{urllib.parse.quote(filename)}"


def artifact_for(dist, name):
    """The newest packed artifact whose manifest names this personal package."""
    expected = PREFIX + name
    found = []
    for path in dist.glob(f"{name}-*.noriplugin"):
        wasm = zipfile.ZipFile(path).read("plugin.wasm")
        plugin_id, version, api, bits, net, category = manifest(wasm)
        if plugin_id != expected:
            raise ValueError(f"{path.name} has id {plugin_id}, expected {expected}")
        found.append((version_numbers(version), path, version, api, bits, net, category, wasm))
    if not found:
        raise FileNotFoundError(f"no packed {name} artifact in {dist}")
    found.sort(key=lambda item: item[0])
    return found[-1]


def entry_for(root, dist, name, base_url, released):
    _, path, version, api, bits, net, category, wasm = artifact_for(dist, name)
    plugin_id = PREFIX + name
    words = tomllib.loads((root / name / "strings/en.toml").read_text(encoding="utf-8"))
    entry = {
        "id": plugin_id,
        "name": words.get("name", plugin_id),
        "about": words.get("about"),
        "points": points(bits),
        "imports": imports(wasm),
        "net": net,
        "category": category,
        "versions": [
            {
                "version": version,
                "api": api,
                "released": released,
                "url": package_url(base_url, path.name),
                "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            }
        ],
    }
    return {key: value for key, value in entry.items() if value is not None}


def build_index(dist=DIST, base_url=None, root=ROOT, released=None):
    dist = pathlib.Path(dist)
    root = pathlib.Path(root)
    if not base_url:
        raise ValueError("base_url is required")
    released = released or datetime.date.today().isoformat()
    entries = [entry_for(root, dist, name, base_url, released) for name in PERSONAL]
    entries.sort(key=lambda entry: entry["id"])
    return {"name": "nori personal plugins", "plugins": entries}


def write_index(index, dist=DIST):
    path = pathlib.Path(dist) / OUT
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(index, indent=2) + "\n", encoding="utf-8")
    return path


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", required=True, help="base URL for the packed artifacts")
    parser.add_argument("--dist", default=str(DIST), help="directory of .noriplugin artifacts (default: dist)")
    parser.add_argument("--released", default=None, help="the date to list (default: today)")
    args = parser.parse_args(argv)
    try:
        index = build_index(dist=args.dist, base_url=args.base_url, root=ROOT, released=args.released)
        path = write_index(index, args.dist)
    except (FileNotFoundError, ValueError, zipfile.BadZipFile) as error:
        sys.exit(str(error))
    print(path)


if __name__ == "__main__":
    main()
