"""Exercise production payload selection, provenance policy and extraction offline."""
import hashlib
import json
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
        self.archive = Path(temp.name, "payload.zip")
        self.dest = Path(temp.name, "verified")
        self.expected = dict(repository="owner/repo", workflow=payload.WORKFLOW,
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
        for field, wrong in (("source_sha", "b" * 40), ("workflow", "tray.yml"),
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


if __name__ == "__main__":
    unittest.main()
