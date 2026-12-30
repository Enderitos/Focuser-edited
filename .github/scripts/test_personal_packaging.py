import copy
import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import personal_packaging as policy
import slint_payload


class PersonalPackagingTests(unittest.TestCase):
    def setUp(self):
        self.source = "a" * 40
        self.workflow = "b" * 40
        self.lock = "c" * 64
        self.approved = dict(source_sha=self.source, workflow_sha=self.workflow, source_tree="c" * 40,
                             run=42, attempt=1, artifact=43, result="passed",
                             archive_sha256="d" * 64,
                             executable_sha256=hashlib.sha256(b"strict executable").hexdigest())
        self.run = dict(id=42, run_attempt=1, head_sha=self.workflow, head_branch=policy.STRICT_BRANCH,
                        path=policy.STRICT_WORKFLOW, event="push", status="completed", conclusion="success",
                        repository={"full_name": policy.REPO}, head_repository={"full_name": policy.REPO})
        self.strict_jobs = [dict(name=name, status="completed", conclusion="success",
                                 run_attempt=1, head_sha=self.workflow) for name in ("build", "provenance")]

    def test_only_explicit_approval_for_requested_commit_is_accepted(self):
        self.assertEqual(policy.approval(json.dumps(self.approved), self.source), self.approved)
        for record in ({}, {**self.approved, "source_sha": self.workflow},
                       {**self.approved, "result": "pending"}, {**self.approved, "attempt": True},
                       {**self.approved, "archive_sha256": "bad"}):
            with self.subTest(record=record), self.assertRaises(ValueError):
                policy.approval(json.dumps(record), self.source)

    def test_verified_strict_approval_passes_the_full_gate_with_mocked_github(self):
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory, "fixture.zip")
            result = Path(directory, "evidence.json")
            exe = "focuser-slint-test.exe"
            manifest = dict(repository=policy.REPO, source_sha=self.source, workflow_sha=self.workflow,
                            cargo_lock_sha256=self.lock, run_id="42", run_attempt="1",
                            workflow_ref=f"{policy.REPO}/{policy.STRICT_WORKFLOW}@refs/heads/{policy.STRICT_BRANCH}",
                            executable={"name": exe, "sha256": self.approved["executable_sha256"]})
            with zipfile.ZipFile(archive, "w") as bundle:
                bundle.writestr(exe, b"strict executable")
                bundle.writestr("manifest.json", json.dumps(manifest).encode("utf-8-sig"))
            archive_hash = slint_payload.digest(archive)
            self.approved["archive_sha256"] = archive_hash
            artifact = dict(id=43, name=policy.strict_name(self.approved), expired=False,
                            digest=f"sha256:{archive_hash}")
            invocation = f"https://github.com/{policy.REPO}/actions/runs/42/attempts/1"
            statement = dict(signature={"certificate": {"runInvocationURI": invocation}},
                             statement={"subject": [{"name": artifact["name"] + "-43.zip",
                                                     "digest": {"sha256": archive_hash}}]})

            def command(*args):
                if args[:2] == ("git", "rev-parse"):
                    return self.source if args[-1] == "HEAD" else self.approved["source_tree"]
                self.assertIn("--deny-self-hosted-runners", args)
                self.assertEqual(args[args.index("--signer-workflow") + 1],
                                 f"{policy.REPO}/{policy.STRICT_WORKFLOW}")
                self.assertEqual(args[args.index("--signer-digest") + 1], self.workflow)
                self.assertEqual(args[args.index("--source-ref") + 1], f"refs/heads/{policy.STRICT_BRANCH}")
                self.assertEqual(args[args.index("--source-digest") + 1], self.workflow)
                return json.dumps([{"verificationResult": statement}])

            env = dict(GITHUB_REPOSITORY=policy.REPO, GITHUB_REF=policy.PACKAGING_REF,
                       GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_SHA=self.workflow,
                       GITHUB_WORKFLOW_SHA=self.workflow, SOURCE_SHA=self.source,
                       PERSONAL_STRICT_APPROVAL=json.dumps(self.approved))
            original_digest = policy.digest
            with (patch.dict(os.environ, env),
                  patch.object(policy, "api", side_effect=[self.run, {"jobs": self.strict_jobs},
                                                            {"total_count": 1, "artifacts": [artifact]}]),
                  patch.object(policy, "output", side_effect=command),
                  patch.object(policy, "approved_lock_hashes", return_value={self.lock}),
                  patch.object(policy.subprocess, "run",
                               side_effect=lambda _args, stdout, **_: stdout.write(archive.read_bytes())),
                  patch.object(policy, "digest", side_effect=lambda path:
                               self.lock if path.name == "Cargo.lock" else original_digest(path))):
                policy.verify_strict(result)
            verified = json.loads(result.read_text())
            self.assertIn("Supplementary WMI collection failed", verified.pop("historical_stage8"))
            self.assertEqual(verified, self.approved)
            with self.assertRaisesRegex(ValueError, "manifest field source_sha mismatch"):
                policy.verify_archive({**self.approved, "source_sha": self.workflow}, archive, {self.lock})
            with self.assertRaisesRegex(ValueError, "manifest field cargo_lock_sha256 mismatch"):
                policy.verify_archive(self.approved, archive, {"0" * 64})

    def test_real_manifest_schema_with_lf_and_crlf_and_tampering(self):
        manifest = json.loads((Path(__file__).parent / "fixtures" /
                               "strict-runtime-manifest.json").read_text(encoding="utf-8-sig"))
        record = dict(source_sha=manifest["source_sha"], workflow_sha=manifest["workflow_sha"],
                      run=int(manifest["run_id"]), attempt=int(manifest["run_attempt"]),
                      executable_sha256=hashlib.sha256(b"strict executable").hexdigest())
        # The fixture preserves the actual manifest schema and CRLF hash.
        self.assertEqual(manifest["cargo_lock_sha256"],
                         "b38c5eef0b096828b5a825e5f506720f296648fd371b32b1b988178e26d71213")
        manifest["executable"]["sha256"] = record["executable_sha256"]
        blob = b"version = 4\n\n[[package]]\nname = \"example\"\n"
        lf = hashlib.sha256(blob).hexdigest()
        crlf = hashlib.sha256(blob.replace(b"\n", b"\r\n")).hexdigest()
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory, "strict.zip")
            for lock in (lf, crlf, "0" * 64):
                manifest["cargo_lock_sha256"] = lock
                with zipfile.ZipFile(archive, "w") as bundle:
                    bundle.writestr("focuser-slint-test.exe", b"strict executable")
                    bundle.writestr("manifest.json", json.dumps(manifest).encode("utf-8-sig"))
                record["archive_sha256"] = slint_payload.digest(archive)
                if lock == "0" * 64:
                    with self.assertRaisesRegex(ValueError, "cargo_lock_sha256 mismatch"):
                        policy.verify_archive(record, archive, {lf, crlf})
                else:
                    policy.verify_archive(record, archive, {lf, crlf})
        for checkout, valid in ((blob, True), (blob.replace(b"\n", b"\r\n"), True),
                                (blob + b"tampered", False)):
            with (patch.object(policy.subprocess, "check_output", return_value=blob),
                  patch.object(policy, "digest", return_value=hashlib.sha256(checkout).hexdigest())):
                if valid:
                    self.assertEqual(policy.approved_lock_hashes(), {lf, crlf})
                else:
                    with self.assertRaisesRegex(ValueError, "Checked-out"):
                        policy.approved_lock_hashes()

    def test_bad_workflow_identity_failed_jobs_and_expired_artifacts_are_rejected(self):
        for change in ({"head_sha": self.source}, {"path": ".github/workflows/untrusted.yml"},
                       {"head_repository": {"full_name": "fork/test"}}, {"status": "in_progress"}):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "workflow"):
                policy.verify_run(self.approved, {**self.run, **change}, self.strict_jobs)
        with self.assertRaisesRegex(ValueError, "provenance"):
            policy.verify_run(self.approved, self.run, self.strict_jobs[:1])
        artifact = dict(id=43, name=policy.strict_name(self.approved), expired=False,
                        digest="sha256:" + self.approved["archive_sha256"])
        for change in ({"id": 44}, {"expired": True}, {"digest": "sha256:" + "e" * 64}):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "artifact"):
                policy.verify_artifact(self.approved, {**artifact, **change})
        with self.assertRaisesRegex(ValueError, "attestation"):
            policy.verify_statement(self.approved, [])

    def test_handoff_requires_matching_successful_producers_and_all_mandatory_steps(self):
        identity = dict(source_sha=self.source, workflow_sha=self.workflow, run="99", attempt="2")
        native = {**identity, "uninstall_source_sha": self.source, "uninstall_attempt": "2"}
        payload = {**identity, "artifact_id": "200", "digest": "d" * 64}
        policy.verify_handoff(self.source, self.workflow, "99", "2", native, payload)
        for changed in ({"artifact_id": "0"}, {"digest": "invalid"}, {"workflow_sha": self.source},
                        {"source_sha": self.workflow}, {"attempt": "1"}, {"run": "98"}):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                policy.verify_handoff(self.source, self.workflow, "99", "2", native, {**payload, **changed})
        with self.assertRaises(ValueError):
            policy.verify_handoff(self.source, self.workflow, "99", "2", {}, payload)
        jobs = [dict(name=name, status="completed", conclusion="success", head_sha=self.workflow,
                     run_attempt=2, steps=[dict(name=step, status="completed", conclusion="success")
                                           for step in steps])
                for name, steps in policy.PRODUCER_STEPS.items()]
        policy.verify_jobs(jobs, self.workflow, "2", policy.PRODUCER_STEPS)
        for mutation in ("failed", "skipped", "absent", "old_attempt"):
            altered = copy.deepcopy(jobs)
            if mutation == "failed":
                altered[0]["conclusion"] = "failure"
            elif mutation == "skipped":
                altered[0]["steps"][0]["conclusion"] = "skipped"
            elif mutation == "absent":
                altered.pop()
            else:
                altered[0]["run_attempt"] = 1
            with self.subTest(mutation=mutation), self.assertRaises(ValueError):
                policy.verify_jobs(altered, self.workflow, "2", policy.PRODUCER_STEPS)

    def test_handoff_does_not_enable_packaging_if_mandatory_validation_was_skipped(self):
        identity = dict(source_sha=self.source, workflow_sha=self.workflow, run="99", attempt="2")
        native = {**identity, "uninstall_source_sha": self.source, "uninstall_attempt": "2"}
        payload = {**identity, "artifact_id": "200", "digest": "d" * 64}
        jobs = [dict(name=name, status="completed", conclusion="success", head_sha=self.workflow,
                     run_attempt=2, steps=[dict(name=step, status="completed", conclusion="success")
                                           for step in steps])
                for name, steps in policy.PRODUCER_STEPS.items()]
        with tempfile.TemporaryDirectory() as tmp:
            outputs = Path(tmp, "env")
            env = dict(SOURCE_SHA=self.source, GITHUB_WORKFLOW_SHA=self.workflow,
                       GITHUB_RUN_ID="99", GITHUB_RUN_ATTEMPT="2", GITHUB_ENV=str(outputs),
                       NATIVE_EVIDENCE=json.dumps(native), PAYLOAD_EVIDENCE=json.dumps(payload))
            with patch.dict(os.environ, env), patch.object(policy, "api", return_value={"jobs": jobs}):
                jobs[-1]["steps"][-1]["conclusion"] = "skipped"
                with self.assertRaisesRegex(ValueError, "mandatory steps"):
                    policy.handoff()
                self.assertFalse(outputs.exists())
                jobs[-1]["steps"][-1]["conclusion"] = "success"
                policy.handoff()
            self.assertIn("STRICT_PERSONAL_INVENTORY=true", outputs.read_text())
            self.assertIn("EXPECTED_PAYLOAD_ID=200", outputs.read_text())

    def test_attested_inventory_must_match_bytes_and_dependency_policy(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            archive = root / "payload.zip"
            content = b"focuser-ui v1.0.0\ni-slint-renderer-software v1.19.1\n"
            hashes = {name: hashlib.sha256(name.encode()).hexdigest() for name in slint_payload.BINARIES}
            expected = {"source_sha": self.source}
            for case in ("valid", "changed", "forbidden"):
                with self.subTest(case=case):
                    inventory = content + b"wgpu v1.0.0\n" if case == "forbidden" else content
                    manifest = {**expected, "binaries": hashes,
                                "dependency_inventory_sha256": hashlib.sha256(inventory).hexdigest()}
                    with zipfile.ZipFile(archive, "w") as bundle:
                        for name in hashes:
                            bundle.writestr(name, name)
                        bundle.writestr("manifest.json", json.dumps(manifest))
                        bundle.writestr(slint_payload.DEPENDENCIES,
                                        inventory + b"changed" if case == "changed" else inventory)
                    destination = root / case
                    if case == "valid":
                        self.assertEqual(slint_payload.unpack(archive, expected, destination, True), hashes)
                    else:
                        with self.assertRaises(ValueError):
                            slint_payload.unpack(archive, expected, destination, True)
                        self.assertFalse(destination.exists())
