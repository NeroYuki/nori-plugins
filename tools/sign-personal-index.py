"""Sign the local personal plugin index using a persistent private key."""
import argparse
import hashlib
import json
from pathlib import Path
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.hazmat.primitives.serialization import Encoding, PrivateFormat, PublicFormat, NoEncryption

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--index", type=Path, default=Path("dist/personal-index.json"))
    parser.add_argument("--key", type=Path, default=Path(".signing/ed25519.key"))
    args = parser.parse_args()
    index = json.loads(args.index.read_text(encoding="utf-8"))
    assets = []
    for plugin in index["plugins"]:
        for version in plugin["versions"]:
            from urllib.parse import urlsplit, unquote
            filename = unquote(urlsplit(version["url"]).path).rsplit("/", 1)[-1]
            if not filename.endswith(".noriplugin") or Path(filename).name != filename:
                raise ValueError("Invalid package filename")
            package = args.index.parent / filename
            digest = hashlib.sha256(package.read_bytes()).digest()
            if version["sha256"].lower() != digest.hex():
                raise ValueError("Package digest changed, regenerate the index first")
            assets.append((version, digest))
    if not assets:
        raise ValueError("No package versions in the index")
    args.key.parent.mkdir(parents=True, exist_ok=True)
    if args.key.exists():
        private = Ed25519PrivateKey.from_private_bytes(args.key.read_bytes())
    else:
        private = Ed25519PrivateKey.generate()
        with args.key.open("xb") as target:
            target.write(private.private_bytes(Encoding.Raw, PrivateFormat.Raw, NoEncryption()))
    public = private.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw).hex()
    for version, digest in assets:
        version["key"] = public
        version["signature"] = private.sign(digest).hex()
        Ed25519PublicKey.from_public_bytes(bytes.fromhex(public)).verify(
            bytes.fromhex(version["signature"]), digest)
    temporary = args.index.with_suffix(".tmp")
    temporary.write_text(json.dumps(index, indent=2) + "\n", encoding="utf-8")
    temporary.replace(args.index)
    print(f"Signed and verified {len(assets)} package versions")
    print("Public signing key " + public)

if __name__ == "__main__":
    main()
