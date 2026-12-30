"""Check the Focuser 1.0 production delta against the Stage 8 runtime source."""

import json
from pathlib import Path
import subprocess
import sys
import tomllib

STAGE8 = "da18d7f5996021a9590e7654faf060d7e4e38652"
VERSION = "1.0.0"
PRODUCTION_TREES = {
    "crates": "a7d351e54dba380f1059f0624fdfff0ed558b65c",
    "assets": "d25097f2b6d5e9fec7940ca36b6caacde54947ae",
    "extension": "5685c0d2eab818f518b103aad5ca2104b7666d82",
}
REVIEWED_PATHS = {
    'Cargo.lock',
    'Cargo.toml',
    'crates/focuser-app/src/context.rs',
    'crates/focuser-common/src/appicon.rs',
    'crates/focuser-common/src/appicon_windows.rs',
    'crates/focuser-core/src/db/intentional_override.rs',
    'crates/focuser-core/src/db/mod.rs',
    'crates/focuser-core/src/intentional_override.rs',
    'crates/focuser-ui/Cargo.toml',
    'crates/focuser-ui/build.rs',
    'crates/focuser-ui/frontend/package-lock.json',
    'crates/focuser-ui/frontend/package.json',
    'crates/focuser-ui/frontend/src/routes/settings.tsx',
    'crates/focuser-ui/native-ui/allowances.slint',
    'crates/focuser-ui/native-ui/applications.slint',
    'crates/focuser-ui/native-ui/chevron-down.svg',
    'crates/focuser-ui/native-ui/dashboard.slint',
    'crates/focuser-ui/native-ui/folder-open.svg',
    'crates/focuser-ui/native-ui/schedule.slint',
    'crates/focuser-ui/native-ui/theme.slint',
    'crates/focuser-ui/native-ui/websites.slint',
    'crates/focuser-ui/nsis/native-test.nsi',
    'crates/focuser-ui/src/api.rs',
    'crates/focuser-ui/src/blocker.rs',
    'crates/focuser-ui/src/closing.rs',
    'crates/focuser-ui/src/platform/slint_backend.rs',
    'crates/focuser-ui/src/platform/slint_first_frame.rs',
    'crates/focuser-ui/src/platform/slint_navigation.rs',
    'crates/focuser-ui/src/platform/slint_pages.rs',
    'crates/focuser-ui/src/platform/slint_pages/allowances.rs',
    'crates/focuser-ui/src/platform/slint_pages/applications.rs',
    'crates/focuser-ui/src/platform/slint_pages/dashboard.rs',
    'crates/focuser-ui/src/platform/slint_pages/settings.rs',
    'crates/focuser-ui/src/platform/slint_process.rs',
    'crates/focuser-ui/src/platform/slint_visual_tests.rs',
    'crates/focuser-ui/src/platform/slint_websites.rs',
    'crates/focuser-ui/src/platform/tray.rs',
    'crates/focuser-ui/src/platform/tray/countdown.rs',
    'crates/focuser-ui/src/platform/tray/menu.rs',
    'crates/focuser-ui/src/platform/tray/menu/acrylic.rs',
    'crates/focuser-ui/src/platform/website_settings.rs',
    'crates/focuser-ui/src/platform/website_settings/policy/tests.rs',
}


def git(*args):
    return subprocess.check_output(["git", *args]).decode("utf-8")


def verify(evidence=None):
    subprocess.run(["git", "merge-base", "--is-ancestor", STAGE8, "HEAD"], check=True)
    paths = set(git("diff", "--name-only", "--no-renames", "-z", STAGE8, "HEAD", "--",
                    "Cargo.toml", "Cargo.lock", "crates", "assets", "extension").split("\0")) - {""}
    if unexpected := paths - REVIEWED_PATHS:
        raise ValueError(f"Additional production delta from Stage 8: {sorted(unexpected)}")
    if evidence is None:
        for path, tree in PRODUCTION_TREES.items():
            if git("rev-parse", f"HEAD:{path}").strip() != tree:
                raise ValueError(f"The {path} tree differs from the reviewed 1.0 candidate")
    elif (evidence["source_sha"] != git("rev-parse", "HEAD").strip()
          or evidence["source_tree"] != git("rev-parse", "HEAD^{tree}").strip()):
        raise ValueError("Production tree differs from verified personal approval")
    for path in ("assets", "extension"):
        if git("rev-parse", f"HEAD:{path}").strip() != PRODUCTION_TREES[path]:
            raise ValueError(f"The {path} tree differs from the reviewed 1.0 candidate")

    original = tomllib.loads(git("show", f"{STAGE8}:Cargo.toml"))
    old_version = original["workspace"]["package"]["version"]
    original["workspace"]["package"]["version"] = VERSION
    candidate = tomllib.loads(git("show", "HEAD:Cargo.toml"))
    if original != candidate:
        raise ValueError("Unexpected workspace manifest change from Stage 8")

    original_lock = tomllib.loads(git("show", f"{STAGE8}:Cargo.lock"))
    for package in original_lock["package"]:
        if "source" not in package and package["name"].startswith("focuser-"):
            if package["version"] != old_version:
                raise ValueError("Unexpected Stage 8 workspace package version")
            package["version"] = VERSION
    if original_lock != tomllib.loads(git("show", "HEAD:Cargo.lock")):
        raise ValueError("Dependency resolution changed from Stage 8")

    print("Stage 8 ancestry, reviewed production paths, and unchanged dependency resolution verified.")
    print("The Stage 8 physical runtime result is historical evidence.")


if __name__ == "__main__":
    verify(json.loads(Path(sys.argv[1]).read_text(encoding="utf-8")) if len(sys.argv) == 2 else None)
