#!/usr/bin/env python3
"""Spec 04, Dual profiles: opt-in local CLI for maintainer fused-unit provisioning.

Never invokes eFuse write commands; first-boot fusing is performed strictly by the
signed Release bootloader on the unit after pre-burn flash read-back verification.
"""

from __future__ import annotations

import argparse
import dataclasses
import enum
import hashlib
import json
import os
import re
import select
import subprocess
import sys
import tempfile
import termios
import time
from collections.abc import Callable, Iterator, Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PARTITIONS_SECURE = ROOT / "platforms/esp32p4/partitions-secure.csv"
CHIP = "esp32p4"
ALLOWED_FUSED_NETWORKS = ("mutinynet", "bitcoin")
SUPPORT_EMAIL_MAX = 64
DEFAULT_BAUD = 2000000
CONSOLE_BAUD = 115200
DEFAULT_BOOT_TIMEOUT_S = 300

# Spec 04, Fused partition layout (platforms/esp32p4/partitions-secure.csv)
FLASH_REGIONS: tuple[tuple[str, int, int], ...] = (
    ("bootloader.bin", 0x2000, 0xE000),
    ("partition-table.bin", 0x10000, 0x1000),
    ("tender-fw-node-fused.bin", 0x20000, 0xDE0000),
    ("config.bin", 0xEFC000, 0x2000),
    ("tender-fw-updater-fused.bin", 0xF00000, 0x100000),
)
ERASE_REGIONS: tuple[tuple[str, int, int], ...] = (
    ("nvs_keys", 0x11000, 0x1000),
    ("nvs", 0x12000, 0x6000),
    ("freshness", 0xEDC000, 0x20000),
    ("otadata", 0xEFE000, 0x2000),
)

SBV2_KEY_NAMES = ("sbv2-primary", "sbv2-backup-1", "sbv2-backup-2")
UPDATE_KEY_PREFIX = "update-fused"
CONFIG_KEY_NAME = "config-fused-primary"
EXPECTED_WAFER_MAJOR = 1
EXPECTED_WAFER_MINOR = 3

# Exact firmware & bootloader UART markers (spec 04, Factory provisioning)
BOOT1_SBV2_MARKER = "Secure boot permanently enabled"
BOOT1_FE_MARKER = "Flash encryption completed"
BOOT_RELEASE_MARKER = "Flash encryption mode is RELEASE"
BOOT2_UPDATER_MARKER = "tender-fw updater"
BOOT2_NO_CARD_MARKER = "not installed: reading the card"
BOOT3_TRIAL_VALID_MARKER = "marked this image valid"
FATAL_UART_MARKERS = (
    "Flash encryption mode is DEVELOPMENT",
    "Guru Meditation Error",
    "assert failed",
    "invalid header",
    "secure boot verification failed",
    "NVS init failed",
    "reading the version floor",
    "which holds the version floor",
    "halted:",
)


class Fault(enum.Enum):
    BATCH = "invalid batch"
    BOOT_FAILED = "boot verification failed"
    CHIP_STATE = "chip is not an unfused ESP32-P4 v1.3"
    CONFIRMATION = "permanent eFuse confirmation required"
    EXISTS = "file already exists"
    INPUT = "bad input"
    READBACK = "pre-burn flash read-back mismatch"
    TOOL = "tool failed"


class ProvisionError(Exception):
    def __init__(self, fault: Fault, subject: str, detail: str):
        super().__init__(f"{fault.value}: {subject}: {detail}")
        self.fault, self.subject, self.detail = fault, subject, detail


@dataclasses.dataclass(frozen=True)
class SecurityInfo:
    flags: int
    secure_boot_enabled: bool
    flash_encryption_enabled: bool
    spi_boot_crypt_cnt: int


@dataclasses.dataclass(frozen=True)
class BatchRegion:
    file: str
    offset: int
    size: int
    sha256: str


class WatchPhase(enum.Enum):
    BOOT1_ENCRYPT = "boot 1 (first-boot Secure Boot + Flash Encryption)"
    BOOT2_UPDATER = "boot 2 (factory updater in Release mode)"
    BOOT3_NODE = "boot 3 (node rollback trial in Release mode)"
    DONE = "done"


# Pure domain functions


