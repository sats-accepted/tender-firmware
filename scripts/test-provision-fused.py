#!/usr/bin/env python3
"""Spec 04, Dual profiles: unit and mocked CLI tests for scripts/provision-fused.py."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("provision_fused", ROOT / "scripts/provision-fused.py")
pf = importlib.util.module_from_spec(spec)
assert spec is not None and spec.loader is not None
sys.modules[spec.name] = pf
spec.loader.exec_module(pf)

UNFUSED_SEC_INFO_TEXT = """\
esptool.py v4.9.0
Serial port /dev/ttyACM0
Connecting...

Security Information:
=====================
Flags: 0x00000000 (0b0)
Key Purposes: (0, 0, 0, 0, 0, 0, 0)
Chip ID: 18
API Version: 3
Secure Boot: Disabled
Flash Encryption: Disabled
SPI Boot Crypt Count (SPI_BOOT_CRYPT_CNT): 0x0
"""


def clean_efuse_json() -> dict:
    data = {
        "WAFER_VERSION_MAJOR": {"value": 1, "readable": True, "writeable": True},
        "WAFER_VERSION_MINOR": {"value": 3, "readable": True, "writeable": True},
        "SECURE_BOOT_EN": {"value": False, "readable": True, "writeable": True},
        "DIS_DOWNLOAD_MODE": {"value": False, "readable": True, "writeable": True},
        "ENABLE_SECURITY_DOWNLOAD": {"value": False, "readable": True, "writeable": True},
        "SPI_BOOT_CRYPT_CNT": {"value": "Disable", "readable": True, "writeable": True},
    }
    for i in range(6):
        data[f"KEY_PURPOSE_{i}"] = {"value": "USER", "readable": True, "writeable": True}
        data[f"BLOCK_KEY{i}"] = {
            "value": " ".join(["00"] * 32),
            "readable": True,
            "writeable": True,
        }
    return data


def make_completed(stdout: str = "", returncode: int = 0) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(args=[], returncode=returncode, stdout=stdout, stderr="")


class PureChecks(unittest.TestCase):
    def test_parse_security_info_and_clean_chip(self):
        info = pf.parse_security_info(UNFUSED_SEC_INFO_TEXT)
        self.assertEqual(info.flags, 0)
        self.assertFalse(info.secure_boot_enabled)
        self.assertFalse(info.flash_encryption_enabled)
        self.assertEqual(info.spi_boot_crypt_cnt, 0)
        pf.check_unfused_chip(clean_efuse_json(), info)

    def test_parse_security_info_fails_closed_on_missing_fields(self):
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.parse_security_info("Flags: 0x0\nSecure Boot: Disabled\n")
        self.assertIs(caught.exception.fault, pf.Fault.CHIP_STATE)

    def test_check_unfused_chip_rejects_wrong_rev_or_partial_burn(self):
        info = pf.parse_security_info(UNFUSED_SEC_INFO_TEXT)

        # Wrong chip revision (v3.0)
        bad_rev = clean_efuse_json()
        bad_rev["WAFER_VERSION_MAJOR"]["value"] = 3
        bad_rev["WAFER_VERSION_MINOR"]["value"] = 0
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.check_unfused_chip(bad_rev, info)
        self.assertIs(caught.exception.fault, pf.Fault.CHIP_STATE)

        # SPI_BOOT_CRYPT_CNT = 0x3 (meaning='Disable' in espefuse, non-zero in get_security_info!)
        partially_burned = pf.SecurityInfo(
            flags=0, secure_boot_enabled=False, flash_encryption_enabled=False, spi_boot_crypt_cnt=3
        )
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.check_unfused_chip(clean_efuse_json(), partially_burned)
        self.assertIs(caught.exception.fault, pf.Fault.CHIP_STATE)

        # Non-zero key block
        used_key = clean_efuse_json()
        used_key["BLOCK_KEY2"]["value"] = "01 " + " ".join(["00"] * 31)
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.check_unfused_chip(used_key, info)
        self.assertIs(caught.exception.fault, pf.Fault.CHIP_STATE)

        # Read-protected key block
        rd_prot = clean_efuse_json()
        rd_prot["BLOCK_KEY0"]["readable"] = False
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.check_unfused_chip(rd_prot, info)
        self.assertIs(caught.exception.fault, pf.Fault.CHIP_STATE)

        # Non-USER key purpose
        used_purpose = clean_efuse_json()
        used_purpose["KEY_PURPOSE_4"]["value"] = "SECURE_BOOT_DIGEST0"
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.check_unfused_chip(used_purpose, info)
        self.assertIs(caught.exception.fault, pf.Fault.CHIP_STATE)

    def test_check_support_email_valid_and_invalid(self):
        vectors = ROOT / "scripts/support-email-vectors.txt"
        ok_count = 0
        err_count = 0
        for raw_line in vectors.read_text(encoding="utf-8").splitlines():
            if not raw_line or raw_line.startswith("#"):
                continue
            kind, value = raw_line.split(":", 1)
            if kind == "ok":
                pf.check_support_email(value)
                ok_count += 1
            elif kind == "err":
                with self.assertRaises(pf.ProvisionError, msg=f"expected rejection for {value!r}") as caught:
                    pf.check_support_email(value)
                self.assertIs(caught.exception.fault, pf.Fault.INPUT)
                err_count += 1
            else:
                self.fail(f"unknown vector prefix {kind!r}")
        self.assertGreater(ok_count, 0)
        self.assertGreater(err_count, 0)
        for ctrl in ("support@example.com\n", "support@example.com\r", "support\x00@example.com"):
            with self.assertRaises(pf.ProvisionError) as caught:
                pf.check_support_email(ctrl)
            self.assertIs(caught.exception.fault, pf.Fault.INPUT)

    def test_boot_watcher_happy_path(self):
        watcher = pf.BootWatcher()
        lines = [
            "I (100) boot: ESP-IDF v5.5.6",
            "I (200) secure_boot: Secure boot permanently enabled",
            "I (90000) flash_encrypt: Flash encryption completed",
            "I (120) boot: Flash encryption mode is RELEASE",
            "I (200) tender-fw-updater: tender-fw updater 0.0.1",
            "I (400) tender-fw-updater: not installed: reading the card: no card",
            "I (110) boot: Flash encryption mode is RELEASE",
            "I (400) tender-fw-esp32p4: the version floor is now 0.0.1",
            "I (500) tender-fw-esp32p4: marked this image valid",
        ]
        for line in lines[:-1]:
            self.assertNotEqual(watcher.feed(line), pf.WatchPhase.DONE)
        self.assertEqual(watcher.feed(lines[-1]), pf.WatchPhase.DONE)

    def test_boot_watcher_fails_on_fatal_lines(self):
        for fatal in (
            "I (50) boot: Flash encryption mode is DEVELOPMENT",
            "E (200) updater: NVS init failed: corrupt",
            "E (250) updater: reading the version floor: NVS corrupt",
            "E (300) node: halted: config corrupt",
        ):
            watcher = pf.BootWatcher()
            with self.assertRaises(pf.ProvisionError) as caught:
                watcher.feed(fatal)
            self.assertIs(caught.exception.fault, pf.Fault.BOOT_FAILED)


class MockedCli(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)

    def test_init_keys_creates_0600_keys_and_refuses_overwrite(self):
        keys_dir = self.tmp / "keys"

        def fake_runner(*cmd, capture=True):
            argv = [str(x) for x in cmd]
            if argv[0] == "espsecure.py" and argv[1] == "generate_signing_key":
                Path(argv[-1]).write_text("FAKE-RSA-PRIV\n")
            elif argv[0] == "openssl" and "-out" in argv:
                Path(argv[argv.index("-out") + 1]).write_bytes(b"FAKE-KEY-DATA")
            return make_completed()

        created = pf.init_keys(keys_dir, backup_update_keys=1, runner=fake_runner)
        self.assertEqual(len(created), 13)
        self.assertEqual(stat.S_IMODE(os.stat(keys_dir).st_mode), 0o700)
        for priv in ("sbv2-primary.pem", "update-fused-primary.pem", "config-fused-primary.pem", "config-fused-primary.der"):
            self.assertEqual(stat.S_IMODE(os.stat(keys_dir / priv).st_mode), 0o600)

        with self.assertRaises(pf.ProvisionError) as caught:
            pf.init_keys(keys_dir, backup_update_keys=1, runner=fake_runner)
        self.assertIs(caught.exception.fault, pf.Fault.EXISTS)

    def _make_valid_batch(self) -> Path:
        batch_dir = self.tmp / "batch"
        batch_dir.mkdir()
        regions = []
        payloads = {
            "bootloader.bin": b"\xe9" + b"\x10" * 4095 + b"\xaa" * 4096,
            "partition-table.bin": b"\xaa\x50" + b"\x00" * 3070,
            "tender-fw-node-fused.bin": b"\xe9" + b"\x20" * 65535 + b"\xbb" * 4096,
            "config.bin": b"TENDERCF" + b"\x00" * (8192 - 8),
            "tender-fw-updater-fused.bin": b"\xe9" + b"\x30" * 65535 + b"\xcc" * 4096,
        }
        for file, offset, _limit in pf.FLASH_REGIONS:
            data = payloads[file]
            (batch_dir / file).write_bytes(data)
            regions.append(
                {
                    "file": file,
                    "offset": f"0x{offset:X}",
                    "size": len(data),
                    "sha256": hashlib.sha256(data).hexdigest(),
                }
            )
        (batch_dir / "batch.json").write_text(
            json.dumps(
                {
                    "schema_version": 1,
                    "profile": "fused",
                    "network": "mutinynet",
                    "flash_regions": regions,
                }
            )
        )
        return batch_dir

    def test_flash_unit_requires_explicit_confirmation(self):
        batch_dir = self._make_valid_batch()
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.flash_unit(batch_dir=batch_dir, port="/dev/ttyFAKE", confirmed=False)
        self.assertIs(caught.exception.fault, pf.Fault.CONFIRMATION)

    def test_validate_batch_rejects_corrupt_json_sha_mismatch_and_regtest(self):
        batch_dir = self._make_valid_batch()
        # SHA-256 mismatch on a batch file
        (batch_dir / "config.bin").write_bytes(b"TENDERCF" + b"\x01" * (8192 - 8))
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.validate_batch(batch_dir)
        self.assertIs(caught.exception.fault, pf.Fault.BATCH)

        # Missing file
        (batch_dir / "config.bin").unlink()
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.validate_batch(batch_dir)
        self.assertIs(caught.exception.fault, pf.Fault.BATCH)

        # Disallowed regtest network in batch.json
        batch_json = json.loads((batch_dir / "batch.json").read_text())
        batch_json["network"] = "regtest"
        (batch_dir / "batch.json").write_text(json.dumps(batch_json))
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.validate_batch(batch_dir)
        self.assertIs(caught.exception.fault, pf.Fault.BATCH)

        # Corrupt JSON
        (batch_dir / "batch.json").write_text("{not-json")
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.validate_batch(batch_dir)
        self.assertIs(caught.exception.fault, pf.Fault.BATCH)

    def test_flash_unit_end_to_end_with_mocked_tools_and_serial(self):
        batch_dir = self._make_valid_batch()
        flash_mem: dict[int, bytes] = {}
        commands: list[list[str]] = []

        def fake_runner(*cmd, capture=True):
            argv = [str(x) for x in cmd]
            commands.append(argv)
            if argv[0] == "espefuse.py" and "summary" in argv:
                Path(argv[argv.index("--file") + 1]).write_text(json.dumps(clean_efuse_json()))
                return make_completed()
            if argv[0] == "esptool.py" and "get_security_info" in argv:
                return make_completed(UNFUSED_SEC_INFO_TEXT)
            if argv[0] == "esptool.py" and "write_flash" in argv:
                idx = argv.index("--flash_size") + 2
                while idx < len(argv):
                    off = int(argv[idx], 0)
                    flash_mem[off] = Path(argv[idx + 1]).read_bytes()
                    idx += 2
                return make_completed()
            if argv[0] == "esptool.py" and "erase_region" in argv:
                idx = argv.index("erase_region")
                off, size = int(argv[idx + 1], 0), int(argv[idx + 2], 0)
                flash_mem[off] = b"\xff" * size
                return make_completed()
            if argv[0] == "esptool.py" and "read_flash" in argv:
                idx = argv.index("read_flash")
                off, size, out_path = int(argv[idx + 1], 0), int(argv[idx + 2], 0), Path(argv[idx + 3])
                out_path.write_bytes(flash_mem[off][:size])
                return make_completed()
            return make_completed()

        def fake_serial(_port: str, _timeout: float):
            yield from [
                "Secure boot permanently enabled",
                "Flash encryption completed",
                "Flash encryption mode is RELEASE",
                "tender-fw updater 0.0.1",
                "not installed: reading the card: no SD card",
                "Flash encryption mode is RELEASE",
                "marked this image valid",
            ]

        pf.flash_unit(
            batch_dir=batch_dir,
            port="/dev/ttyFAKE",
            confirmed=True,
            runner=fake_runner,
            serial_lines=fake_serial,
        )
        # Verify write_flash uses keep for all header fields, post-write ops use --before no_reset,
        # and hard_reset happens ONLY AFTER every write, erase, and read_flash check.
        write_cmd = next(cmd for cmd in commands if "write_flash" in cmd)
        self.assertEqual(write_cmd[write_cmd.index("--flash_mode") + 1], "keep")
        self.assertEqual(write_cmd[write_cmd.index("--flash_freq") + 1], "keep")
        self.assertEqual(write_cmd[write_cmd.index("--flash_size") + 1], "keep")
        hard_reset_idx = next(i for i, cmd in enumerate(commands) if "hard_reset" in cmd)
        read_indices = [i for i, cmd in enumerate(commands) if "read_flash" in cmd]
        erase_indices = [i for i, cmd in enumerate(commands) if "erase_region" in cmd]
        self.assertEqual(len(read_indices), len(pf.FLASH_REGIONS) + len(pf.ERASE_REGIONS))
        self.assertTrue(all(i < hard_reset_idx for i in read_indices))
        for idx in [*erase_indices, *read_indices, hard_reset_idx]:
            self.assertEqual(commands[idx][commands[idx].index("--before") + 1], "no_reset")

    def test_flash_unit_aborts_before_hard_reset_on_readback_corruption(self):
        batch_dir = self._make_valid_batch()
        commands: list[list[str]] = []

        def corrupt_readback_runner(*cmd, capture=True):
            argv = [str(x) for x in cmd]
            commands.append(argv)
            if argv[0] == "espefuse.py" and "summary" in argv:
                Path(argv[argv.index("--file") + 1]).write_text(json.dumps(clean_efuse_json()))
            elif argv[0] == "esptool.py" and "get_security_info" in argv:
                return make_completed(UNFUSED_SEC_INFO_TEXT)
            elif argv[0] == "esptool.py" and "read_flash" in argv:
                idx = argv.index("read_flash")
                size, out_path = int(argv[idx + 2], 0), Path(argv[idx + 3])
                out_path.write_bytes(b"\x00" * size)
            return make_completed()

        with self.assertRaises(pf.ProvisionError) as caught:
            pf.flash_unit(batch_dir=batch_dir, port="/dev/ttyFAKE", confirmed=True, runner=corrupt_readback_runner)
        self.assertIs(caught.exception.fault, pf.Fault.READBACK)
        # Critical safety invariant: hard_reset MUST NOT be called if read-back fails!
        self.assertFalse(any("hard_reset" in cmd for cmd in commands))

    def test_build_batch_refuses_regtest(self):
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.build_batch(
                keys_dir=self.tmp,
                out_dir=self.tmp / "out",
                network="regtest",
                vss_url="https://vss.example",
                esplora_url="https://esplora.example",
                rgs_url="https://rgs.example",
                lsp_node_id="02" + "11" * 32,
                lsp_address="lsp.example:9735",
            )
        self.assertIs(caught.exception.fault, pf.Fault.INPUT)

    def test_build_batch_command_order_and_bootloader_mismatch(self):
        keys_dir = self.tmp / "bkeys"
        keys_dir.mkdir()
        for name in pf.SBV2_KEY_NAMES:
            (keys_dir / f"{name}.pem").write_text(f"PRIV-{name}")
            (keys_dir / f"{name}.pub").write_text(f"PUB-{name}")
        for name in ("update-fused-primary", "update-fused-backup-1"):
            (keys_dir / f"{name}.pem").write_text(f"PRIV-{name}")
            (keys_dir / f"{name}.der").write_bytes(f"PUB-{name}".encode())
        (keys_dir / f"{pf.CONFIG_KEY_NAME}.der").write_bytes(b"CFG-PRIV")
        (keys_dir / f"{pf.CONFIG_KEY_NAME}.pub.der").write_bytes(b"CFG-PUB")

        node_dir = self.tmp / "node-out"
        upd_dir = self.tmp / "upd-out"
        node_dir.mkdir()
        upd_dir.mkdir()
        boot_bytes = b"\xe9" + b"\x11" * 4095
        node_bytes = b"\xe9" + b"\x22" * 65535
        upd_bytes = b"\xe9" + b"\x33" * 65535
        (node_dir / "bootloader.bin").write_bytes(boot_bytes)
        (upd_dir / "bootloader.bin").write_bytes(boot_bytes + b"\x00")
        (node_dir / "tender-fw-node-fused.bin").write_bytes(node_bytes)
        (upd_dir / "tender-fw-updater-fused.bin").write_bytes(upd_bytes)

        # Mismatched bootloaders between node and updater must fail before signing.
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.build_batch(
                keys_dir=keys_dir,
                out_dir=self.tmp / "batch-out",
                network="mutinynet",
                vss_url="https://vss.example",
                esplora_url="https://esplora.example",
                rgs_url="https://rgs.example",
                lsp_node_id="02" + "11" * 32,
                lsp_address="lsp.example:9735",
                node_dir=node_dir,
                updater_dir=upd_dir,
            )
        self.assertIs(caught.exception.fault, pf.Fault.INPUT)

        # Matching bootloaders: verify exact multi-key sign_data, 7 separate verify_signature calls, config, assemble, strip-verify.
        (upd_dir / "bootloader.bin").write_bytes(boot_bytes)
        commands: list[list[str]] = []

        def fake_runner(*cmd, capture=True):
            argv = [str(x) for x in cmd]
            commands.append(argv)
            if argv[0] == "espsecure.py" and argv[1] == "sign_data":
                out_path = Path(argv[argv.index("--output") + 1])
                in_path = Path(argv[-1])
                out_path.write_bytes(in_path.read_bytes() + b"\xaa" * 4096)
            elif argv[0] == "cargo" and "tender-fw-config-host" in argv:
                Path(argv[argv.index("--out") + 1]).write_bytes(b"TENDERCF" + b"\x00" * (8192 - 8))
            elif len(argv) >= 4 and argv[2].endswith("release-bundle.py") and argv[3] == "assemble":
                out_dir = Path(argv[argv.index("--out") + 1])
                (out_dir / "bootloader.bin").write_bytes(Path(argv[argv.index("--bootloader") + 1]).read_bytes())
                (out_dir / "partition-table.bin").write_bytes(b"\xaa\x50" + b"\x00" * 3070)
                (out_dir / "tender-fw-node-fused.bin").write_bytes(Path(argv[argv.index("--node-bin") + 1]).read_bytes())
                (out_dir / "tender-fw-updater-fused.bin").write_bytes(Path(argv[argv.index("--updater-bin") + 1]).read_bytes())
                (out_dir / "UPDATE.BIN").write_bytes(b"TENDERUP")
            return make_completed()

        batch_path = pf.build_batch(
            keys_dir=keys_dir,
            out_dir=self.tmp / "batch-out",
            network="mutinynet",
            vss_url="https://vss.example",
            esplora_url="https://esplora.example",
            rgs_url="https://rgs.example",
            lsp_node_id="02" + "11" * 32,
            lsp_address="lsp.example:9735",
            node_dir=node_dir,
            updater_dir=upd_dir,
            git_rev="a" * 40,
            runner=fake_runner,
        )
        self.assertTrue(batch_path.is_file())
        sign_cmds = [c for c in commands if c[0] == "espsecure.py" and c[1] == "sign_data"]
        self.assertEqual(len(sign_cmds), 3)
        # Bootloader and updater each pass ONE --keyfile followed by all 3 RSA keys.
        self.assertEqual(sign_cmds[0].count("--keyfile"), 1)
        self.assertEqual(sign_cmds[1].count("--keyfile"), 1)
        verify_cmds = [c for c in commands if c[0] == "espsecure.py" and c[1] == "verify_signature"]
        self.assertEqual(len(verify_cmds), 7)
        self.assertTrue(any("strip-verify" in c for c in commands))

    def test_build_batch_support_email_wiring_and_guards(self):
        keys_dir = self.tmp / "ekeys"
        keys_dir.mkdir()
        for name in pf.SBV2_KEY_NAMES:
            (keys_dir / f"{name}.pem").write_text(f"PRIV-{name}")
            (keys_dir / f"{name}.pub").write_text(f"PUB-{name}")
        for name in ("update-fused-primary", "update-fused-backup-1"):
            (keys_dir / f"{name}.pem").write_text(f"PRIV-{name}")
            (keys_dir / f"{name}.der").write_bytes(f"PUB-{name}".encode())
        (keys_dir / f"{pf.CONFIG_KEY_NAME}.der").write_bytes(b"CFG-PRIV")
        (keys_dir / f"{pf.CONFIG_KEY_NAME}.pub.der").write_bytes(b"CFG-PUB")

        node_dir = self.tmp / "nix-node"
        upd_dir = self.tmp / "nix-upd"
        node_dir.mkdir()
        upd_dir.mkdir()
        boot_bytes = b"\xe9" + b"\x11" * 4095
        (node_dir / "bootloader.bin").write_bytes(boot_bytes)
        (upd_dir / "bootloader.bin").write_bytes(boot_bytes)
        (node_dir / "tender-fw-node-fused.bin").write_bytes(b"\xe9" + b"\x22" * 65535)
        (upd_dir / "tender-fw-updater-fused.bin").write_bytes(b"\xe9" + b"\x33" * 65535)

        # Bad email fails before touching Nix.
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.build_batch(
                keys_dir=keys_dir,
                out_dir=self.tmp / "bad-email",
                network="mutinynet",
                vss_url="https://vss.example",
                esplora_url="https://esplora.example",
                rgs_url="https://rgs.example",
                lsp_node_id="02" + "11" * 32,
                lsp_address="lsp.example:9735",
                support_email="bad email@example.com",
            )
        self.assertIs(caught.exception.fault, pf.Fault.INPUT)

        # --support-email paired with --node-dir fails closed.
        with self.assertRaises(pf.ProvisionError) as caught:
            pf.build_batch(
                keys_dir=keys_dir,
                out_dir=self.tmp / "conflict",
                network="mutinynet",
                vss_url="https://vss.example",
                esplora_url="https://esplora.example",
                rgs_url="https://rgs.example",
                lsp_node_id="02" + "11" * 32,
                lsp_address="lsp.example:9735",
                support_email="support@example.com",
                node_dir=node_dir,
                updater_dir=upd_dir,
            )
        self.assertIs(caught.exception.fault, pf.Fault.INPUT)

        nix_exprs: list[str] = []

        def nix_runner(*cmd, capture=True):
            argv = [str(x) for x in cmd]
            if argv[0] == "nix" and argv[1] == "config":
                return make_completed("x86_64-linux\n")
            if argv[0] == "nix" and argv[1] == "build":
                expr = argv[argv.index("--expr") + 1]
                nix_exprs.append(expr)
                return make_completed(f"{node_dir if 'mkFusedNode' in expr else upd_dir}\n")
            if argv[0] == "espsecure.py" and argv[1] == "sign_data":
                out_path = Path(argv[argv.index("--output") + 1])
                out_path.write_bytes(Path(argv[-1]).read_bytes() + b"\xaa" * 4096)
            elif argv[0] == "cargo" and "tender-fw-config-host" in argv:
                Path(argv[argv.index("--out") + 1]).write_bytes(b"TENDERCF" + b"\x00" * (8192 - 8))
            elif len(argv) >= 4 and argv[2].endswith("release-bundle.py") and argv[3] == "assemble":
                out_dir = Path(argv[argv.index("--out") + 1])
                (out_dir / "bootloader.bin").write_bytes(Path(argv[argv.index("--bootloader") + 1]).read_bytes())
                (out_dir / "partition-table.bin").write_bytes(b"\xaa\x50" + b"\x00" * 3070)
                (out_dir / "tender-fw-node-fused.bin").write_bytes(Path(argv[argv.index("--node-bin") + 1]).read_bytes())
                (out_dir / "tender-fw-updater-fused.bin").write_bytes(Path(argv[argv.index("--updater-bin") + 1]).read_bytes())
                (out_dir / "UPDATE.BIN").write_bytes(b"TENDERUP")
            return make_completed()

        pf.build_batch(
            keys_dir=keys_dir,
            out_dir=self.tmp / "with-email",
            network="mutinynet",
            vss_url="https://vss.example",
            esplora_url="https://esplora.example",
            rgs_url="https://rgs.example",
            lsp_node_id="02" + "11" * 32,
            lsp_address="lsp.example:9735",
            support_email="support@example.com",
            git_rev="a" * 40,
            runner=nix_runner,
        )
        node_expr = next(e for e in nix_exprs if "mkFusedNode" in e)
        self.assertIn('supportEmail = "support@example.com";', node_expr)

        nix_exprs.clear()
        pf.build_batch(
            keys_dir=keys_dir,
            out_dir=self.tmp / "without-email",
            network="mutinynet",
            vss_url="https://vss.example",
            esplora_url="https://esplora.example",
            rgs_url="https://rgs.example",
            lsp_node_id="02" + "11" * 32,
            lsp_address="lsp.example:9735",
            git_rev="a" * 40,
            runner=nix_runner,
        )
        node_expr_none = next(e for e in nix_exprs if "mkFusedNode" in e)
        self.assertNotIn("supportEmail", node_expr_none)


if __name__ == "__main__":
    unittest.main()
