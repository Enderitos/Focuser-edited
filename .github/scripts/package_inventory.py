"""Inspect the reviewed Stage 6D NSIS layout and published personal package."""
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile
import zipfile

from slint_payload import BINARIES, digest, check_digest, check_inventory, zip_inventory

INSTALLER = "Focuser-Slint-Websites-Block-Lists-x64-setup.exe"
DOCUMENTS = (
    "Focuser-LICENSE.txt", "Inter-OFL.txt", "Lucide-LICENSE.txt",
    "Slint-Royalty-free-2.0.md", "native-dependencies.txt", "Third-party-notices.txt",
)
PACKAGE = (INSTALLER, INSTALLER + ".sha256", "build-evidence.json", *DOCUMENTS)
# Audited NSIS 3.13 resources from the retained Stage 6D artifact.
RESOURCES = {
    "$PLUGINSDIR/modern-wizard.bmp": "aac8453993350fc7ba5180bbaf48ce0cb9bac8ade0da9d69c27f33a00a2fc698",
    "$PLUGINSDIR/nsDialogs.dll": "9c76f4d53ceee2a471c936e0899688405e1009ce962d140e9acb49ed68d114cb",
    "$PLUGINSDIR/System.dll": "afe032f942e2ed0bf7494ec08ba813f5739fb522c640bde81d30ecaf9f894432",
    "$PLUGINSDIR/nsExec.dll": "1dee37f6abb2dec9e767bd022d29386b6b295bbd55bf316d2649b8d298f89e9d",
}
HELPER = "$_13_/focuser-setup.exe"
PAYLOAD = "$_13_/payload/"
UNINSTALLER = PAYLOAD + "uninstall.exe"
IDENTITY = PAYLOAD + "build-identity.json"


def nsis_inventory(listing, expected):
    paths = []
    for block in re.split(r"\n\s*\n", listing.strip()):
        fields = {}
        for line in block.splitlines():
            field, sep, value = line.partition(" = ")
            if not sep or field in fields:
                raise ValueError("Malformed NSIS inventory")
            fields[field] = value
        if fields.get("Folder") not in (None, "-") or fields.get("Attributes"):
            raise ValueError("Unexpected NSIS entry attributes")
        paths.append(fields["Path"].replace("\\", "/"))
    check_inventory(paths, expected)


def tree_inventory(root, expected):
    def walk(directory):
        for entry in directory.iterdir():
            info = entry.lstat()
            if getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                raise ValueError("Unexpected reparse point")
            if stat.S_ISREG(info.st_mode):
                yield entry.relative_to(root).as_posix()
            elif stat.S_ISDIR(info.st_mode) and any(
                name.startswith(entry.relative_to(root).as_posix() + "/") for name in expected
            ):
                yield from walk(entry)
            else:
                raise ValueError(f"Unexpected filesystem entry: {entry.name}")
    check_inventory(walk(root), expected)


def inspect_nsis(extractor, archive, root, hashes, additional=()):
    expected = (*hashes, *additional)
    command = [str(extractor)]
    listing = subprocess.check_output(
        [*command, "l", "-tNsis", "-ba", "-slt", "-sccUTF-8", "--", str(archive)],
        encoding="utf-8",
    )
    nsis_inventory(listing, expected)
    root.mkdir()
    subprocess.run([*command, "x", "-tNsis", "-y", f"-o{root}", "--", str(archive)],
                   check=True, stdout=subprocess.DEVNULL)
    tree_inventory(root, expected)
    for name, sha in hashes.items():
        check_digest(root / name, sha)


def verify_nsis(extractor, archive, root, identity, app_version, source_sha, binary_hashes):
    if set(binary_hashes) != set(BINARIES):
        raise ValueError("Missing authenticated binary hashes")
    embedded = json.loads(identity.read_text(encoding="ascii"))
    if embedded != {"sourceSha": source_sha, "applicationVersion": app_version,
                    "binaries": binary_hashes}:
        raise ValueError("Build identity differs from authenticated payload")
    shared = {**RESOURCES, HELPER: binary_hashes["focuser-ui.exe"]}
    hashes = {**shared, **{PAYLOAD + name: sha for name, sha in binary_hashes.items()},
              IDENTITY: digest(identity)}
    inspect_nsis(extractor, archive, root, hashes, (UNINSTALLER,))
    with tempfile.TemporaryDirectory(dir=root.parent) as tmp:
        inspect_nsis(extractor, root / UNINSTALLER, Path(tmp, "uninstall"), shared)
    hashes[UNINSTALLER] = digest(root / UNINSTALLER)
    return [{"path": name, "sha256": sha} for name, sha in sorted(hashes.items())]


def verify_package(archive, stage):
    tree_inventory(stage, PACKAGE)
    with zipfile.ZipFile(archive) as package:
        zip_inventory(package, PACKAGE)
        for name in PACKAGE:
            with package.open(name) as entry:
                if hashlib.file_digest(entry, "sha256").hexdigest() != digest(stage / name):
                    raise ValueError(f"Published package differs from verified stage: {name}")


if __name__ == "__main__":
    command, *args = sys.argv[1:]
    if command == "nsis":
        extractor, archive, root, identity, evidence = map(Path, args)
        files = verify_nsis(extractor, archive, root, identity, os.environ["NATIVE_APP_VERSION"],
                            os.environ["SOURCE_SHA"], json.loads(os.environ["SLINT_BINARY_SHA256"]))
        evidence.write_text(json.dumps(files), encoding="utf-8")
    elif command == "stage":
        tree_inventory(Path(args[0]), PACKAGE)
    elif command == "zip":
        verify_package(*map(Path, args))
    else:
        raise ValueError(f"Unknown command: {command}")