def check_support_email(email: str) -> None:
    """Validates an ASCII support email; cross-checked by scripts/support-email-vectors.txt."""
    raw = email.encode("utf-8")
    if not raw or len(raw) > SUPPORT_EMAIL_MAX:
        raise ProvisionError(Fault.INPUT, "--support-email", f"must be 1 to {SUPPORT_EMAIL_MAX} ASCII bytes")
    if not all(0x21 <= b <= 0x7E for b in raw):
        raise ProvisionError(Fault.INPUT, "--support-email", "must contain printable ASCII without spaces")
    if email.count("@") != 1:
        raise ProvisionError(Fault.INPUT, "--support-email", "must contain exactly one '@'")
    local, domain = email.split("@", 1)
    if (
        not local
        or local.startswith(".")
        or local.endswith(".")
        or ".." in local
        or not re.fullmatch(r"[A-Za-z0-9._+-]+", local)
    ):
        raise ProvisionError(Fault.INPUT, "--support-email", "invalid local part")
    labels = domain.split(".")
    if len(labels) < 2:
        raise ProvisionError(Fault.INPUT, "--support-email", "domain must have at least two labels")
    for label in labels:
        if not (1 <= len(label) <= 63) or not re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?", label):
            raise ProvisionError(Fault.INPUT, "--support-email", "invalid domain label")
    if len(labels[-1]) < 2 or not re.fullmatch(r"[A-Za-z]+", labels[-1]):
        raise ProvisionError(Fault.INPUT, "--support-email", "domain TLD must be at least two ASCII letters")


def parse_security_info(text: str) -> SecurityInfo:
    """Parses `esptool.py --no-stub get_security_info` output; fails closed on missing fields."""
    flags_match = re.search(r"^Flags:\s*(0x[0-9a-fA-F]+)", text, re.MULTILINE)
    sb_match = re.search(r"^Secure Boot:\s*(Enabled|Disabled)\s*$", text, re.MULTILINE)
    fe_match = re.search(r"^Flash Encryption:\s*(Enabled|Disabled)\s*$", text, re.MULTILINE)
    cnt_match = re.search(
        r"^(?:SPI Boot Crypt Count \(SPI_BOOT_CRYPT_CNT\)|Flash Crypt Count \(FLASH_CRYPT_CNT\)):\s*(0x[0-9a-fA-F]+|[0-9]+)\s*$",
        text,
        re.MULTILINE,
    )
    if not (flags_match and sb_match and fe_match and cnt_match):
        raise ProvisionError(
            Fault.CHIP_STATE,
            "get_security_info",
            "could not parse Flags, Secure Boot, Flash Encryption, and SPI_BOOT_CRYPT_CNT",
        )
    return SecurityInfo(
        flags=int(flags_match.group(1), 16),
        secure_boot_enabled=(sb_match.group(1) == "Enabled"),
        flash_encryption_enabled=(fe_match.group(1) == "Enabled"),
        spi_boot_crypt_cnt=int(cnt_match.group(1), 0),
    )


def _is_zero_key_block(value: object) -> bool:
    if isinstance(value, int):
        return value == 0
    if isinstance(value, str):
        cleaned = value.replace(" ", "").replace(":", "")
        return bool(cleaned) and set(cleaned) == {"0"}
    return False


