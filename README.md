# nori plugins

This is [NeroYuki](https://github.com/NeroYuki)'s personal repository of nori plugins, forked from and
credited to [norifm/nori-plugins](https://github.com/norifm/nori-plugins). It builds seven personal
WebAssembly plugins and publishes them through its own signed index, separate from nori's default index.
Each plugin is a WebAssembly component built with nori's plugin SDK. To learn how plugins work and how to
write one, see [Plugins](https://github.com/norifm/nori/blob/master/docs/developers/plugins.md) in nori's
developer docs.

This repository publishes a clean snapshot of the seven personal packages. The original upstream
sources and history remain in [norifm/nori-plugins](https://github.com/norifm/nori-plugins).
[upstream-index.json](upstream-index.json) preserves its original release catalog. The root `index.json`
lists only the personal packages below, using `fm.nori.personal.<name>` ids so they never replace an
official package with the same name.

## Install in nori

In nori, add this repository as a plugin index by its `index.json` address:

```
https://raw.githubusercontent.com/NeroYuki/nori-plugins/main/index.json
```

The short name for this repository is `NeroYuki/nori-plugins`. nori reads the index from `main`; the
packages it lists are GitHub release assets on this repository, under the `personal-v0.1.0` tag. Each
version in the index carries its sha256, public key and signature from this repository's local signing
identity, so nori can verify each package it downloads.

The personal packages are previews, and client runtime validation is still ongoing. So far only OAuth
and an idle connection through the native SDK have passed; Android playback presence has not been
tested.

## The personal packages

| Plugin | What it adds | Extension points |
|---|---|---|
| `lyrics-controls` | Turns lyrics on or off on your own Octo-Fiesta server | `lifecycle` |
| `music-assistant` | Asks your own Octo-Fiesta server about a song | `lifecycle`, `slots` |
| `playback-controls` | Normal, Nightcore and custom speed and pitch, from the devices sheet | `lifecycle`, `slots` |
| `presence-relay` | Sends what plays to your own Octo-Fiesta server | `hooks`, `lifecycle` |
| `resonance-companion` | Similar songs, paths and Alchemy seeds from a Subsonic server's song menu | `slots` |
| `resonance-dj` | Autofill and queue-ended picks from a Subsonic server | `deciders` |
| `resonance-studio` | Generates a song on your own Octo-Fiesta server and saves it to the library | `lifecycle` |

Each plugin's `README.md` is what listeners read on its page in nori.

The original plugins (`dlna`, `mix-tuning`, `moving-covers`, `ratings`, `sony`, `soundcloud`,
`soundcore`, `youtube-music`) are available from upstream and are outside this personal workspace.
Their release links are kept in `upstream-index.json`.
Plugins for nori's developers (its checks' fixtures, examples, our own hardware) are in
[nori-dev-plugins](https://github.com/norifm/nori-dev-plugins).

### Self-hosted backends

Octo-Fiesta, Resonance and LLM-backed features need backends you run yourself. `presence-relay`,
`lyrics-controls`, `music-assistant` and `resonance-studio` talk to your own Octo-Fiesta server; the
`resonance-*` plugins use Resonance through your Subsonic server. Nothing is sent until you configure
the plugin's address and scoped token in nori's plugin settings on that device. Credentials are never
stored in this repository, and a Discord OAuth client secret is never part of a plugin: any OAuth
exchange belongs on the server.

## Build a plugin

The toolchain is pinned in `rust-toolchain.toml`, with the `wasm32-wasip2` target. To build one plugin
and pack it into `dist/`, run:

```sh
python3 tools/pack.py playback-controls
```

Packages are written to `dist/<plugin>-<version>.noriplugin`. Pass plugin names explicitly if your
checkout retains upstream source directories outside this workspace. To try one, install the file in
nori with **Install from file** on the **Get plugins** page.

## Pack and test the personal packages

Pack the seven personal packages by name:

```sh
python3 tools/pack.py playback-controls presence-relay resonance-companion resonance-dj resonance-studio music-assistant lyrics-controls
```

Do not pass `--release` here: it writes the root `index.json` with upstream release URLs and a
`<plugin>-<version>` tag, which is not how this fork publishes.

Run their tests with the pinned toolchain:

```sh
cargo test -p playback-controls -p presence-relay -p resonance-companion -p resonance-dj -p resonance-studio -p music-assistant -p lyrics-controls
```

The packing and index scripts need Python 3.11+ (they read `tomllib`), and the index signing script
needs [cryptography](https://cryptography.io/):

```sh
python -m pip install cryptography
```

To make an isolated index from the packed artifacts:

```sh
python3 tools/personal_index.py --base-url .
python3 tools/sign-personal-index.py
```

That writes and signs only `dist/personal-index.json`; it never edits the root `index.json`. For
Octo-Fiesta's `/nori-plugins/index.json` route, `--base-url .` keeps each package URL relative to the
index. `dist/` stays gitignored. The index leaves out README and icon references because the repo's
source files sit outside the directory a static host serves from; each packed `.noriplugin` already
carries its README and icon.

For an index whose packages live on the GitHub release, pass that release's asset address instead:

```sh
python3 tools/personal_index.py --base-url https://github.com/NeroYuki/nori-plugins/releases/download/personal-v0.1.0
python3 tools/sign-personal-index.py
```

Keep `.signing/` private and back up its key so future versions retain the same signing identity. The
signed relative-URL index used by the live Octo server (`dist/personal-index.json`) stays separate from
the GitHub index.

## Publish the personal packages

The personal release is a manually signed batch under the `personal-v0.1.0` tag. There is no automated
workflow for it: GitHub Actions has no signing key, and the private key is never uploaded. The current
`personal-v0.1.0` upload is handled by hand.

To make a later batch safely:

1. Pack the seven personal packages and run their tests (above).
2. Generate the index with the release's asset URLs, then sign it locally with
   `tools/sign-personal-index.py`.
3. Create the `personal-v0.1.0` (or new) release and upload the matching
   `<name>-0.1.0.noriplugin` assets.
4. Copy the signed `dist/personal-index.json` to the root `index.json`, commit and push.

The root index must list only the seven personal packages, and each version URL must point at its
release asset, such as
`https://github.com/NeroYuki/nori-plugins/releases/download/personal-v0.1.0/<name>-0.1.0.noriplugin`.
Do not push upstream-style `<plugin>-<version>` tags here expecting a release; the upstream workflow is
guarded (below) and this repository has no replacement for it.

## The upstream release workflow

`.github/workflows/release.yml` is retained from upstream for provenance and guarded with
`if: github.repository == 'norifm/nori-plugins'`, so tags in this personal repository cannot invoke the
upstream unsigned index writer. In upstream, pushing a tag `<plugin>-<version>` checks that the tag
matches the plugin's `Cargo.toml` and runs its tests. It then packs the plugin, makes a GitHub release
with the package, and commits the new version to the upstream `index.json` on `main`. Nobody writes the
upstream index by hand.

Packing is deterministic. To check an upstream release, pack its tag again and compare the sha256 with
the one in `index.json`.

## Keys and environment

`.env`, `.env.*` and `*.env` are gitignored; `.env.example` is the only committed template. It holds
reserved example addresses and empty secret values. It is a local reference, not a file nori or the
packed plugins load: set the real server address, scoped token and device name in nori's plugin settings
on each device. The private signing key lives in `.signing/`, which is also gitignored. It is never
committed, uploaded to GitHub, or added to GitHub Actions secrets; keep it backed up so future pinned
updates keep the same signing identity.

Before committing, scan the staged files with Gitleaks:

```sh
gitleaks git --pre-commit --staged --redact
```

The configuration keeps the default rules and exempts only the exact public Ed25519 verification
key used in the package index. Private signing keys and account credentials are not exempted.

## The SDK

The SDK comes from nori's repository, at the commit that `Cargo.lock` names. To move it to nori's newest
commit, run `cargo update -p nori-plugin-sdk`. To build against your own nori checkout while you change
the SDK, run:

```sh
cargo build --config 'patch."https://github.com/norifm/nori".nori-plugin-sdk.path="../nori/crates/plugin-sdk"'
```

That command rewrites `Cargo.lock` to the local path. Do not commit that change.

## The repository

nori reads `index.json` from this repository's `main` branch and offers the newest version of each
personal plugin that its plugin API runs. `upstream-index.json` keeps the original upstream release
list. Any static host can serve another repo of the same shape, and users add it by the address of its
`index.json`. The index format, signatures and API versions are in the
[plugin reference](https://github.com/norifm/nori/blob/master/docs/developers/plugin-reference.md).

## License

AGPL-3.0-or-later; the full text is in [LICENSE](LICENSE). The plugins are inherited from
[norifm/nori-plugins](https://github.com/norifm/nori-plugins), with attribution retained, and the
personal changes are released under the same license.
