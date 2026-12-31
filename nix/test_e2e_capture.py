"""Behavioral proof for the driver's complete host-backed capture transport."""

import hashlib
import io
import os
from pathlib import Path
import tarfile
import tempfile
import unittest

from e2e_capture import archive_capture, verify_capture_archive


class CaptureTransportTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.backing = self.root / "vm-state-machine" / "xchg"
        self.backing.mkdir(parents=True)
        self.payload = b"abc"
        (self.backing / "otel-traces.jsonl").write_bytes(self.payload)
        # SHA256('abc') is an independent known vector, not the archiver's output.
        self.hashes = {
            "capture/otel-traces.jsonl":
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        }
        self.sizes = {"capture/otel-traces.jsonl": 3}
        self.output = self.root / "capture-test.tar.gz"

    def archive(self):
        archive_capture(self.backing, self.output)
        return verify_capture_archive(self.output, self.hashes, self.sizes)

    def test_complete_payload_is_archived_privately(self):
        nested = self.backing / "nested"
        nested.mkdir()
        (nested / "extra.jsonl").write_bytes(b"complete additional stream")
        self.hashes["capture/nested/extra.jsonl"] = hashlib.sha256(
            b"complete additional stream"
        ).hexdigest()
        self.sizes["capture/nested/extra.jsonl"] = 26
        actual_hashes, actual_sizes = self.archive()
        self.assertEqual(actual_hashes, self.hashes)
        self.assertEqual(actual_sizes, self.sizes)
        # The host must read the published archive even when a failed Nix output
        # is recovered outside the builder identity; members remain private.
        self.assertEqual(self.output.stat().st_mode & 0o777, 0o644)
        with tarfile.open(self.output) as archive:
            members = archive.getmembers()
            for member in members:
                self.assertEqual((member.uid, member.gid), (0, 0))
                self.assertEqual((member.uname, member.gname), ("", ""))
                self.assertEqual(member.mode, 0o700 if member.isdir() else 0o600)
            files = {m.name: archive.extractfile(m).read()
                     for m in members if m.isfile()}
            self.assertEqual(files, {
                "capture/otel-traces.jsonl": b"abc",
                "capture/nested/extra.jsonl": b"complete additional stream",
            })
        self.assertEqual((self.backing / "otel-traces.jsonl").read_bytes(), b"abc")

    def test_multiple_read_chunks_preserve_the_complete_stream(self):
        payload = bytes(range(256)) * 769 + b"tail"
        (self.backing / "otel-traces.jsonl").write_bytes(payload)
        self.hashes["capture/otel-traces.jsonl"] = hashlib.sha256(payload).hexdigest()
        self.sizes["capture/otel-traces.jsonl"] = len(payload)
        self.archive()
        with tarfile.open(self.output) as archive:
            self.assertEqual(archive.extractfile("capture/otel-traces.jsonl").read(), payload)

    def test_incomplete_archive_cannot_verify(self):
        self.archive()
        encoded = self.output.read_bytes()
        self.output.write_bytes(encoded[:len(encoded) // 2])
        with self.assertRaises((tarfile.TarError, EOFError)):
            verify_capture_archive(self.output, self.hashes, self.sizes)

    def test_missing_file_after_guest_inventory_fails(self):
        (self.backing / "otel-traces.jsonl").unlink()
        with self.assertRaises(ValueError):
            self.archive()

    def test_truncated_file_after_guest_inventory_fails(self):
        (self.backing / "otel-traces.jsonl").write_bytes(b"ab")
        with self.assertRaises(ValueError):
            self.archive()

    def test_same_size_changed_bytes_after_guest_inventory_fail(self):
        (self.backing / "otel-traces.jsonl").write_bytes(b"xyz")
        with self.assertRaises(ValueError):
            self.archive()

    def test_unexpected_regular_file_is_not_silently_dropped(self):
        (self.backing / "extra.jsonl").write_bytes(b"unlisted data")
        with self.assertRaises(ValueError):
            self.archive()

    def test_nonregular_backing_members_fail_before_archive_creation(self):
        for kind in ("file-symlink", "directory-symlink", "fifo"):
            with self.subTest(kind=kind):
                backing = self.root / kind
                backing.mkdir()
                self.output = self.root / (kind + ".tar.gz")
                path = backing / "member"
                if kind == "file-symlink":
                    path.symlink_to(self.backing / "otel-traces.jsonl")
                elif kind == "directory-symlink":
                    path.symlink_to(self.backing)
                else:
                    os.mkfifo(path)
                with self.assertRaises(ValueError):
                    archive_capture(backing, self.output)
                self.assertFalse(self.output.exists())

    def test_archive_creation_error_is_not_reported_as_complete(self):
        self.output.write_bytes(b"existing evidence")
        with self.assertRaises(FileExistsError):
            self.archive()
        self.assertEqual(self.output.read_bytes(), b"existing evidence")

    def test_empty_or_discrepant_guest_population_fails(self):
        for hashes, sizes in [({}, {}), (self.hashes, {})]:
            with self.subTest(hashes=hashes, sizes=sizes):
                with self.assertRaises(ValueError):
                    verify_capture_archive(self.output, hashes, sizes)

    def test_guest_population_outside_the_capture_root_fails(self):
        for name in ["/capture/otel-traces.jsonl", "otel-traces.jsonl",
                     "capture/../otel-traces.jsonl"]:
            with self.subTest(name=name):
                with self.assertRaisesRegex(ValueError, "unexpected capture member"):
                    verify_capture_archive(self.output, {name: "0" * 64}, {name: 3})

    def test_archive_verification_rejects_extra_duplicate_and_nonregular_members(self):
        for kind in ("duplicate", "symlink", "wrong-bytes", "extra"):
            with self.subTest(kind=kind):
                output = self.root / (kind + ".tar.gz")
                with tarfile.open(output, "w:gz") as archive:
                    info = tarfile.TarInfo("capture/otel-traces.jsonl")
                    info.size = 3
                    if kind == "symlink":
                        info.type = tarfile.SYMTYPE
                        info.linkname = "outside"
                        archive.addfile(info)
                    else:
                        data = b"xyz" if kind == "wrong-bytes" else b"abc"
                        archive.addfile(info, io.BytesIO(data))
                        if kind == "duplicate":
                            archive.addfile(info, io.BytesIO(data))
                        if kind == "extra":
                            archive.addfile(tarfile.TarInfo("capture/unlisted"))
                with self.assertRaises(ValueError):
                    verify_capture_archive(output, self.hashes, self.sizes)


if __name__ == "__main__":
    unittest.main()