def check_unfused_chip(efuse_json: dict, sec_info: SecurityInfo) -> None:
    """Fails closed unless the target is a completely unfused ESP32-P4 v1.3."""
    if sec_info.secure_boot_enabled or sec_info.flash_encryption_enabled or sec_info.spi_boot_crypt_cnt != 0:
        raise ProvisionError(
            Fault.CHIP_STATE,
            "security info",
            f"secure_boot={sec_info.secure_boot_enabled}, flash_enc={sec_info.flash_encryption_enabled}, "
            f"spi_boot_crypt_cnt=0x{sec_info.spi_boot_crypt_cnt:x}",
        )
    if sec_info.flags != 0:
        raise ProvisionError(
            Fault.CHIP_STATE,
            "security flags",
            f"expected 0x0, got 0x{sec_info.flags:x}",
        )

    def field(name: str) -> dict:
        entry = efuse_json.get(name)
        if not isinstance(entry, dict) or "value" not in entry:
            raise ProvisionError(Fault.CHIP_STATE, name, "missing from espefuse JSON summary")
        return entry

    major = field("WAFER_VERSION_MAJOR")["value"]
    minor = field("WAFER_VERSION_MINOR")["value"]
    if major != EXPECTED_WAFER_MAJOR or minor != EXPECTED_WAFER_MINOR:
        raise ProvisionError(
            Fault.CHIP_STATE,
            "wafer revision",
            f"got v{major}.{minor}, expected v{EXPECTED_WAFER_MAJOR}.{EXPECTED_WAFER_MINOR}",
        )

    for bool_name in ("SECURE_BOOT_EN", "DIS_DOWNLOAD_MODE", "ENABLE_SECURITY_DOWNLOAD"):
        val = field(bool_name)["value"]
        if val not in (False, 0, "False"):
            raise ProvisionError(Fault.CHIP_STATE, bool_name, f"already set ({val!r})")

    crypt_val = field("SPI_BOOT_CRYPT_CNT")["value"]
    if crypt_val not in (0, "Disable"):
        raise ProvisionError(Fault.CHIP_STATE, "SPI_BOOT_CRYPT_CNT", f"not disabled ({crypt_val!r})")

    for i in range(6):
        purpose = field(f"KEY_PURPOSE_{i}")
        if purpose["value"] not in (0, "USER") or not purpose.get("writeable", False):
            raise ProvisionError(Fault.CHIP_STATE, f"KEY_PURPOSE_{i}", f"not unused/writeable ({purpose!r})")
        block = field(f"BLOCK_KEY{i}")
        if not block.get("readable", False) or not block.get("writeable", False):
            raise ProvisionError(Fault.CHIP_STATE, f"BLOCK_KEY{i}", f"read/write protected ({block!r})")
        if not _is_zero_key_block(block["value"]):
            raise ProvisionError(Fault.CHIP_STATE, f"BLOCK_KEY{i}", "non-zero key material already burned")


def validate_batch(batch_dir: Path) -> list[BatchRegion]:
    batch_path = batch_dir / "batch.json"
    try:
        batch = json.loads(batch_path.read_text())
    except (OSError, ValueError) as cause:
        raise ProvisionError(Fault.BATCH, str(batch_path), str(cause)) from cause

    if batch.get("schema_version") != 1 or batch.get("profile") != "fused":
        raise ProvisionError(Fault.BATCH, str(batch_path), "expected schema_version=1 and profile='fused'")
    if batch.get("network") not in ALLOWED_FUSED_NETWORKS:
        raise ProvisionError(
            Fault.BATCH,
            str(batch_path),
            f"network {batch.get('network')!r} is not allowed on fused hardware (allowed: {', '.join(ALLOWED_FUSED_NETWORKS)})",
        )

    raw_regions = batch.get("flash_regions")
    if not isinstance(raw_regions, list) or len(raw_regions) != len(FLASH_REGIONS):
        raise ProvisionError(Fault.BATCH, str(batch_path), "unexpected flash_regions count")

    regions: list[BatchRegion] = []
    for (exp_file, exp_offset, exp_limit), entry in zip(FLASH_REGIONS, raw_regions):
        try:
            file = entry["file"]
            offset = int(entry["offset"], 0)
            size = int(entry["size"])
            sha256 = entry["sha256"]
        except (KeyError, TypeError, ValueError) as cause:
            raise ProvisionError(Fault.BATCH, exp_file, repr(cause)) from cause
        if file != exp_file or offset != exp_offset:
            raise ProvisionError(Fault.BATCH, exp_file, f"got ({file}, 0x{offset:X}), expected ({exp_file}, 0x{exp_offset:X})")
        path = batch_dir / file
        try:
            data = path.read_bytes()
        except OSError as cause:
            raise ProvisionError(Fault.BATCH, file, str(cause)) from cause
        if len(data) != size or len(data) == 0 or len(data) > exp_limit:
            raise ProvisionError(Fault.BATCH, file, f"size {len(data)} B (manifest {size} B, limit {exp_limit} B)")
        actual_sha = hashlib.sha256(data).hexdigest()
        if actual_sha != sha256:
            raise ProvisionError(Fault.BATCH, file, f"SHA-256 mismatch: file {actual_sha}, batch.json {sha256}")
        regions.append(BatchRegion(file=file, offset=offset, size=size, sha256=sha256))
    return regions


