"""Exercise production payload selection, provenance policy and extraction offline."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import slint_payload as payload


class PayloadTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        environment = patch.dict(os.environ)
        environment.start()
        self.addCleanup(environment.stop)
        for key in ("PAYLOAD_WORKFLOW", "PAYLOAD_WORKFLOW_SHA"):
            os.environ.pop(key, None)
        self.archive = Path(temp.name, "payload.zip")
        self.dest = Path(temp.name, "verified")
        self.expected = dict(repository="owner/repo", workflow=payload.DEFAULT_WORKFLOW,
                             source_sha="a" * 40, source_ref="refs/heads/test",
                             run_id="100", run_attempt="2")
        self.contents = {name: name.encode() for name in payload.BINARIES}
        self.hashes = {name: hashlib.sha256(data).hexdigest() for name, data in self.contents.items()}

    def write_archive(self, **changes):
        manifest = {**self.expected, "binaries": self.hashes, **changes}
        with zipfile.ZipFile(self.archive, "w") as archive:
            archive.writestr("manifest.json", json.dumps(manifest))
            for name, data in self.contents.items():
                archive.writestr(name, data)

    def test_valid_payload(self):
        self.write_archive()
        payload.unpack(self.archive, self.expected, self.dest)
        self.assertEqual({p.name: p.read_bytes() for p in self.dest.iterdir()}, self.contents)

    def test_manifest_must_match_validated_source_and_run(self):
        for field, wrong in (("source_sha", "b" * 40), ("source_tree", "wrong tree"), ("workflow", "tray.yml"),
                             ("run_id", "99"), ("run_attempt", "1")):
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "manifest"):
                self.write_archive(**{field: wrong})
                payload.unpack(self.archive, self.expected, self.dest)
            self.assertFalse(self.dest.exists())

    def test_corrupt_binary(self):
        self.contents["focuser-cli.exe"] += b"corruption"
        self.write_archive()
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch for focuser-cli.exe"):
            payload.unpack(self.archive, self.expected, self.dest)
        self.assertFalse(self.dest.exists())

    def test_missing_payload(self):
        with patch.object(payload, "output", return_value='{"total_count": 0, "artifacts": []}'), \
                self.assertRaisesRegex(ValueError, "exactly one"):
            payload.resolve_artifact(self.expected)

    def test_invalid_attestation(self):
        with patch.object(payload, "output", side_effect=subprocess.CalledProcessError(1, "gh")), \
                self.assertRaises(subprocess.CalledProcessError):
            payload.verify_attestation(self.archive, self.expected, 7)

    def test_verified_certificate_attempt_and_subject_id(self):
        self.write_archive()
        invocation = "https://github.com/owner/repo/actions/runs/100/attempts/"
        for attempt, signed_id in (("2", 7), ("1", 7), ("2", 8)):
            result = {"verificationResult": {
                "signature": {"certificate": {"runInvocationURI": invocation + attempt}},
                "statement": {"subject": [{"name": f"focuser-slint-v1-100-2-{signed_id}.zip",
                                           "digest": {"sha256": payload.digest(self.archive)}}]},
            }}
            with self.subTest(attempt=attempt, signed_id=signed_id), \
                    patch.object(payload, "output", return_value=json.dumps([result])) as gh:
                if attempt == "2" and signed_id == 7:
                    payload.verify_attestation(self.archive, self.expected, 7)
                else:
                    with self.assertRaisesRegex(ValueError, "No verified attestation"):
                        payload.verify_attestation(self.archive, self.expected, 7)
                args = gh.call_args.args
                self.assertEqual(args[args.index("--signer-workflow") + 1],
                                 "owner/repo/.github/workflows/windows-slint-preview.yml")
                for flag in ("--signer-digest", "--source-digest"):
                    self.assertEqual(args[args.index(flag) + 1], self.expected["source_sha"])

    def test_split_workflow_pins_and_signed_artifact(self):
        workflow = ".github/workflows/windows-stage-6d-payload.yml"
        signer = "b" * 40
        self.expected["workflow"] = workflow
        self.write_archive()
        checksum = payload.digest(self.archive)
        cert = {"runInvocationURI": "https://github.com/owner/repo/actions/runs/100/attempts/2"}
        subject = {"name": "focuser-slint-v1-100-2-7.zip", "digest": {"sha256": checksum}}

        # Model gh's trust boundary independently of the caller's arguments.
        def verify(*args):
            pins = {"--repo": "owner/repo", "--signer-workflow": f"owner/repo/{workflow}",
                    "--signer-digest": signer, "--source-ref": "refs/heads/test",
                    "--source-digest": signer, "--predicate-type": "https://slsa.dev/provenance/v1"}
            if ("--deny-self-hosted-runners" not in args
                    or any(args[args.index(key) + 1] != value for key, value in pins.items())):
                raise subprocess.CalledProcessError(1, "gh")
            return json.dumps([{"verificationResult": {"signature": {"certificate": cert},
                               "statement": {"subject": [subject]}}}])

        with patch.dict(os.environ, PAYLOAD_WORKFLOW=workflow, PAYLOAD_WORKFLOW_SHA=signer), \
                patch.object(payload, "output", side_effect=verify):
            payload.verify_attestation(self.archive, self.expected, 7)
            payload.unpack(self.archive, self.expected, self.dest)
            with self.subTest("application revision used as the signer"), \
                    patch.dict(os.environ, PAYLOAD_WORKFLOW_SHA=self.expected["source_sha"]), \
                    self.assertRaises(subprocess.CalledProcessError):
                payload.verify_attestation(self.archive, self.expected, 7)
            with self.subTest("incorrect workflow"), \
                    patch.dict(os.environ, PAYLOAD_WORKFLOW=payload.DEFAULT_WORKFLOW), \
                    self.assertRaisesRegex(ValueError, "signer policy"):
                payload.verify_attestation(self.archive, self.expected, 7)
            with self.subTest("incorrect source ref"), self.assertRaises(subprocess.CalledProcessError):
                payload.verify_attestation(self.archive, {**self.expected, "source_ref": "refs/heads/other"}, 7)
            with self.subTest("incorrect application revision"), self.assertRaisesRegex(ValueError, "manifest"):
                payload.unpack(self.archive, {**self.expected, "source_sha": signer}, self.dest)
            with self.subTest("incorrect signed digest"), self.assertRaisesRegex(ValueError, "No verified attestation"):
                subject["digest"]["sha256"] = "0" * 64
                payload.verify_attestation(self.archive, self.expected, 7)

    def test_split_pins_fail_closed(self):
        for settings in ({"PAYLOAD_WORKFLOW_SHA": "b" * 40},
                         {"PAYLOAD_WORKFLOW": ".github/workflows/windows-stage-6d-payload.yml"},
                         {"PAYLOAD_WORKFLOW": "", "PAYLOAD_WORKFLOW_SHA": ""}):
            with self.subTest(settings=settings), patch.dict(os.environ, settings), \
                    patch.object(payload, "output") as gh, self.assertRaisesRegex(ValueError, "workflow pins"):
                payload.verify_attestation(self.archive, self.expected, 7)
            gh.assert_not_called()

    def test_downloaded_artifact_digest_must_match_before_attestation(self):
        with patch.object(payload, "context", return_value=self.expected), \
                patch.object(payload, "resolve_artifact", return_value={"id": 7, "digest": "sha256:" + "0" * 64}), \
                patch.object(payload.subprocess, "run"), patch.object(payload, "verify_attestation") as attest, \
                self.assertRaisesRegex(ValueError, "immutable artifact digest"):
            payload.fetch(self.dest)
        attest.assert_not_called()
        self.assertFalse(self.dest.exists())


if __name__ == "__main__":
    unittest.main()
