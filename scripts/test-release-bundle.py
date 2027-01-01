#!/usr/bin/env python3
"""Spec 04, The release bundle: tests of release-bundle.py."""

import contextlib
import importlib.util
import io
import json
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("release_bundle", ROOT / "scripts/release-bundle.py")
rb = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rb)

FIXTURES = ROOT / "crates/update/tests/openssl"
PARTITIONS = ROOT / "platforms/esp32p4/partitions.csv"
PARTITIONS_SECURE = ROOT / "platforms/esp32p4/partitions-secure.csv"
OFFSETS = {
    "node": (0x10000, 0xE00000),
    "config": (0xEFC000, 0x2000),
    "otadata": (0xEFE000, 0x2000),
    "updater": (0xF00000, 0x100000),
}
FUSED_OFFSETS = {
    "nvs_keys": (0x11000, 0x1000),
    "node": (0x20000, 0xDE0000),
    "config": (0xEFC000, 0x2000),
    "otadata": (0xEFE000, 0x2000),
    "updater": (0xF00000, 0x100000),
}
NODE = b"\xe9node image"
FUSED_UNSIGNED_NODE = b"\xe9" + b"\x11" * (65536 - 1)
FUSED_SIGNED_NODE = FUSED_UNSIGNED_NODE + b"\xaa" * 4096
FUSED_SIGNED_BOOT = b"\xe9" + b"\x22" * (4096 - 1) + b"\xbb" * 4096
FUSED_SIGNED_UPDATER = b"\xe9" + b"\x33" * (65536 - 1) + b"\xcc" * 4096
REV = "0123456789abcdef" * 2 + "01234567"


def sample_images(node=NODE, otadata=None):
    return {
        "bootloader": b"\xe9bootloader",
        "partition-table": b"\xaa\x50table",
        "otadata-node": rb.otadata_select_ota0() if otadata is None else otadata,
        "tender-fw-updater": b"\xe9updater",
        "tender-fw-node": node,
    }


class Pure(unittest.TestCase):
    def test_otadata_selects_ota_0(self):
        data = rb.otadata_select_ota0()
        self.assertEqual(len(data), 8192)
        self.assertEqual(data[0:4], (1).to_bytes(4, "little"))
        self.assertEqual(data[4:24], b"\xff" * 20)
        self.assertEqual(data[24:28], b"\xff" * 4)
        # otatool.py:168 for sequence 1
        self.assertEqual(data[28:32], (0x4743989A).to_bytes(4, "little"))
        self.assertEqual(data[32:], b"\xff" * (8192 - 32))

    def test_fingerprint_is_four_lines_of_four_groups(self):
        digest = "000011112222333344445555666677778888999" "9aaaabbbbccccddddeeeeffff"
        self.assertEqual(
            rb.fingerprint_16x4(digest),
            "0000 1111 2222 3333\n4444 5555 6666 7777\n8888 9999 aaaa bbbb\ncccc dddd eeee ffff",
        )
        for bad in (digest[:-1], digest.upper()):
            with self.assertRaises(rb.BundleError) as caught:
                rb.fingerprint_16x4(bad)
            self.assertIs(caught.exception.fault, rb.Fault.INPUT)

    def test_the_repo_s_partition_table_parses(self):
        self.assertEqual(rb.parse_partition_offsets(PARTITIONS.read_text()), OFFSETS)

    def test_a_table_without_a_partition_is_refused(self):
        with self.assertRaises(rb.BundleError) as caught:
            rb.parse_partition_offsets("node, app, ota_0, 0x10000, 0xE00000\n")
        self.assertIs(caught.exception.fault, rb.Fault.INPUT)
        self.assertEqual(caught.exception.detail, "no partition config, otadata, updater")