class BootWatcher:
    """Pure state machine verifying Boot 1 (encrypt), Boot 2 (updater), and Boot 3 (node trial)."""

    def __init__(self) -> None:
        self.phase = WatchPhase.BOOT1_ENCRYPT
        self._b1_sbv2 = False
        self._b1_fe = False
        self._b2_release = False
        self._b2_updater = False
        self._b2_no_card = False
        self._b3_release = False
        self._b3_valid = False

    def feed(self, line: str) -> WatchPhase:
        if self.phase is WatchPhase.DONE:
            return self.phase
        for fatal in FATAL_UART_MARKERS:
            if fatal in line:
                raise ProvisionError(Fault.BOOT_FAILED, self.phase.value, f"fatal UART line: {line.strip()}")

        if self.phase is WatchPhase.BOOT1_ENCRYPT:
            if BOOT1_SBV2_MARKER in line:
                self._b1_sbv2 = True
            if BOOT1_FE_MARKER in line:
                self._b1_fe = True
            if self._b1_sbv2 and self._b1_fe:
                self.phase = WatchPhase.BOOT2_UPDATER
        elif self.phase is WatchPhase.BOOT2_UPDATER:
            if BOOT_RELEASE_MARKER in line:
                self._b2_release = True
            if BOOT2_UPDATER_MARKER in line:
                self._b2_updater = True
            if BOOT2_NO_CARD_MARKER in line:
                self._b2_no_card = True
            if self._b2_release and self._b2_updater and self._b2_no_card:
                self.phase = WatchPhase.BOOT3_NODE
        elif self.phase is WatchPhase.BOOT3_NODE:
            if BOOT_RELEASE_MARKER in line:
                self._b3_release = True
            if BOOT3_TRIAL_VALID_MARKER in line:
                self._b3_valid = True
            if self._b3_release and self._b3_valid:
                self.phase = WatchPhase.DONE
        return self.phase


def verify_readback_bytes(
    written: Sequence[tuple[BatchRegion, bytes]],
    erased: Sequence[tuple[str, bytes]],
) -> None:
    """Checks pre-burn plaintext read-back parity and 0xFF erasure before triggering Boot 1."""
    for region, actual in written:
        if len(actual) != region.size:
            raise ProvisionError(
                Fault.READBACK,
                region.file,
                f"read {len(actual)} B, expected {region.size} B",
            )
        actual_sha = hashlib.sha256(actual).hexdigest()
        if actual_sha != region.sha256:
            raise ProvisionError(
                Fault.READBACK,
                region.file,
                f"flash SHA-256 {actual_sha} != expected {region.sha256}",
            )
    for name, data in erased:
        if not data or any(byte != 0xFF for byte in data):
            non_ff = sum(1 for byte in data if byte != 0xFF)
            raise ProvisionError(
                Fault.READBACK,
                name,
                f"partition is not erased ({non_ff} of {len(data)} bytes != 0xFF)",
            )


# Effectful shell


Runner = Callable[..., subprocess.CompletedProcess[str]]


def run_cmd(*command: str | Path, capture: bool = True) -> subprocess.CompletedProcess[str]:
    argv = [str(part) for part in command]
    try:
        done = subprocess.run(argv, capture_output=capture, text=True, errors="replace")
    except OSError as cause:
        raise ProvisionError(Fault.TOOL, " ".join(argv), str(cause)) from cause
    if done.returncode != 0:
        detail = f"exit {done.returncode}: {((done.stderr or '') + (done.stdout or '')).strip()}"
        raise ProvisionError(Fault.TOOL, " ".join(argv), detail)
    return done


def _chmod_private(path: Path) -> None:
    os.chmod(path, 0o600)


