"""Check the Focuser 1.0 production delta against the Stage 8 runtime source."""

import argparse
import subprocess
import tomllib

STAGE8 = "da18d7f5996021a9590e7654faf060d7e4e38652"
VERSION = "1.0.0"
PRODUCTION_TREES = {
    "crates": "97d2dbe6ffa0735c775e292ef873e4b9a182c0d3",
    "assets": "d25097f2b6d5e9fec7940ca36b6caacde54947ae",
    "extension": "5685c0d2eab818f518b103aad5ca2104b7666d82",
}
REVIEWED_PATHS = {
    "Cargo.lock",
    "Cargo.toml",
    "crates/focuser-app/src/context.rs",
    "crates/focuser-core/src/db/intentional_override.rs",
    "crates/focuser-core/src/db/mod.rs",
    "crates/focuser-core/src/intentional_override.rs",
    "crates/focuser-ui/build.rs",
    "crates/focuser-ui/frontend/package-lock.json",
    "crates/focuser-ui/frontend/package.json",
    "crates/focuser-ui/frontend/src/routes/settings.tsx",
    "crates/focuser-ui/nsis/native-test.nsi",
    "crates/focuser-ui/src/api.rs",
    "crates/focuser-ui/src/closing.rs",
    "crates/focuser-ui/src/platform/slint_pages/settings.rs",
    "crates/focuser-ui/src/platform/tray.rs",
    "crates/focuser-ui/src/platform/tray/countdown.rs",
    "crates/focuser-ui/src/platform/tray/menu.rs",
    "crates/focuser-ui/src/platform/website_settings.rs",
    "crates/focuser-ui/src/platform/website_settings/policy/tests.rs",
}


def git(*args):
    return subprocess.check_output(["git", *args]).decode("utf-8")


PERSONAL_SOURCE = "1ce66b4a8964b965531f8d75a8e3f84f5d210d10"
PERSONAL_TREE = "77fa925fb9ffe4441aed61ba53c0dc10a963096b"


def verify(personal=False):
    subprocess.run(["git", "merge-base", "--is-ancestor", STAGE8, "HEAD"], check=True)
    if personal:
        if git("rev-parse", "HEAD").strip() != PERSONAL_SOURCE:
            raise ValueError("Expected the exact reviewed personal-validation source")
        if git("rev-parse", "HEAD^{tree}").strip() != PERSONAL_TREE:
            raise ValueError("Expected the exact reviewed personal-validation source tree")
        if git("diff", "--name-only", "HEAD", "--"):
            raise ValueError("Expected the exact reviewed personal-validation source and a clean checkout")
    else:
        paths = set(git("diff", "--name-only", "--no-renames", "-z", STAGE8, "HEAD", "--",
                        "Cargo.toml", "Cargo.lock", "crates", "assets", "extension").split("\0")) - {""}
        if unexpected := paths - REVIEWED_PATHS:
            raise ValueError(f"Additional production delta from Stage 8: {sorted(unexpected)}")
        for path, tree in PRODUCTION_TREES.items():
            if git("rev-parse", f"HEAD:{path}").strip() != tree:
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

    print("Stage 8 ancestry, approved source, and unchanged dependency resolution verified.")
    print("The Stage 8 physical runtime result is historical evidence.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--personal", action="store_true")
    verify(parser.parse_args().personal)
