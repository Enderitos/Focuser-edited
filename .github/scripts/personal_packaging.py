"""Verify personal approval against GitHub's immutable strict runtime evidence."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import zipfile

from slint_payload import check_digest, digest, output, zip_inventory

REPO = "Enderitos/Focuser-edited"
PACKAGING_REF = "refs/heads/codex/focuser-1.0-packaging"
SOURCE_BRANCH = "codex/focuser-1.0-corrective"
STRICT_BRANCH = "codex/focuser-1.0-strict-runtime"
STRICT_WORKFLOW = ".github/workflows/windows-slint-strict-runtime.yml"
PREDICATE = "https://slsa.dev/provenance/v1"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def hex_string(value, length):
    return isinstance(value, str) and re.fullmatch(rf"[0-9a-f]{{{length}}}", value)


def approval(raw, source):
    require(hex_string(source, 40), "Use a full lowercase application commit SHA")
    record = json.loads(raw or "{}")
    require(isinstance(record, dict) and record.get("source_sha") == source
            and record.get("result") == "passed", "Missing personal strict-runtime pass for this source")
    for field, length in (("workflow_sha", 40), ("source_tree", 40),
                          ("archive_sha256", 64), ("executable_sha256", 64)):
        require(hex_string(record.get(field), length), f"Invalid approval {field}")
    for field in ("run", "attempt", "artifact"):
        require(type(record.get(field)) is int and record[field] > 0, f"Invalid approval {field}")
    return record


def api(path):
    return json.loads(output("gh", "api", f"repos/{REPO}/{path}"))


def verify_run(record, run, jobs):
    require(run.get("id") == record["run"] and run.get("run_attempt") == record["attempt"]
            and run.get("head_sha") == record["workflow_sha"]
            and run.get("head_branch") == STRICT_BRANCH and run.get("path") == STRICT_WORKFLOW
            and run.get("event") in ("push", "workflow_dispatch")
            and run.get("repository", {}).get("full_name") == REPO
            and run.get("head_repository", {}).get("full_name") == REPO
            and run.get("status") == "completed" and run.get("conclusion") == "success",
            "Strict runtime workflow identity or status mismatch")
    for name in ("build", "provenance"):
        matches = [job for job in jobs if job.get("name") == name]
        require(len(matches) == 1 and matches[0].get("status") == "completed"
                and matches[0].get("conclusion") == "success"
                and matches[0].get("head_sha") == record["workflow_sha"]
                and matches[0].get("run_attempt") == record["attempt"],
                f"Missing successful strict runtime {name} job for approved attempt")


def strict_name(record):
    return f"focuser-slint-strict-{record['run']}-{record['attempt']}"


def verify_artifact(record, artifact):
    require(artifact.get("id") == record["artifact"] and artifact.get("name") == strict_name(record)
            and artifact.get("expired") is False
            and artifact.get("digest") == "sha256:" + record["archive_sha256"],
            "Invalid, expired or mismatched strict runtime artifact")


def verify_statement(record, results):
    invocation = f"https://github.com/{REPO}/actions/runs/{record['run']}/attempts/{record['attempt']}"
    subject = {"name": f"{strict_name(record)}-{record['artifact']}.zip",
               "digest": {"sha256": record["archive_sha256"]}}
    require(any(result["verificationResult"]["signature"]["certificate"].get("runInvocationURI") == invocation
                and subject in result["verificationResult"]["statement"]["subject"]
                for result in results), "Strict attestation does not bind the approved artifact and attempt")


def approved_lock_hashes():
    # Git supplies the exact blob from the already verified source commit.
    # Accept only its original bytes or Git's Windows CRLF checkout.
    blob = subprocess.check_output(["git", "show", "HEAD:Cargo.lock"])
    if b"\r" in blob:
        raise ValueError("Approved Cargo.lock blob contains unexpected CR bytes")
    hashes = {hashlib.sha256(blob).hexdigest(),
              hashlib.sha256(blob.replace(b"\n", b"\r\n")).hexdigest()}
    require(digest(Path("Cargo.lock")) in hashes,
            "Checked-out Cargo.lock differs from the approved Git blob")
    return hashes


def verify_archive(record, archive, lock_hashes):
    check_digest(archive, record["archive_sha256"])
    exe = "focuser-slint-test.exe"
    with zipfile.ZipFile(archive) as bundle:
        zip_inventory(bundle, (exe, "manifest.json"))
        manifest = json.loads(bundle.read("manifest.json").decode("utf-8-sig"))
        expected = {"repository": REPO, "source_sha": record["source_sha"],
                    "workflow_sha": record["workflow_sha"], "run_id": str(record["run"]),
                    "run_attempt": str(record["attempt"]),
                    "workflow_ref": f"{REPO}/{STRICT_WORKFLOW}@refs/heads/{STRICT_BRANCH}"}
        actual_lock = manifest.get("cargo_lock_sha256")
        require(actual_lock in lock_hashes,
                f"Strict runtime manifest field cargo_lock_sha256 mismatch: "
                f"expected one of {sorted(lock_hashes)!r}, got {actual_lock!r}")
        expected["executable"] = {"name": exe, "sha256": record["executable_sha256"]}
        for key, value in expected.items():
            actual = manifest.get(key)
            require(actual == value,
                    f"Strict runtime manifest field {key} mismatch: expected {value!r}, got {actual!r}")
        with bundle.open(exe) as stream:
            require(hashlib.file_digest(stream, "sha256").hexdigest() == record["executable_sha256"],
                    "Strict runtime executable digest mismatch")


def verify_strict(destination):
    env = os.environ
    require(env["GITHUB_REPOSITORY"] == REPO and env["GITHUB_REF"] == PACKAGING_REF
            and env["GITHUB_EVENT_NAME"] == "workflow_dispatch"
            and env["GITHUB_SHA"] == env["GITHUB_WORKFLOW_SHA"], "Untrusted packaging dispatch")
    record = approval(env.get("PERSONAL_STRICT_APPROVAL"), env["SOURCE_SHA"])
    require(output("git", "rev-parse", "HEAD") == record["source_sha"]
            and output("git", "rev-parse", "HEAD^{tree}") == record["source_tree"],
            "Checkout differs from the approved application source and tree")
    run_path = f"actions/runs/{record['run']}"
    verify_run(record, api(run_path),
               api(f"{run_path}/attempts/{record['attempt']}/jobs?per_page=100")["jobs"])
    listing = api(f"{run_path}/artifacts?name={strict_name(record)}&per_page=2")
    require(listing["total_count"] == 1 and len(listing["artifacts"]) == 1,
            "Expected one strict runtime artifact for the approved attempt")
    verify_artifact(record, listing["artifacts"][0])
    with tempfile.TemporaryDirectory() as tmp:
        archive = Path(tmp, "strict.zip")
        with archive.open("xb") as stream:
            subprocess.run(["gh", "api", f"repos/{REPO}/actions/artifacts/{record['artifact']}/zip"],
                           stdout=stream, check=True)
        check_digest(archive, record["archive_sha256"])
        results = json.loads(output(
            "gh", "attestation", "verify", str(archive), "--repo", REPO,
            "--signer-workflow", f"{REPO}/{STRICT_WORKFLOW}", "--signer-digest", record["workflow_sha"],
            "--source-digest", record["workflow_sha"], "--source-ref", f"refs/heads/{STRICT_BRANCH}",
            "--deny-self-hosted-runners", "--predicate-type", PREDICATE, "--format", "json",
        ))
        verify_statement(record, results)
        verify_archive(record, archive, approved_lock_hashes())
    # Record only verified fields. Repository configuration may contain other notes.
    fields = ("source_sha", "source_tree", "workflow_sha", "run", "attempt", "artifact",
              "archive_sha256", "executable_sha256", "result")
    evidence = {key: record[key] for key in fields}
    evidence["historical_stage8"] = "Supplementary WMI collection failed in the historical Stage 8 validation."
    destination.write_text(json.dumps(evidence), encoding="utf-8")


def verify_handoff(source, workflow, run, attempt, native, payload):
    require(hex_string(source, 40) and hex_string(workflow, 40)
            and re.fullmatch(r"[1-9][0-9]*", run) and re.fullmatch(r"[1-9][0-9]*", attempt),
            "Invalid packaging run identity")
    expected = {"source_sha": source, "workflow_sha": workflow, "run": run, "attempt": attempt}
    require(all(native.get(key) == value and payload.get(key) == value
                for key, value in expected.items()) and native.get("uninstall_source_sha") == source
            and native.get("uninstall_attempt") == attempt,
            "Producer outputs differ from the current source, workflow, run or attempt")
    require(re.fullmatch(r"[1-9][0-9]*", payload.get("artifact_id", ""))
            and hex_string(payload.get("digest"), 64), "Invalid payload ID or digest")


PRODUCER_STEPS = {
    "native / compile": ("Verify Defender is active", "Inspect and compile the native desktop and messaging host",
                         "Test Windows startup task settings", "Test native NSIS upgrade safety",
                         "Run native Win32 regressions", "Test shared Mindful Unlock protection",
                         "Test classic Win32 browser synchronization", "Record validated native source and run"),
    "native / uninstall": ("Verify Defender is active", "Test native removal and account cleanup decisions",
                            "Test native NSIS journal replacement and Installed apps registration",
                            "Test safe application data deletion", "Test preservation of unrelated hosts entries",
                            "Record validated native source and run"),
    "payload / preview": ("Verify Defender is active", "Check native runtime dependencies",
                          "Build release Slint UI, native messaging host and CLI",
                          "Test the native preview and backend", "Test HTTP wire bytes and allocation limits",
                          "Test isolated Win32 tray dispatch", "Test the native messaging host",
                          "Test shared rules, policy and CLI", "Test startup settings, maintenance guards, and exit recovery",
                          "Test native NSIS upgrade safety", "Test installer shortcuts and completion",
                          "Check scheduled Slint runtime validation and report hosted shell limits",
                          "Test payload rejection paths", "Confirm Defender stayed active",
                          "Stage the release binaries and manifest", "Upload the validated Slint payload"),
    "payload / provenance": ("Attest immutable Slint payload", "Verify published payload through the installer download path"),
}


def verify_jobs(jobs, workflow, attempt, required):
    for name, steps in required.items():
        matches = [job for job in jobs if job.get("name") == name]
        require(len(matches) == 1, f"Missing or ambiguous producer job {name}")
        job = matches[0]
        require(job.get("status") == "completed" and job.get("conclusion") == "success"
                and job.get("head_sha") == workflow and job.get("run_attempt") == int(attempt),
                f"Producer job {name} failed or belongs to another attempt")
        passed = {step["name"] for step in job.get("steps", [])
                  if step["status"] == "completed" and step["conclusion"] == "success"}
        require(set(steps) <= passed, f"Missing successful mandatory steps in {name}")


def stage7e():
    source = os.environ["SOURCE_SHA"]
    require(hex_string(source, 40), "Invalid Stage 7E source")
    workflow = "windows-stage-7e.yml"
    path = f"actions/workflows/{workflow}/runs"
    runs = api(f"{path}?branch=codex%2Ffocuser-1.0-corrective&head_sha={source}&status=success&per_page=100")
    for run in runs["workflow_runs"]:
        if (run.get("head_sha") != source or run.get("head_branch") != SOURCE_BRANCH
                or run.get("path") != f".github/workflows/{workflow}"
                or run.get("repository", {}).get("full_name") != REPO
                or run.get("head_repository", {}).get("full_name") != REPO
                or run.get("event") not in ("push", "workflow_dispatch")
                or run.get("status") != "completed" or run.get("conclusion") != "success"):
            continue
        attempt = run["run_attempt"]
        jobs = api(f"actions/runs/{run['id']}/attempts/{attempt}/jobs?per_page=100")["jobs"]
        try:
            verify_jobs(jobs, source, attempt, {"slint": ("Verify Defender is active", "Test native Slint and backend")})
        except ValueError:
            continue
        print(f"Verified exact-source Slint CI run {run['id']} attempt {attempt}")
        return
    raise ValueError("Exact-source Stage 7E Slint CI evidence is missing")


def handoff():
    env = os.environ
    payload = json.loads(env["PAYLOAD_EVIDENCE"] or "{}")
    verify_handoff(env["SOURCE_SHA"], env["GITHUB_WORKFLOW_SHA"], env["GITHUB_RUN_ID"],
                   env["GITHUB_RUN_ATTEMPT"], json.loads(env["NATIVE_EVIDENCE"] or "{}"), payload)
    jobs = api(f"actions/runs/{env['GITHUB_RUN_ID']}/attempts/{env['GITHUB_RUN_ATTEMPT']}/jobs?per_page=100")["jobs"]
    verify_jobs(jobs, env["GITHUB_WORKFLOW_SHA"], env["GITHUB_RUN_ATTEMPT"], PRODUCER_STEPS)
    write_handoff(env["GITHUB_WORKFLOW_SHA"], env["GITHUB_RUN_ID"], env["GITHUB_RUN_ATTEMPT"], payload)


def stage6e_comparison():
    env = os.environ
    source = "a343481a72f64bb792a7403661484e5be77126f8"
    workflow = "e72245126e0b1fe081991389530f7642b8d8c8c1"
    run_id, attempt = "52691887769", "1"
    payload = {"artifact_id": "18218060007",
               "digest": "a320891a5735acf30ffaa7bd27525564020e4176a0462109207d2876bfb9dd1b"}
    require(env["SOURCE_SHA"] == source and env["GITHUB_RUN_ATTEMPT"] == "1",
            "Comparison requires the reviewed source and a fresh dispatch")
    run = api(f"actions/runs/{run_id}")
    require(run.get("id") == int(run_id) and run.get("run_attempt") == int(attempt)
            and run.get("head_sha") == workflow and run.get("head_branch") == "codex/focuser-1.0-packaging"
            and run.get("path") == ".github/workflows/windows-test-build.yml"
            and run.get("event") == "workflow_dispatch"
            and run.get("repository", {}).get("full_name") == REPO
            and run.get("head_repository", {}).get("full_name") == REPO
            and run.get("status") == "completed" and run.get("conclusion") == "success",
            "Comparison producer run identity or status mismatch")
    jobs = api(f"actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100")["jobs"]
    verify_jobs(jobs, workflow, attempt, PRODUCER_STEPS)
    write_handoff(workflow, run_id, attempt, payload)


def write_handoff(workflow, run, attempt, payload):
    with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as stream:
        print("STRICT_PERSONAL_INVENTORY=true",
              "SOURCE_BRANCH=codex/focuser-1.0-packaging",
              "PAYLOAD_WORKFLOW=.github/workflows/windows-stage-6d-payload.yml",
              f"PAYLOAD_WORKFLOW_SHA={workflow}",
              f"PREVIEW_CI={run}", f"PREVIEW_ATTEMPT={attempt}",
              f"ORDINARY_CI={run}", f"UNINSTALL_CI={run}",
              f"EXPECTED_PAYLOAD_ID={payload['artifact_id']}", f"EXPECTED_PAYLOAD_SHA256={payload['digest']}",
              sep="\n", file=stream)


if __name__ == "__main__":
    if sys.argv[1] == "strict":
        verify_strict(Path(sys.argv[2]))
    elif sys.argv[1] == "stage7e":
        stage7e()
    elif sys.argv[1] == "stage6e-comparison":
        stage6e_comparison()
    elif sys.argv[1] == "handoff":
        handoff()
    else:
        raise ValueError("Unknown packaging verification command")