class Verify(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)

    def write(self, images=None, update=None):
        images = images or sample_images()
        for name, file in rb.IMAGES:
            (self.dir / file).write_bytes(images[name])
        if update is not None:
            (self.dir / "UPDATE.BIN").write_bytes(update)
        manifest = rb.build_manifest(
            version="0.0.1", git_rev=REV, partitions=OFFSETS, images=images, update=update
        )
        (self.dir / "manifest.json").write_text(json.dumps(manifest))
        return manifest

    def fault(self, key=None):
        with self.assertRaises(rb.BundleError) as caught:
            rb.verify_bundle(self.dir, key)
        return caught.exception.fault

    def test_an_unsigned_bundle_verifies(self):
        manifest = self.write()
        rb.verify_bundle(self.dir, None)
        self.assertIsNone(manifest["update_bin"])
        self.assertEqual(
            [image["offset"] for image in manifest["images"]],
            ["0x2000", "0x8000", "0xEFE000", "0xF00000", "0x10000"],
        )
        self.assertEqual(
            manifest["config_partition"],
            {"offset": "0xEFC000", "size": 8192, "format_version": 1},
        )

    def test_changed_bytes_fail_on_the_sha_256(self):
        self.write()
        (self.dir / "tender-fw-node.bin").write_bytes(NODE[:-1] + b"?")
        self.assertIs(self.fault(), rb.Fault.SHA256)

    def test_a_truncated_file_fails_on_the_size(self):
        self.write()
        (self.dir / "bootloader.bin").write_bytes(b"\xe9")
        self.assertIs(self.fault(), rb.Fault.SIZE)

    def test_a_missing_file_fails(self):
        self.write()
        (self.dir / "partition-table.bin").unlink()
        self.assertIs(self.fault(), rb.Fault.MISSING)

    def test_an_altered_fingerprint_fails(self):
        manifest = self.write()
        manifest["images"][0]["fingerprint"] = rb.fingerprint_16x4("0" * 64)
        (self.dir / "manifest.json").write_text(json.dumps(manifest))
        self.assertIs(self.fault(), rb.Fault.FINGERPRINT)

    def test_a_manifest_that_omits_an_image_fails(self):
        manifest = self.write()
        del manifest["images"][4]
        (self.dir / "manifest.json").write_text(json.dumps(manifest))
        self.assertIs(self.fault(), rb.Fault.MANIFEST)

    def test_a_remote_image_is_refused(self):
        self.write(sample_images(node=NODE + b"TENDER-FW-REMOTE"))
        self.assertIs(self.fault(), rb.Fault.REMOTE_MARK)

    def test_a_node_without_the_app_magic_is_refused(self):
        self.write(sample_images(node=b"not an image"))
        self.assertIs(self.fault(), rb.Fault.MAGIC)

    def test_corrupt_otadata_is_refused_though_the_manifest_matches_it(self):
        otadata = bytearray(rb.otadata_select_ota0())
        otadata[28] ^= 1
        self.write(sample_images(otadata=bytes(otadata)))
        self.assertIs(self.fault(), rb.Fault.OTADATA)

    def test_an_update_the_manifest_does_not_list_is_refused(self):
        self.write()
        (self.dir / "UPDATE.BIN").write_bytes(b"stale")
        self.assertIs(self.fault(), rb.Fault.UPDATE)

    def test_a_bad_signature_is_refused(self):
        self.write(update=rb.UPDATE_PREFIX + bytes(rb.SIGNATURE_SIZE) + NODE)
        self.assertIs(self.fault(FIXTURES / "key.der"), rb.Fault.SIGNATURE)

    def test_the_updater_s_signature_fixture_verifies(self):
        key = FIXTURES / "key.der"
        signature = (FIXTURES / "signature.bin").read_bytes()
        rb.verify_signature(b"an image", signature, key)
        with self.assertRaises(rb.BundleError) as caught:
            rb.verify_signature(b"an imagf", signature, key)
        self.assertIs(caught.exception.fault, rb.Fault.SIGNATURE)


