"""Build, stage, or verify the Windows Slint payload. Run from the source root."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile


TARGET = "x86_64-pc-windows-msvc"
TOOLCHAIN = "1.100.1"
WORKFLOW = os.getenv("PAYLOAD_WORKFLOW") or ".github/workflows/windows-slint-preview.yml"
BINARIES = ("focuser-ui.exe", "focuser-native.exe", "focuser-cli.exe")
COMMON = ["--release", "--locked", "--target", TARGET]
BUILDS = [
    [*COMMON, "-p", "focuser-ui", "--no-default-features", "--features", "native-slint"],
    [*COMMON, "-p", "focuser-native", "-p", "focuser-cli"],
]


def output(*args):
    return subprocess.check_output(args, text=True, encoding="utf-8").strip()


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def compiler():
    version = output("rustc", "-Vv")
    if (f"release: {TOOLCHAIN}" not in version.splitlines()
            or f"host: {TARGET}" not in version.splitlines()):
        raise ValueError("Unexpected Windows Rust toolchain")
    return version


def build():
    compiler()
    if any(os.getenv(key) for key in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
                                      "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS")):
        raise ValueError("Unexpected Rust compiler flags")
    for args in BUILDS:
        start = time.monotonic()
        subprocess.run(["cargo", "build", *args], check=True, env={**os.environ, "CARGO_INCREMENTAL": "0"})
        print(f"cargo build {' '.join(args)} took {time.monotonic() - start:.1f}s", flush=True)


def context():
    env = os.environ
    sha = env["SOURCE_SHA"]
    if output("git", "rev-parse", "HEAD") != sha:
        raise ValueError("Source checkout differs from validated commit")
    return {
        "schema": "focuser-slint-v1",
        "repository": env["GITHUB_REPOSITORY"],
        "source_sha": sha,
        "source_tree": output("git", "rev-parse", "HEAD^{tree}"),
        "workflow": WORKFLOW,
        "source_ref": "refs/heads/" + env["SOURCE_BRANCH"],
        "run_id": env["PREVIEW_CI"],
        "run_attempt": env["PREVIEW_ATTEMPT"],
        "target": TARGET,
        "rustc": compiler(),
        "cargo_build_args": BUILDS,
        "rustflags": "",
        "cargo_incremental": "0",
        "cargo_lock_sha256": digest(Path("Cargo.lock")),
    }


def stage(destination):
    manifest = context()
    subprocess.run(["git", "diff", "--exit-code", "HEAD", "--"], check=True)
    destination.mkdir()
    release = Path("target", TARGET, "release")
    for name in BINARIES:
        shutil.copyfile(release / name, destination / name)
    manifest["binaries"] = {name: digest(destination / name) for name in BINARIES}
    (destination / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")


def artifact_name(expected):
    return f"focuser-slint-v1-{expected['run_id']}-{expected['run_attempt']}"


def resolve_artifact(expected):
    name = artifact_name(expected)
    listing = json.loads(output("gh", "api", f"repos/{expected['repository']}/actions/runs/"
                                f"{expected['run_id']}/artifacts?name={name}&per_page=2"))
    if listing["total_count"] != 1 or len(listing["artifacts"]) != 1:
        raise ValueError("Expected exactly one payload from the validated run and attempt")
    artifact = listing["artifacts"][0]
    if (artifact["name"] != name or artifact["expired"] is not False
            or type(artifact["id"]) is not int or artifact["id"] <= 0):
        raise ValueError("Invalid or expired payload artifact")
    return artifact


def verify_attestation(archive, expected, artifact_id):
    repo = expected["repository"]
    sha = os.getenv("PAYLOAD_WORKFLOW_SHA") or expected["source_sha"]
    results = json.loads(output(
        "gh", "attestation", "verify", str(archive), "--repo", repo,
        "--signer-workflow", f"{repo}/{WORKFLOW}", "--signer-digest", sha,
        "--source-ref", expected["source_ref"], "--source-digest", sha,
        "--deny-self-hosted-runners", "--predicate-type", "https://slsa.dev/provenance/v1",
        "--format", "json",
    ))
    invocation = (f"https://github.com/{repo}/actions/runs/{expected['run_id']}"
                  f"/attempts/{expected['run_attempt']}")
    subject = {"name": f"{artifact_name(expected)}-{artifact_id}.zip",
               "digest": {"sha256": digest(archive)}}
    for result in results:
        verified = result["verificationResult"]
        if (verified["signature"]["certificate"].get("runInvocationURI") == invocation
                and subject in verified["statement"]["subject"]):
            return
    raise ValueError("No verified attestation for this artifact ID and workflow attempt")


def unpack(archive, expected, destination):
    with zipfile.ZipFile(archive) as payload:
        if sorted(payload.namelist()) != sorted([*BINARIES, "manifest.json"]):
            raise ValueError("Unexpected payload inventory")
        manifest = json.loads(payload.read("manifest.json"))
        hashes = manifest.pop("binaries")
        if manifest != expected or set(hashes) != set(BINARIES):
            raise ValueError("Payload manifest differs from the approved build")
        # Publish the directory only after every binary passes verification.
        with tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
            staged = Path(tmp, "verified")
            staged.mkdir()
            for name in BINARIES:
                path = staged / name
                with payload.open(name) as src, path.open("xb") as dst:
                    shutil.copyfileobj(src, dst)
                if digest(path) != hashes[name]:
                    raise ValueError(f"SHA-256 mismatch for {name}")
            if destination.exists():
                raise FileExistsError(destination)
            staged.rename(destination)


def fetch(destination):
    expected = context()
    artifact = resolve_artifact(expected)
    with tempfile.TemporaryDirectory() as tmp:
        archive = Path(tmp, "payload.zip")
        with archive.open("xb") as stream:
            subprocess.run(["gh", "api", f"repos/{expected['repository']}/actions/artifacts/"
                            f"{artifact['id']}/zip"], stdout=stream, check=True)
        checksum = digest(archive)
        if artifact["digest"] != "sha256:" + checksum:
            raise ValueError("Downloaded archive differs from immutable artifact digest")
        verify_attestation(archive, expected, artifact["id"])
        unpack(archive, expected, destination)
    with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as env:
        print(f"SLINT_ARTIFACT_ID={artifact['id']}", f"SLINT_ARCHIVE_SHA256={checksum}", sep="\n", file=env)
    print(f"Verified artifact {artifact['id']} from Slint run {expected['run_id']} attempt {expected['run_attempt']}")


if __name__ == "__main__":
    command, *args = sys.argv[1:]
    {"build": build, "stage": stage, "fetch": fetch}[command](*map(Path, args))
