"""Build, stage, or verify the Windows Slint payload. Run from the source root."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import zipfile


TARGET = "x86_64-pc-windows-msvc"
TOOLCHAIN = "1.100.1"
DEFAULT_WORKFLOW = ".github/workflows/windows-slint-preview.yml"
BINARIES = ("focuser-ui.exe", "focuser-native.exe", "focuser-cli.exe")
DEPENDENCIES = "native-dependencies.txt"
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


def check_digest(path, expected):
    if digest(path) != expected:
        raise ValueError(f"SHA-256 mismatch for {path.name}")


def check_inventory(paths, expected):
    seen = set()
    for path in paths:
        # Literal ASCII components only. No traversal, drive letters, ADS,
        # trailing dots, Windows device names or normalization aliases.
        if any(not re.fullmatch(r"[A-Za-z0-9_$.-]+", part)
               or part.endswith(".")
               or re.fullmatch(r"CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9]",
                               part.split(".")[0], re.IGNORECASE)
               for part in path.split("/")):
            raise ValueError(f"Unsafe archive path: {path!r}")
        if path.casefold() in seen:
            raise ValueError(f"Duplicate archive entry: {path!r}")
        seen.add(path.casefold())
        if path not in expected:
            raise ValueError(f"Unexpected archive entry: {path!r}")
    if len(seen) != len(expected):
        raise ValueError("Missing required archive entries")


def zip_inventory(archive, expected):
    infos = archive.infolist()
    check_inventory((entry.orig_filename for entry in infos), expected)
    for entry in infos:
        mode = entry.external_attr >> 16
        if (entry.filename != entry.orig_filename or entry.is_dir()
                or stat.S_IFMT(mode) not in (0, stat.S_IFREG)
                or entry.external_attr & 0x410):
            raise ValueError(f"Unexpected archive entry type: {entry.orig_filename!r}")


def workflow_identity(source_sha):
    workflow = os.getenv("PAYLOAD_WORKFLOW")
    signer_sha = os.getenv("PAYLOAD_WORKFLOW_SHA")
    if workflow is None and signer_sha is None:
        return DEFAULT_WORKFLOW, source_sha
    if (not workflow or not re.fullmatch(r"\.github/workflows/[a-z0-9-]+\.yml", workflow)
            or not signer_sha or not re.fullmatch(r"[0-9a-f]{40}", signer_sha)):
        raise ValueError("Incomplete or invalid payload workflow pins")
    return workflow, signer_sha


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
        "workflow": workflow_identity(sha)[0],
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


def check_dependencies(path):
    entries = path.read_text(encoding="utf-8-sig").splitlines()
    if (any(re.match(r"^(tauri(?:-| )|wry |webview2|electron|cef(?:-| )|wgpu |femtovg |skia-safe )", line)
            for line in entries) or not any(line.startswith("i-slint-renderer-software ") for line in entries)):
        raise ValueError("Unexpected native dependency inventory")


def stage(destination, dependencies=None):
    manifest = context()
    subprocess.run(["git", "diff", "--exit-code", "HEAD", "--"], check=True)
    destination.mkdir()
    release = Path("target", TARGET, "release")
    for name in BINARIES:
        shutil.copyfile(release / name, destination / name)
    manifest["binaries"] = {name: digest(destination / name) for name in BINARIES}
    if dependencies is not None:
        check_dependencies(dependencies)
        shutil.copyfile(dependencies, destination / DEPENDENCIES)
        manifest["dependency_inventory_sha256"] = digest(destination / DEPENDENCIES)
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
    expected_id = os.getenv("EXPECTED_PAYLOAD_ID")
    expected_digest = os.getenv("EXPECTED_PAYLOAD_SHA256")
    if expected_id is not None or expected_digest is not None:
        if str(artifact["id"]) != expected_id or artifact["digest"] != f"sha256:{expected_digest}":
            raise ValueError("Payload artifact differs from the producer outputs")
    return artifact


def verify_attestation(archive, expected, artifact_id):
    repo = expected["repository"]
    workflow, sha = workflow_identity(expected["source_sha"])
    if workflow != expected["workflow"]:
        raise ValueError("Approved workflow differs from signer policy")
    # Both certificate digests describe the workflow run. The separately
    # checked-out application is bound by the manifest in the signed ZIP.
    results = json.loads(output(
        "gh", "attestation", "verify", str(archive), "--repo", repo,
        "--signer-workflow", f"{repo}/{workflow}", "--signer-digest", sha,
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


def unpack(archive, expected, destination, require_dependencies=False):
    with zipfile.ZipFile(archive) as payload:
        entries = (*BINARIES, "manifest.json")
        zip_inventory(payload, (*entries, DEPENDENCIES) if require_dependencies else entries)
        manifest = json.loads(payload.read("manifest.json"))
        hashes = manifest.pop("binaries")
        inventory = manifest.pop("dependency_inventory_sha256") if require_dependencies else None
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
                check_digest(path, hashes[name])
            if require_dependencies:
                dependencies = staged / DEPENDENCIES
                with payload.open(DEPENDENCIES) as src, dependencies.open("xb") as dst:
                    shutil.copyfileobj(src, dst)
                check_digest(dependencies, inventory)
                check_dependencies(dependencies)
            if destination.exists():
                raise FileExistsError(destination)
            staged.rename(destination)
    return hashes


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
        hashes = unpack(archive, expected, destination, require_dependencies=os.getenv("EXPECTED_PAYLOAD_ID") is not None)
    with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as env:
        print(f"SLINT_ARTIFACT_ID={artifact['id']}", f"SLINT_ARCHIVE_SHA256={checksum}", sep="\n", file=env)
        print(f"SLINT_BINARY_SHA256={json.dumps(hashes)}", file=env)
    print(f"Verified artifact {artifact['id']} from Slint run {expected['run_id']} attempt {expected['run_attempt']}")


if __name__ == "__main__":
    command, *args = sys.argv[1:]
    {"build": build, "stage": stage, "fetch": fetch, "check-dependencies": check_dependencies}[command](*map(Path, args))