def init_keys(out_dir: Path, *, backup_update_keys: int = 1, runner: Runner = run_cmd) -> list[Path]:
    if backup_update_keys not in (1, 2):
        raise ProvisionError(Fault.INPUT, "--backup-update-keys", "must be 1 or 2")
    out_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(out_dir, 0o700)

    update_names = [f"{UPDATE_KEY_PREFIX}-primary"] + [
        f"{UPDATE_KEY_PREFIX}-backup-{i}" for i in range(1, backup_update_keys + 1)
    ]
    planned: list[Path] = []
    for name in SBV2_KEY_NAMES:
        planned.extend([out_dir / f"{name}.pem", out_dir / f"{name}.pub"])
    for name in update_names:
        planned.extend([out_dir / f"{name}.pem", out_dir / f"{name}.der"])
    planned.extend(
        [
            out_dir / f"{CONFIG_KEY_NAME}.pem",
            out_dir / f"{CONFIG_KEY_NAME}.der",
            out_dir / f"{CONFIG_KEY_NAME}.pub.der",
        ]
    )
    for path in planned:
        if path.exists():
            raise ProvisionError(Fault.EXISTS, str(path), "refusing to overwrite existing offline key material")

    for name in SBV2_KEY_NAMES:
        priv, pub = out_dir / f"{name}.pem", out_dir / f"{name}.pub"
        runner("espsecure.py", "generate_signing_key", "--version", "2", "--scheme", "rsa3072", priv)
        _chmod_private(priv)
        runner("openssl", "pkey", "-in", priv, "-pubout", "-out", pub)

    for name in update_names:
        priv, pub = out_dir / f"{name}.pem", out_dir / f"{name}.der"
        runner("openssl", "genpkey", "-algorithm", "SLH-DSA-SHA2-128s", "-out", priv)
        _chmod_private(priv)
        runner("openssl", "pkey", "-in", priv, "-pubout", "-outform", "DER", "-out", pub)

    cfg_pem = out_dir / f"{CONFIG_KEY_NAME}.pem"
    cfg_der = out_dir / f"{CONFIG_KEY_NAME}.der"
    cfg_pub = out_dir / f"{CONFIG_KEY_NAME}.pub.der"
    runner("openssl", "genpkey", "-algorithm", "ED25519", "-out", cfg_pem)
    _chmod_private(cfg_pem)
    runner("openssl", "pkey", "-in", cfg_pem, "-outform", "DER", "-out", cfg_der)
    _chmod_private(cfg_der)
    runner("openssl", "pkey", "-in", cfg_pem, "-pubout", "-outform", "DER", "-out", cfg_pub)
    return planned


def _discover_update_pub_keys(keys_dir: Path) -> list[Path]:
    found = [keys_dir / f"{UPDATE_KEY_PREFIX}-primary.der"]
    for i in (1, 2):
        candidate = keys_dir / f"{UPDATE_KEY_PREFIX}-backup-{i}.der"
        if candidate.is_file():
            found.append(candidate)
    if len(found) < 2 or not all(p.is_file() for p in found):
        raise ProvisionError(Fault.INPUT, str(keys_dir), "missing fused SLH-DSA public keys (need primary + 1-2 backups)")
    return found


def _build_nix_fused(
    attr: str,
    arg_name: str,
    key_paths: Sequence[Path],
    runner: Runner,
    *,
    support_email: str | None = None,
) -> Path:
    resolved = [p.resolve() for p in key_paths]
    for p in resolved:
        if any(ch.isspace() for ch in str(p)):
            raise ProvisionError(Fault.INPUT, str(p), "key path must not contain whitespace for Nix evaluation")
    system = runner("nix", "config", "show", "system").stdout.strip()
    nix_keys = " ".join(str(p) for p in resolved)
    args = [f"{arg_name} = [ {nix_keys} ];"]
    if support_email is not None:
        args.append(f"supportEmail = {json.dumps(support_email)};")
    expr = f'(builtins.getFlake "path:{ROOT}").lib.{system}.{attr} {{ {" ".join(args)} }}'
    out = runner("nix", "build", "--no-link", "--print-out-paths", "--impure", "--expr", expr).stdout.strip()
    result = Path(out.splitlines()[-1])
    if not result.is_dir():
        raise ProvisionError(Fault.TOOL, attr, f"nix build output directory missing: {result}")
    return result


