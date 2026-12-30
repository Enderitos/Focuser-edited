"""Exercise the packaging gates with inert data."""
import hashlib
from pathlib import Path
import stat
import tempfile
import unittest
from unittest.mock import patch
import warnings
import zipfile

import package_inventory as package
from slint_payload import check_inventory, zip_inventory


class InventoryTests(unittest.TestCase):
    def test_tray_image_requires_x64_pe_and_both_labels(self):
        header = bytearray(64)
        header[:2] = b"MZ"
        header[0x3c:0x40] = (64).to_bytes(4, "little")
        header += b"PE\0\0\x64\x86"
        with tempfile.TemporaryDirectory() as tmp:
            image = Path(tmp, "focuser-ui.exe")
            for encoding in ("utf-8", "utf-16-le"):
                labels = "Open Focuser\0Quit".encode(encoding)
                with self.subTest(encoding=encoding):
                    image.write_bytes(header + b"x" + labels)
                    package.verify_tray_image(image)
            for missing in ("Open Focuser", "Quit"):
                with self.subTest(missing=missing):
                    present = "Quit" if missing == "Open Focuser" else "Open Focuser"
                    image.write_bytes(header + present.encode("utf-8"))
                    with self.assertRaisesRegex(ValueError, f"Missing tray label {missing}"):
                        package.verify_tray_image(image)
            image.write_bytes(header[:-2] + b"\x4c\x01" + labels)
            with self.assertRaisesRegex(ValueError, "not a Windows x64 PE"):
                package.verify_tray_image(image)

    def test_bad_paths(self):
        for name in ("/x", "C:/x", "../x", "x/../y", "x//y", "x/./y", "x:y",
                     "x\\y", "x\x00.ext", "NUL.txt", "x.", "x "):
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "Unsafe"):
                check_inventory([name], ["x"])

    def test_nsis_listing(self):
        expected = (package.HELPER, package.UNINSTALLER)
        listing = "Path = " + expected[0].replace("/", "\\") + "\nSize = \n\n"
        listing += "Path = " + expected[1] + "\nAttributes = "
        # 7-Zip's final line is usually the Offset record.
        listing += "\nOffset = 123\n"
        package.nsis_inventory(listing, expected)
        for suffix, error in (("Path = " + expected[0], "Duplicate"),
                              ("Path = " + expected[1].upper(), "Duplicate"),
                              ("Path = ../extra.exe", "Unsafe"),
                              ("Path = extra.exe", "Unexpected")):
            with self.subTest(suffix=suffix), self.assertRaisesRegex(ValueError, error):
                package.nsis_inventory(listing + "\n" + suffix, expected)
        with self.assertRaisesRegex(ValueError, "Missing"):
            package.nsis_inventory("Path = " + expected[0], expected)

    def test_nsis_rejection_precedes_extraction(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(package.subprocess, "check_output", return_value="Path = ../x"), \
                patch.object(package.subprocess, "run") as extract:
            root = Path(tmp, "extract")
            with self.assertRaisesRegex(ValueError, "Unsafe"):
                package.inspect_nsis(Path("7z"), Path("setup.exe"), root, {package.HELPER: "0" * 64})
            extract.assert_not_called()
            self.assertFalse(root.exists())

    def test_nsis_rejects_changed_executable(self):
        def extract(*args, **kwargs):
            (root / "fixture.exe").write_bytes(b"changed")

        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(package.subprocess, "check_output", return_value="Path = fixture.exe"), \
                patch.object(package.subprocess, "run", side_effect=extract):
            root = Path(tmp, "extract")
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                package.inspect_nsis(Path("7z"), Path("setup.exe"), root,
                                     {"fixture.exe": hashlib.sha256(b"expected").hexdigest()})

    def test_zip_rejects_duplicate_and_link(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp, "test.zip")
            with zipfile.ZipFile(archive, "w") as output, warnings.catch_warnings():
                warnings.simplefilter("ignore", UserWarning)
                output.writestr("file", b"1")
                output.writestr("file", b"2")
            with zipfile.ZipFile(archive) as source, self.assertRaisesRegex(ValueError, "Duplicate"):
                zip_inventory(source, ("file",))
            with zipfile.ZipFile(archive, "w") as output:
                link = zipfile.ZipInfo("file")
                link.create_system = 3
                link.external_attr = (stat.S_IFLNK | 0o777) << 16
                output.writestr(link, "target")
            with zipfile.ZipFile(archive) as source, self.assertRaisesRegex(ValueError, "entry type"):
                zip_inventory(source, ("file",))

    def test_published_package_matches_verified_stage(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp, "test.zip")
            stage = Path(tmp, "stage")
            stage.mkdir()
            with zipfile.ZipFile(archive, "w") as output:
                for name in package.PACKAGE:
                    (stage / name).write_bytes(name.encode())
                    output.write(stage / name, name)
            package.verify_package(archive, stage)
            (stage / package.INSTALLER).write_bytes(b"unexpected")
            with self.assertRaisesRegex(ValueError, "differs from verified stage"):
                package.verify_package(archive, stage)
            (stage / package.INSTALLER).unlink()
            with self.assertRaisesRegex(ValueError, "Missing"):
                package.verify_package(archive, stage)
            (stage / "extra").mkdir()
            with self.assertRaisesRegex(ValueError, "Unexpected filesystem entry"):
                package.verify_package(archive, stage)


if __name__ == "__main__":
    unittest.main()
