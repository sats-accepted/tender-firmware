#!/usr/bin/env python3
"""Spec 04, Fused factory provisioning and USB refusal gates: unit and mocked CLI tests for check-unfused-board.py."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("check_unfused_board", ROOT / "scripts/check-unfused-board.py")
assert spec is not None and spec.loader is not None
cub = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = cub
spec.loader.exec_module(cub)

UNFUSED_OUTPUT = """\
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


def completed(stdout: str = "", stderr: str = "", returncode: int = 0) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(args=[], returncode=returncode, stdout=stdout, stderr=stderr)


class ParseAndAssert(unittest.TestCase):
    def test_unfused_board_passes(self):
        info = cub.parse_security_info(UNFUSED_OUTPUT)
        self.assertEqual(info.flags, 0)
        self.assertFalse(info.secure_boot_enabled)
        self.assertFalse(info.flash_encryption_enabled)
        self.assertEqual(info.spi_boot_crypt_cnt, 0)
        cub.assert_unfused(info)

    def test_missing_or_malformed_fields_fail_closed(self):
        bad_outputs = [
            "",
            "Flags: 0x00000000 (0b0)\nSecure Boot: Disabled\n",
            UNFUSED_OUTPUT.replace("Flags: 0x00000000 (0b0)", "Flags: invalid"),
            UNFUSED_OUTPUT.replace("Secure Boot: Disabled", "Secure Boot: Unknown"),
            UNFUSED_OUTPUT.replace("Flash Encryption: Disabled", ""),
            UNFUSED_OUTPUT.replace("SPI Boot Crypt Count (SPI_BOOT_CRYPT_CNT): 0x0", ""),
        ]
        for text in bad_outputs:
            with self.assertRaises(cub.BoardCheckError) as caught:
                cub.parse_security_info(text)
            self.assertIs(caught.exception.fault, cub.Fault.UNREADABLE)
            self.assertEqual(str(caught.exception), cub.UNREADABLE_MESSAGE)

    def test_fused_indicators_refuse_with_plain_english_message(self):
        cases = [
            ("Secure Boot Enabled", UNFUSED_OUTPUT.replace("Secure Boot: Disabled", "Secure Boot: Enabled")),
            (
                "Flash Encryption Enabled",
                UNFUSED_OUTPUT.replace("Flash Encryption: Disabled", "Flash Encryption: Enabled"),
            ),
            (
                "SPI_BOOT_CRYPT_CNT non-zero (even popcount 0x3)",
                UNFUSED_OUTPUT.replace("SPI_BOOT_CRYPT_CNT): 0x0", "SPI_BOOT_CRYPT_CNT): 0x3"),
            ),
            (
                "SPI_BOOT_CRYPT_CNT saturated (0x7)",
                UNFUSED_OUTPUT.replace("SPI_BOOT_CRYPT_CNT): 0x0", "SPI_BOOT_CRYPT_CNT): 0x7"),
            ),
            (
                "Security Download Mode flags (0x5)",
                UNFUSED_OUTPUT.replace("Flags: 0x00000000 (0b0)", "Flags: 0x00000005 (0b101)"),
            ),
            (
                "Any non-zero flags (0x80)",
                UNFUSED_OUTPUT.replace("Flags: 0x00000000 (0b0)", "Flags: 0x00000080 (0b10000000)"),
            ),
        ]
        for label, text in cases:
            info = cub.parse_security_info(text)
            with self.assertRaises(cub.BoardCheckError, msg=label) as caught:
                cub.assert_unfused(info)
            self.assertIs(caught.exception.fault, cub.Fault.FUSED_DEVICE)
            self.assertEqual(str(caught.exception), cub.FUSED_DEVICE_MESSAGE)


class CliBehavior(unittest.TestCase):
    def test_main_passes_no_stub_and_succeeds_on_unfused_board(self):
        seen = []

        def fake_runner(*cmd):
            seen.append(cmd)
            return completed(stdout=UNFUSED_OUTPUT)

        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rc = cub.main(["--port", "/dev/ttyFAKE"], runner=fake_runner)
        self.assertEqual(rc, 0)
        self.assertEqual(err.getvalue(), "")
        self.assertEqual(
            seen,
            [
                (
                    "esptool.py",
                    "--chip",
                    "esp32p4",
                    "--port",
                    "/dev/ttyFAKE",
                    "--no-stub",
                    "--after",
                    "no_reset",
                    "get_security_info",
                )
            ],
        )

    def test_main_refuses_fused_board_with_exact_plain_english_message(self):
        fused_output = (
            UNFUSED_OUTPUT.replace("Flags: 0x00000000 (0b0)", "Flags: 0x00000005 (0b101)")
            .replace("Secure Boot: Disabled", "Secure Boot: Enabled")
            .replace("Flash Encryption: Disabled", "Flash Encryption: Enabled")
            .replace("SPI_BOOT_CRYPT_CNT): 0x0", "SPI_BOOT_CRYPT_CNT): 0x7")
        )
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rc = cub.main(["--port", "/dev/ttyFAKE"], runner=lambda *_cmd: completed(stdout=fused_output))
        self.assertEqual(rc, 1)
        self.assertEqual(err.getvalue().strip(), cub.FUSED_DEVICE_MESSAGE)

    def test_main_fails_closed_when_esptool_fails_or_is_missing(self):
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rc = cub.main(
                ["--port", "/dev/ttyFAKE"],
                runner=lambda *_cmd: completed(stderr="A fatal error occurred: Failed to connect", returncode=2),
            )
        self.assertEqual(rc, 1)
        self.assertIn(cub.CONNECT_FAILED_MESSAGE, err.getvalue())
        self.assertIn("Failed to connect", err.getvalue())

        def missing_runner(*_cmd):
            raise cub.BoardCheckError(cub.Fault.TOOL, cub.TOOL_MISSING_MESSAGE, "esptool.py not found")

        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rc = cub.main(["--port", "/dev/ttyFAKE"], runner=missing_runner)
        self.assertEqual(rc, 1)
        self.assertIn(cub.TOOL_MISSING_MESSAGE, err.getvalue())


if __name__ == "__main__":
    unittest.main()
