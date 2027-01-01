#!/usr/bin/env python3
"""Spec 04, Fused factory provisioning and USB refusal gates: refuses factory-locked boards before USB writes."""

from __future__ import annotations

import argparse
import dataclasses
import enum
import re
import subprocess
import sys
from collections.abc import Callable

CHIP = "esp32p4"
FUSED_DEVICE_MESSAGE = (
    "This device is factory-locked and cannot be reflashed over USB. Use a microSD update instead."
)
UNREADABLE_MESSAGE = (
    "Could not verify whether this device is factory-locked; nothing was written. "
    "If this is a factory-locked till, use a microSD update (TENDER/UPDATE.BIN) instead."
)
TOOL_MISSING_MESSAGE = (
    "Could not run esptool.py; nothing was written. "
    "Enter nix develop or check that esptool.py is on PATH."
)
CONNECT_FAILED_MESSAGE = (
    "Could not connect to read device security info; nothing was written. "
    "Check the port and cable, or if this is a factory-locked till, "
    "use a microSD update (TENDER/UPDATE.BIN) instead."
)


class Fault(enum.Enum):
    FUSED_DEVICE = "factory-locked device"
    TOOL = "security info probe failed"
    UNREADABLE = "unreadable security info"


class BoardCheckError(Exception):
    def __init__(self, fault: Fault, message: str, detail: str = ""):
        super().__init__(message)
        self.fault = fault
        self.detail = detail


@dataclasses.dataclass(frozen=True)
class SecurityInfo:
    flags: int
    secure_boot_enabled: bool
    flash_encryption_enabled: bool
    spi_boot_crypt_cnt: int


# Pure core


def parse_security_info(text: str) -> SecurityInfo:
    """Parses `esptool.py --no-stub get_security_info` output; fails closed on missing or malformed fields."""
    flags_match = re.search(r"^Flags:\s*(0x[0-9a-fA-F]+)(?:\s+\(0b[01]+\))?\s*$", text, re.MULTILINE)
    sb_match = re.search(r"^Secure Boot:\s*(Enabled|Disabled)\s*$", text, re.MULTILINE)
    fe_match = re.search(r"^Flash Encryption:\s*(Enabled|Disabled)\s*$", text, re.MULTILINE)
    cnt_match = re.search(
        r"^(?:SPI Boot Crypt Count \(SPI_BOOT_CRYPT_CNT\)|Flash Crypt Count \(FLASH_CRYPT_CNT\)):"
        r"\s*(0x[0-9a-fA-F]+|[0-9]+)\s*$",
        text,
        re.MULTILINE,
    )
    if not (flags_match and sb_match and fe_match and cnt_match):
        raise BoardCheckError(
            Fault.UNREADABLE,
            UNREADABLE_MESSAGE,
            "missing Flags, Secure Boot, Flash Encryption, or SPI_BOOT_CRYPT_CNT in get_security_info output",
        )
    return SecurityInfo(
        flags=int(flags_match.group(1), 16),
        secure_boot_enabled=(sb_match.group(1) == "Enabled"),
        flash_encryption_enabled=(fe_match.group(1) == "Enabled"),
        spi_boot_crypt_cnt=int(cnt_match.group(1), 0),
    )


def assert_unfused(info: SecurityInfo) -> None:
    """Refuses any board with Secure Boot, Flash Encryption, non-zero crypt count, or security flags set."""
    if (
        info.secure_boot_enabled
        or info.flash_encryption_enabled
        or info.spi_boot_crypt_cnt != 0
        or info.flags != 0
    ):
        raise BoardCheckError(
            Fault.FUSED_DEVICE,
            FUSED_DEVICE_MESSAGE,
            f"flags=0x{info.flags:x}, secure_boot={info.secure_boot_enabled}, "
            f"flash_encryption={info.flash_encryption_enabled}, "
            f"spi_boot_crypt_cnt=0x{info.spi_boot_crypt_cnt:x}",
        )


# Effectful shell

Runner = Callable[..., subprocess.CompletedProcess[str]]


def run_esptool(*command: str) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(list(command), capture_output=True, text=True, errors="replace")
    except OSError as cause:
        raise BoardCheckError(Fault.TOOL, TOOL_MISSING_MESSAGE, f"{' '.join(command)}: {cause}") from cause


def check_port(port: str, *, runner: Runner = run_esptool) -> SecurityInfo:
    cmd = (
        "esptool.py",
        "--chip",
        CHIP,
        "--port",
        port,
        "--no-stub",
        "--after",
        "no_reset",
        "get_security_info",
    )
    done = runner(*cmd)
    if done.returncode != 0:
        combined = ((done.stderr or "") + (done.stdout or "")).strip()
        raise BoardCheckError(
            Fault.TOOL,
            CONNECT_FAILED_MESSAGE,
            f"{' '.join(cmd)} exited {done.returncode}: {combined}",
        )
    info = parse_security_info(done.stdout or "")
    assert_unfused(info)
    return info


def parser() -> argparse.ArgumentParser:
    top = argparse.ArgumentParser(description=__doc__)
    top.add_argument("--port", required=True, help="Serial port device path (e.g. /dev/ttyACM0)")
    return top


def main(argv: list[str], *, runner: Runner = run_esptool) -> int:
    args = parser().parse_args(argv)
    try:
        check_port(args.port, runner=runner)
    except BoardCheckError as error:
        print(str(error), file=sys.stderr)
        if error.fault is not Fault.FUSED_DEVICE and error.detail:
            print(f"check-unfused-board: {error.detail}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