def build_batch(
    *,
    keys_dir: Path,
    out_dir: Path,
    network: str,
    vss_url: str,
    esplora_url: str,
    rgs_url: str,
    lsp_node_id: str,
    lsp_address: str,
    support_email: str | None = None,
    node_dir: Path | None = None,
    updater_dir: Path | None = None,
    git_rev: str | None = None,
    runner: Runner = run_cmd,
) -> Path:
    if network not in ALLOWED_FUSED_NETWORKS:
        raise ProvisionError(
            Fault.INPUT,
            "--network",
            f"network {network!r} is not allowed on fused hardware (allowed: {', '.join(ALLOWED_FUSED_NETWORKS)})",
        )
    if support_email is not None:
        check_support_email(support_email)
        if node_dir is not None:
            raise ProvisionError(
                Fault.INPUT,
                "--support-email",
                "cannot be combined with --node-dir (bake TENDER_FW_SUPPORT_EMAIL into the prebuilt node instead)",
            )

    sbv2_privs = [keys_dir / f"{name}.pem" for name in SBV2_KEY_NAMES]
    sbv2_pubs = [keys_dir / f"{name}.pub" for name in SBV2_KEY_NAMES]
    update_priv = keys_dir / f"{UPDATE_KEY_PREFIX}-primary.pem"
    update_pubs = _discover_update_pub_keys(keys_dir)
    cfg_priv = keys_dir / f"{CONFIG_KEY_NAME}.der"
    cfg_pub = keys_dir / f"{CONFIG_KEY_NAME}.pub.der"
    for required in (*sbv2_privs, *sbv2_pubs, update_priv, *update_pubs, cfg_priv, cfg_pub):
        if not required.is_file():
            raise ProvisionError(Fault.INPUT, str(required), "missing required key file")

    if node_dir is None:
        node_dir = _build_nix_fused("mkFusedNode", "configKeys", [cfg_pub], runner, support_email=support_email)
    if updater_dir is None:
        updater_dir = _build_nix_fused("mkFusedUpdater", "updateKeys", update_pubs, runner)

    unsigned_boot = node_dir / "bootloader.bin"
    unsigned_updater_boot = updater_dir / "bootloader.bin"
    unsigned_node = node_dir / "tender-fw-node-fused.bin"
    unsigned_updater = updater_dir / "tender-fw-updater-fused.bin"
    for required in (unsigned_boot, unsigned_node, unsigned_updater):
        if not required.is_file():
            raise ProvisionError(Fault.INPUT, str(required), "missing unsigned fused binary")
    if unsigned_updater_boot.is_file() and unsigned_boot.read_bytes() != unsigned_updater_boot.read_bytes():
        raise ProvisionError(
            Fault.INPUT,
            "bootloader.bin",
            f"node ({unsigned_boot}) and updater ({unsigned_updater_boot}) bootloaders differ",
        )

    out_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        signed_boot = tmp_dir / "bootloader.bin"
        signed_updater = tmp_dir / "tender-fw-updater-fused.bin"
        signed_node = tmp_dir / "tender-fw-node-fused.bin"

        # Single --keyfile flag with all 3 RSA-3072 keys (espsecure.py v4.9.0 nargs='+').
        runner("espsecure.py", "sign_data", "--version", "2", "--keyfile", *sbv2_privs, "--output", signed_boot, unsigned_boot)
        runner(
            "espsecure.py", "sign_data", "--version", "2", "--keyfile", *sbv2_privs,
            "--output", signed_updater, unsigned_updater,
        )  # fmt: skip
        runner("espsecure.py", "sign_data", "--version", "2", "--keyfile", sbv2_privs[0], "--output", signed_node, unsigned_node)

        for pub in sbv2_pubs:
            runner("espsecure.py", "verify_signature", "--version", "2", "--keyfile", pub, signed_boot)
            runner("espsecure.py", "verify_signature", "--version", "2", "--keyfile", pub, signed_updater)
        runner("espsecure.py", "verify_signature", "--version", "2", "--keyfile", sbv2_pubs[0], signed_node)

        config_bin = out_dir / "config.bin"
        runner(
            "cargo", "run", "-q", "-p", "tender-fw-config-host", "--",
            "--network", network,
            "--out", config_bin,
            "--sign-key", cfg_priv,
            "--vss-url", vss_url,
            "--esplora-url", esplora_url,
            "--rgs-url", rgs_url,
            "--lsp-node-id", lsp_node_id,
            "--lsp-address", lsp_address,
        )  # fmt: skip

        assemble_cmd: list[str | Path] = [
            sys.executable, "-B", ROOT / "scripts/release-bundle.py", "assemble", "--fused",
            "--out", out_dir,
            "--partitions", PARTITIONS_SECURE,
            "--bootloader", signed_boot,
            "--node-bin", signed_node,
            "--updater-bin", signed_updater,
            "--sign-key", update_priv,
        ]
        for key in update_pubs:
            assemble_cmd.extend(["--update-key", key])
        for pub in sbv2_pubs:
            assemble_cmd.extend(["--sbv2-pub-key", pub])
        if git_rev is not None:
            assemble_cmd.extend(["--git-rev", git_rev])
        runner(*assemble_cmd)

        strip_cmd: list[str | Path] = [
            sys.executable, "-B", ROOT / "scripts/release-bundle.py", "strip-verify",
            "--update", out_dir / "UPDATE.BIN",
            "--unsigned-node", unsigned_node,
            "--sbv2-pub-key", sbv2_pubs[0],
        ]
        for key in update_pubs:
            strip_cmd.extend(["--update-key", key])
        runner(*strip_cmd)

    flash_regions = []
    for file, offset, limit in FLASH_REGIONS:
        data = (out_dir / file).read_bytes()
        if len(data) == 0 or len(data) > limit:
            raise ProvisionError(Fault.BATCH, file, f"size {len(data)} B out of range (limit {limit} B)")
        flash_regions.append(
            {
                "file": file,
                "offset": f"0x{offset:X}",
                "size": len(data),
                "sha256": hashlib.sha256(data).hexdigest(),
            }
        )
    batch = {
        "schema_version": 1,
        "profile": "fused",
        "network": network,
        "partition_table": str(PARTITIONS_SECURE.relative_to(ROOT)),
        "flash_regions": flash_regions,
        "erase_regions": [
            {"name": name, "offset": f"0x{offset:X}", "size": size}
            for name, offset, size in ERASE_REGIONS
        ],
    }
    batch_path = out_dir / "batch.json"
    batch_path.write_text(json.dumps(batch, indent=2) + "\n")
    validate_batch(out_dir)
    return batch_path