class Assemble(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.out = self.tmp / "bundle"
        for name, data in (("boot", b"\xe9boot"), ("node", NODE), ("updater", b"\xe9updater")):
            (self.tmp / name).write_bytes(data)

    def assemble(self, *extra):
        argv = [
            "assemble", "--out", self.out, "--partitions", PARTITIONS,
            "--bootloader", self.tmp / "boot", "--node-bin", self.tmp / "node",
            "--updater-bin", self.tmp / "updater", "--git-rev", REV, *extra,
        ]  # fmt: skip
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return rb.main([str(part) for part in argv])

    def openssl(self, *args):
        subprocess.run(["openssl", *map(str, args)], check=True, capture_output=True)

    def test_a_signed_bundle_assembles_and_verifies(self):
        private, public = self.tmp / "key.pem", self.tmp / "key.der"
        self.openssl("genpkey", "-algorithm", "SLH-DSA-SHA2-128s", "-out", private)
        self.openssl("pkey", "-in", private, "-pubout", "-outform", "DER", "-out", public)
        self.assertEqual(self.assemble("--sign-key", private, "--update-key", public), 0)
        update = (self.out / "UPDATE.BIN").read_bytes()
        self.assertEqual(update[:16], b"TENDERUP\x01\0\0\0\0\0\0\0")
        self.assertEqual(update[16 + 7856 :], NODE)
        rb.verify_bundle(self.out, public)
        with self.assertRaises(rb.BundleError) as caught:
            rb.verify_bundle(self.out, FIXTURES / "key.der")
        self.assertIs(caught.exception.fault, rb.Fault.SIGNATURE)

        # Unsigned over the same directory: the earlier update must not survive
        self.assertEqual(self.assemble(), 0)
        self.assertFalse((self.out / "UPDATE.BIN").exists())
        with self.assertRaises(rb.BundleError) as caught:
            rb.verify_bundle(self.out, public)
        self.assertIs(caught.exception.fault, rb.Fault.UPDATE)

    def test_a_remote_node_leaves_no_manifest(self):
        self.assertEqual(self.assemble(), 0)
        (self.tmp / "node").write_bytes(NODE + b"TENDER-FW-REMOTE")
        self.assertEqual(self.assemble(), 1)
        self.assertFalse((self.out / "manifest.json").exists())


class Fused(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.dir = self.tmp / "fused-bundle"
        self.dir.mkdir()
        self.sbv2_pubs = []
        for i in (1, 2, 3):
            pub = self.tmp / f"sbv2-{i}.pub"
            pub.write_text(f"FAKE-RSA-PUB-{i}\n")
            self.sbv2_pubs.append(pub)

    def openssl(self, *args):
        subprocess.run(["openssl", *map(str, args)], check=True, capture_output=True)

    def sample_fused_images(self, *, node=FUSED_SIGNED_NODE, boot=FUSED_SIGNED_BOOT, updater=FUSED_SIGNED_UPDATER):
        return {
            "bootloader": boot,
            "partition-table": b"\xaa\x50" + b"\x00" * 3070,
            "tender-fw-updater-fused": updater,
            "tender-fw-node-fused": node,
        }

    def write_fused(self, images=None, update=None):
        images = images or self.sample_fused_images()
        for name, file in rb.FUSED_IMAGES:
            (self.dir / file).write_bytes(images[name])
        if update is not None:
            (self.dir / "UPDATE.BIN").write_bytes(update)
        manifest = rb.build_manifest(
            version="0.0.1", git_rev=REV, partitions=FUSED_OFFSETS, images=images, update=update, fused=True
        )
        (self.dir / "manifest.json").write_text(json.dumps(manifest))
        return manifest

    def test_secure_partition_table_parses_fused(self):
        self.assertEqual(rb.parse_partition_offsets(PARTITIONS_SECURE.read_text(), fused=True), FUSED_OFFSETS)
        with self.assertRaises(rb.BundleError) as caught:
            rb.parse_partition_offsets(PARTITIONS.read_text(), fused=True)
        self.assertIs(caught.exception.fault, rb.Fault.INPUT)

    def test_fused_manifest_verifies_and_checks_each_sbv2_key_separately(self):
        manifest = self.write_fused()
        self.assertEqual(manifest["profile"], "fused")
        self.assertEqual(manifest["partition_table_offset"], "0x10000")
        self.assertEqual(manifest["config_partition"]["format_version"], 2)
        self.assertEqual(
            [entry["offset"] for entry in manifest["images"]],
            ["0x2000", "0x10000", "0xF00000", "0x20000"],
        )

        # Unfused verifier must refuse a fused manifest.
        with self.assertRaises(rb.BundleError) as caught:
            rb.verify_bundle(self.dir, None, fused=False)
        self.assertIs(caught.exception.fault, rb.Fault.MANIFEST)

        calls = []

        def fake_runner(*cmd):
            calls.append(tuple(str(c) for c in cmd))

        rb.verify_bundle(self.dir, None, fused=True, sbv2_pub_keys=self.sbv2_pubs, runner=fake_runner)
        # 3 separate checks for bootloader + 3 for updater + 1 for node = 7 calls.
        self.assertEqual(len(calls), 7)
        key_args = [call[call.index("--keyfile") + 1] for call in calls]
        self.assertEqual(
            key_args,
            [*(str(p) for p in self.sbv2_pubs), *(str(p) for p in self.sbv2_pubs), str(self.sbv2_pubs[0])],
        )

    def test_fused_refuses_duplicate_or_missing_sbv2_keys(self):
        self.write_fused()
        dup = self.tmp / "dup.pub"
        dup.write_bytes(self.sbv2_pubs[0].read_bytes())
        with self.assertRaises(rb.BundleError) as caught:
            rb.verify_bundle(
                self.dir, None, fused=True, sbv2_pub_keys=[self.sbv2_pubs[0], dup, self.sbv2_pubs[2]], runner=lambda *_: None
            )
        self.assertIs(caught.exception.fault, rb.Fault.INPUT)
        with self.assertRaises(rb.BundleError) as caught:
            rb.verify_bundle(
                self.dir, None, fused=True, sbv2_pub_keys=self.sbv2_pubs[:2], runner=lambda *_: None
            )
        self.assertIs(caught.exception.fault, rb.Fault.INPUT)

    def test_fused_refuses_unaligned_binary_and_stale_otadata(self):
        self.write_fused(self.sample_fused_images(node=b"\xe9" + b"\x00" * 5000))
        with self.assertRaises(rb.BundleError) as caught:
            rb.verify_bundle(self.dir, None, fused=True)
        self.assertIs(caught.exception.fault, rb.Fault.ALIGNMENT)

        self.write_fused()
        (self.dir / "otadata-node.bin").write_bytes(rb.otadata_select_ota0())
        with self.assertRaises(rb.BundleError) as caught:
            rb.verify_bundle(self.dir, None, fused=True)
        self.assertIs(caught.exception.fault, rb.Fault.OTADATA)

    def test_strip_verify_and_multi_key_slh_dsa(self):
        priv1, pub1 = self.tmp / "u1.pem", self.tmp / "u1.der"
        priv2, pub2 = self.tmp / "u2.pem", self.tmp / "u2.der"
        self.openssl("genpkey", "-algorithm", "SLH-DSA-SHA2-128s", "-out", priv1)
        self.openssl("pkey", "-in", priv1, "-pubout", "-outform", "DER", "-out", pub1)
        self.openssl("genpkey", "-algorithm", "SLH-DSA-SHA2-128s", "-out", priv2)
        self.openssl("pkey", "-in", priv2, "-pubout", "-outform", "DER", "-out", pub2)

        update_bytes = rb.sign(FUSED_SIGNED_NODE, priv2)
        update_path = self.tmp / "UPDATE.BIN"
        unsigned_path = self.tmp / "unsigned-node.bin"
        update_path.write_bytes(update_bytes)
        unsigned_path.write_bytes(FUSED_UNSIGNED_NODE)

        # Signed by backup key pub2 -> accepted when [pub1, pub2] passed.
        digest, matched = rb.strip_verify(
            update_path, unsigned_path, [pub1, pub2], self.sbv2_pubs[0], runner=lambda *_: None
        )
        self.assertEqual(matched, pub2)
        self.assertEqual(digest, rb.describe(FUSED_UNSIGNED_NODE)["sha256"])

        # Fails when stripped body differs from unsigned binary.
        unsigned_path.write_bytes(FUSED_UNSIGNED_NODE[:-1] + b"\x99")
        with self.assertRaises(rb.BundleError) as caught:
            rb.strip_verify(update_path, unsigned_path, [pub1, pub2], self.sbv2_pubs[0], runner=lambda *_: None)
        self.assertIs(caught.exception.fault, rb.Fault.SHA256)

        # Fails when RSA-3072 verification fails.
        unsigned_path.write_bytes(FUSED_UNSIGNED_NODE)

        def fail_sbv2(*_cmd):
            raise rb.BundleError(rb.Fault.TOOL, "espsecure.py", "invalid signature")

        with self.assertRaises(rb.BundleError) as caught:
            rb.strip_verify(update_path, unsigned_path, [pub1, pub2], self.sbv2_pubs[0], runner=fail_sbv2)
        self.assertIs(caught.exception.fault, rb.Fault.SBV2)

        # Fails when only wrong SLH-DSA key is supplied.
        with self.assertRaises(rb.BundleError) as caught:
            rb.strip_verify(update_path, unsigned_path, [pub1], self.sbv2_pubs[0], runner=lambda *_: None)
        self.assertIs(caught.exception.fault, rb.Fault.SIGNATURE)

    def test_assemble_fused_round_trip_and_elf_refusal(self):
        inputs = self.tmp / "inputs"
        inputs.mkdir()
        (inputs / "boot.bin").write_bytes(FUSED_SIGNED_BOOT)
        (inputs / "node.bin").write_bytes(FUSED_SIGNED_NODE)
        (inputs / "updater.bin").write_bytes(FUSED_SIGNED_UPDATER)
        priv, pub = self.tmp / "upd.pem", self.tmp / "upd.der"
        self.openssl("genpkey", "-algorithm", "SLH-DSA-SHA2-128s", "-out", priv)
        self.openssl("pkey", "-in", priv, "-pubout", "-outform", "DER", "-out", pub)

        out = self.tmp / "assembled-fused"
        argv = [
            "assemble", "--fused", "--out", str(out), "--partitions", str(PARTITIONS_SECURE),
            "--bootloader", str(inputs / "boot.bin"), "--node-bin", str(inputs / "node.bin"),
            "--updater-bin", str(inputs / "updater.bin"), "--sign-key", str(priv),
            "--update-key", str(pub), "--git-rev", REV,
        ]
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(rb.main(argv), 0)
        self.assertFalse((out / "otadata-node.bin").exists())
        manifest = json.loads((out / "manifest.json").read_text())
        self.assertEqual(manifest["profile"], "fused")
        rb.verify_bundle(out, [pub], fused=True)

        # --fused refuses --node-elf.
        bad_argv = [
            "assemble", "--fused", "--out", str(self.tmp / "bad-fused"), "--partitions", str(PARTITIONS_SECURE),
            "--bootloader", str(inputs / "boot.bin"), "--node-elf", str(inputs / "node.bin"),
            "--updater-bin", str(inputs / "updater.bin"), "--git-rev", REV,
        ]
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(rb.main(bad_argv), 1)


if __name__ == "__main__":
    unittest.main()
