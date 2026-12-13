#!/usr/bin/env python3
"""Tests for tools/personal_index.py: metadata, URL joining, local references and artifact hashes."""

import hashlib
import json
import pathlib
import tempfile
import unittest
import zipfile

import personal_index


def varint(n):
    out = bytearray()
    while True:
        byte = n & 0x7F
        n >>= 7
        out.append(byte | 0x80 if n else byte)
        if not n:
            return bytes(out)


def text(value):
    encoded = value.encode()
    return len(encoded).to_bytes(2, "little") + encoded


def texts(values):
    return len(values).to_bytes(2, "little") + b"".join(text(value) for value in values)


def manifest_bytes(plugin_id, version, points_bits, net, category, api=9):
    b = bytearray([2])
    b += text(plugin_id)
    b += text(version)
    b += api.to_bytes(4, "little")
    b += points_bits.to_bytes(4, "little")
    b += b"\x00"  # stage
    b += texts(net) + texts([]) + texts([])  # net, signin, overrides
    b += (0).to_bytes(2, "little")  # rows
    b += (0).to_bytes(2, "little")  # menu
    b += (0).to_bytes(2, "little")  # places
    b += (0).to_bytes(2, "little")  # devices
    b += (0).to_bytes(2, "little")  # permissions
    b += (0).to_bytes(2, "little")  # hooks
    b += (0).to_bytes(2, "little")  # wakes
    b += texts([])  # commands
    b += (0).to_bytes(4, "little")  # cache quota
    b += (0).to_bytes(2, "little")  # assets
    b += (0).to_bytes(2, "little")  # each row's page and glyph
    b += bytes([personal_index.CATEGORIES.index(category)])
    b += (0).to_bytes(2, "little")  # cover sizes
    b += texts([])  # pipes
    b += text("") + text("")  # song link
    b += (0).to_bytes(2, "little")  # menu scales
    return bytes(b)


def wasm_with_manifest(manifest, import_names=()):
    body = varint(len("nori:plugin")) + b"nori:plugin" + manifest
    wasm = bytearray(b"\x00asm\x01\x00\x00\x00")
    wasm += b"\x00" + varint(len(body)) + body
    for name in import_names:
        import_body = name.encode()
        wasm += b"\x0a" + varint(len(import_body)) + import_body
    return bytes(wasm)


def write_artifact(dist, name, version, *, net=("lan",), category="playback", points_bits=0b10000001, import_names=("nori:plugin/http@7.0.0",)):
    path = dist / f"{name}-{version}.noriplugin"
    wasm = wasm_with_manifest(manifest_bytes("fm.nori.personal." + name, version, points_bits, list(net), category), import_names)
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as package:
        package.writestr("plugin.wasm", wasm)
    return path


class PersonalIndexTest(unittest.TestCase):
    def test_package_url_joins_base_and_quotes_the_basename(self):
        self.assertEqual(personal_index.package_url(".", "a b-1.noriplugin"), "a%20b-1.noriplugin")
        self.assertEqual(personal_index.package_url("https://example.test/plugins", "a-1.noriplugin"), "https://example.test/plugins/a-1.noriplugin")
        self.assertEqual(personal_index.package_url("https://example.test/plugins/", "a-1.noriplugin"), "https://example.test/plugins/a-1.noriplugin")
        self.assertEqual(personal_index.package_url("https://example.test/base/plugins/", "a b-1.noriplugin"), "https://example.test/base/plugins/a%20b-1.noriplugin")
        with self.assertRaises(ValueError):
            personal_index.package_url("example.test", "a.noriplugin")

    def test_the_index_lists_only_seven_personal_packages_with_manifest_metadata_and_hashes(self):
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            dist = root / "dist"
            dist.mkdir()
            artifacts = {}
            for at, name in enumerate(personal_index.PERSONAL, start=1):
                (root / name / "strings").mkdir(parents=True)
                (root / name / "strings/en.toml").write_text(f'name = "{name} name"\nabout = "{name} about"\n', encoding="utf-8")
                (root / name / "README.md").write_text(f"# {name}\n", encoding="utf-8")
                (root / name / "icon.png").write_bytes(b"icon-" + name.encode())
                artifacts[name] = write_artifact(dist, name, f"0.1.{at}")

            index = personal_index.build_index(dist=dist, base_url="https://example.test/personal/", root=root, released="2026-12-13")
            path = personal_index.write_index(index, dist)
            self.assertEqual(path, dist / "personal-index.json")
            saved = json.loads(path.read_text(encoding="utf-8"))

            self.assertEqual(saved["name"], "nori personal plugins")
            self.assertEqual([entry["id"] for entry in saved["plugins"]], sorted(personal_index.PREFIX + name for name in personal_index.PERSONAL))
            self.assertEqual(len(saved["plugins"]), 7)

            for entry in saved["plugins"]:
                name = entry["id"][len(personal_index.PREFIX):]
                artifact = artifacts[name]
                version = entry["versions"][0]
                self.assertEqual(entry["name"], f"{name} name")
                self.assertEqual(entry["about"], f"{name} about")
                self.assertEqual(version["version"], artifact.name.removeprefix(name + "-").removesuffix(".noriplugin"))
                self.assertEqual(version["api"], 9)
                self.assertEqual(version["released"], "2026-12-13")
                self.assertEqual(version["url"], f"https://example.test/personal/{artifact.name}")
                self.assertEqual(version["sha256"], hashlib.sha256(artifact.read_bytes()).hexdigest())
                self.assertEqual(entry["points"], ["lifecycle", "slots"])
                self.assertEqual(entry["imports"], ["http"])
                self.assertEqual(entry["net"], ["lan"])
                self.assertEqual(entry["category"], "playback")
                # The repo's own README and icon are not reachable through the static host's whitelist.
                self.assertNotIn("readme", entry)
                self.assertNotIn("icon", entry)

    def test_a_missing_or_foreign_artifact_fails_instead_of_guessing(self):
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            dist = root / "dist"
            dist.mkdir()
            for name in personal_index.PERSONAL:
                (root / name / "strings").mkdir(parents=True)
                (root / name / "strings/en.toml").write_text('name = "x"\n', encoding="utf-8")
            for name in personal_index.PERSONAL[:-1]:
                write_artifact(dist, name, "0.1.0")
            with self.assertRaises(FileNotFoundError):
                personal_index.build_index(dist=dist, base_url="https://example.test", root=root, released="2026-12-13")

            write_artifact(dist, personal_index.PERSONAL[-1], "0.1.0")
            bad = dist / "playback-controls-9.9.9.noriplugin"
            with zipfile.ZipFile(bad, "w") as package:
                package.writestr("plugin.wasm", wasm_with_manifest(manifest_bytes("fm.nori.playback-controls", "9.9.9", 0, [], "playback")))
            with self.assertRaises(ValueError):
                personal_index.build_index(dist=dist, base_url="https://example.test", root=root, released="2026-12-13")


if __name__ == "__main__":
    unittest.main()