def _iter_serial_lines(port: str, timeout_s: float) -> Iterator[str]:
    fd = os.open(port, os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
    try:
        attrs = termios.tcgetattr(fd)
        attrs[0] = 0  # iflag
        attrs[1] = 0  # oflag
        attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
        attrs[3] = 0  # lflag (raw, no echo)
        attrs[4] = termios.B115200
        attrs[5] = termios.B115200
        termios.tcsetattr(fd, termios.TCSANOW, attrs)

        buf = b""
        deadline = time.monotonic() + timeout_s
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return
            ready, _, _ = select.select([fd], [], [], min(remaining, 1.0))
            if not ready:
                continue
            chunk = os.read(fd, 4096)
            if not chunk:
                continue
            buf += chunk
            while b"\n" in buf:
                raw_line, buf = buf.split(b"\n", 1)
                yield raw_line.decode("utf-8", errors="replace")
    finally:
        os.close(fd)


def flash_unit(
    *,
    batch_dir: Path,
    port: str,
    confirmed: bool,
    boot_timeout_s: int = DEFAULT_BOOT_TIMEOUT_S,
    baud: int = DEFAULT_BAUD,
    runner: Runner = run_cmd,
    serial_lines: Callable[[str, float], Iterator[str]] = _iter_serial_lines,
) -> None:
    if not confirmed:
        raise ProvisionError(
            Fault.CONFIRMATION,
            "flash-unit",
            "pass --i-understand-efuses-are-permanent to flash a fused factory batch",
        )
    regions = validate_batch(batch_dir)

    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        efuse_file = tmp_dir / "efuse.json"
        # Strictly read-only pre-burn chip gate.
        runner("espefuse.py", "--chip", CHIP, "--port", port, "summary", "--format", "json", "--file", efuse_file)
        sec_out = runner("esptool.py", "--chip", CHIP, "--port", port, "--no-stub", "get_security_info").stdout
        check_unfused_chip(json.loads(efuse_file.read_text()), parse_security_info(sec_out))

        # keep prevents esptool from patching signed image headers on an unfused chip.
        write_args: list[str | Path] = [
            "esptool.py", "--chip", CHIP, "--port", port, "--baud", str(baud),
            "--after", "no_reset", "write_flash",
            "--flash_mode", "keep", "--flash_freq", "keep", "--flash_size", "keep",
        ]
        for region in regions:
            write_args.extend([f"0x{region.offset:X}", batch_dir / region.file])
        runner(*write_args)

        # --before no_reset keeps the chip in the flasher stub without toggling reset lines
        # until erase and read-back verification pass 100%.
        for _, offset, size in ERASE_REGIONS:
            runner(
                "esptool.py", "--chip", CHIP, "--port", port, "--baud", str(baud),
                "--before", "no_reset", "--after", "no_reset",
                "erase_region", f"0x{offset:X}", f"0x{size:X}",
            )  # fmt: skip

        # Mandatory pre-burn plaintext read-back gate before hard reset triggers Boot 1 fusing.
        written_readbacks: list[tuple[BatchRegion, bytes]] = []
        for region in regions:
            rb_path = tmp_dir / f"rb-{region.file}"
            runner(
                "esptool.py", "--chip", CHIP, "--port", port, "--baud", str(baud),
                "--before", "no_reset", "--after", "no_reset",
                "read_flash", f"0x{region.offset:X}", f"0x{region.size:X}", rb_path,
            )  # fmt: skip
            written_readbacks.append((region, rb_path.read_bytes()))

        erased_readbacks: list[tuple[str, bytes]] = []
        for name, offset, size in ERASE_REGIONS:
            rb_path = tmp_dir / f"rb-{name}.bin"
            runner(
                "esptool.py", "--chip", CHIP, "--port", port, "--baud", str(baud),
                "--before", "no_reset", "--after", "no_reset",
                "read_flash", f"0x{offset:X}", f"0x{size:X}", rb_path,
            )  # fmt: skip
            erased_readbacks.append((name, rb_path.read_bytes()))

        verify_readback_bytes(written_readbacks, erased_readbacks)

    # Read-back verified 100%; trigger Boot 1 (hard reset) and watch Boot 1 -> 2 -> 3.
    runner(
        "esptool.py", "--chip", CHIP, "--port", port,
        "--before", "no_reset", "--no-stub", "--after", "hard_reset", "chip_id",
    )  # fmt: skip
    watcher = BootWatcher()
    for line in serial_lines(port, float(boot_timeout_s)):
        if watcher.feed(line) is WatchPhase.DONE:
            return
    raise ProvisionError(
        Fault.BOOT_FAILED,
        watcher.phase.value,
        f"timed out after {boot_timeout_s} s waiting for Boot 1-3 completion markers",
    )


def parser() -> argparse.ArgumentParser:
    top = argparse.ArgumentParser(description=__doc__)
    sub = top.add_subparsers(dest="command", required=True)

    p_init = sub.add_parser("init-keys", help="Generate offline RSA-3072, SLH-DSA, and Ed25519 keys")
    p_init.add_argument("--out", type=Path, required=True)
    p_init.add_argument("--backup-update-keys", type=int, default=1, choices=(1, 2))

    p_batch = sub.add_parser("build-batch", help="Build/sign a reproducible fused factory batch")
    p_batch.add_argument("--keys", type=Path, required=True)
    p_batch.add_argument("--out", type=Path, required=True)
    p_batch.add_argument("--network", required=True)
    p_batch.add_argument("--vss-url", required=True)
    p_batch.add_argument("--esplora-url", required=True)
    p_batch.add_argument("--rgs-url", required=True)
    p_batch.add_argument("--lsp-node-id", required=True)
    p_batch.add_argument("--lsp-address", required=True)
    p_batch.add_argument("--support-email")
    p_batch.add_argument("--node-dir", type=Path)
    p_batch.add_argument("--updater-dir", type=Path)
    p_batch.add_argument("--git-rev")

    p_flash = sub.add_parser("flash-unit", help="Verify chip, flash plaintext batch, verify read-back, watch Boots 1-3")
    p_flash.add_argument("--batch", type=Path, required=True)
    p_flash.add_argument("--port", required=True)
    p_flash.add_argument("--i-understand-efuses-are-permanent", action="store_true", dest="confirmed")
    p_flash.add_argument("--boot-timeout", type=int, default=DEFAULT_BOOT_TIMEOUT_S)
    p_flash.add_argument("--baud", type=int, default=DEFAULT_BAUD)
    return top


def main(argv: list[str]) -> int:
    args = parser().parse_args(argv)
    try:
        if args.command == "init-keys":
            created = init_keys(args.out, backup_update_keys=args.backup_update_keys)
            print(f"Created {len(created)} offline key files in {args.out}")
        elif args.command == "build-batch":
            batch_path = build_batch(
                keys_dir=args.keys,
                out_dir=args.out,
                network=args.network,
                vss_url=args.vss_url,
                esplora_url=args.esplora_url,
                rgs_url=args.rgs_url,
                lsp_node_id=args.lsp_node_id,
                lsp_address=args.lsp_address,
                support_email=args.support_email,
                node_dir=args.node_dir,
                updater_dir=args.updater_dir,
                git_rev=args.git_rev,
            )
            print(f"Verified fused batch ready at {batch_path}")
        else:
            flash_unit(
                batch_dir=args.batch,
                port=args.port,
                confirmed=args.confirmed,
                boot_timeout_s=args.boot_timeout,
                baud=args.baud,
            )
            print("Boots 1-3 passed (Release mode, updater checked, node trial marked valid).")
            print("Boot 4 manual check: power-cycle the unit once and confirm the Welcome screen appears directly.")
    except (ProvisionError, OSError) as error:
        print(f"provision-fused {args.command}: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
