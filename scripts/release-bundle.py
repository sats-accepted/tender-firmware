#!/usr/bin/env python3
"""Spec 04, The release bundle: assembles and verifies the files a board is flashed from."""

import argparse
import binascii
import csv
import enum
import hashlib
import json
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import tomllib
from collections.abc import Callable, Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PROJECT = "tender-firmware"
CHIP = "esp32p4"
FLASH_MODE, FLASH_FREQ, FLASH_SIZE = "qio", "80mhz", "16mb"
# The bootloader and the table are in no partition (spec 04, The partition table).
BOOTLOADER_OFFSET, BOOTLOADER_SIZE = 0x2000, 0x6000
FUSED_BOOTLOADER_SIZE = 0xE000
TABLE_OFFSET, TABLE_SIZE = 0x8000, 0x1000
FUSED_TABLE_OFFSET = 0x10000
FUSED_NODE_OFFSET = 0x20000
CONFIG_FORMAT = 1
FUSED_CONFIG_FORMAT = 2
OTADATA_SIZE = 0x2000
APP_MAGIC = b"\xe9"
SBV2_SIG_SECTOR_SIZE = 4096
SBV2_KEY_COUNT = 3
# Spec 05, Image
REMOTE_MARK = b"TENDER-FW-REMOTE"
UPDATE_FILE = "UPDATE.BIN"
UPDATE_PREFIX = b"TENDERUP\x01\0\0\0\0\0\0\0"
SIGNATURE_SIZE = 7856
SIGNED_CONTEXT = b"tender update v1"
# (id, file), in flashing order
IMAGES = tuple(
    (name, f"{name}.bin")
    for name in (
        "bootloader",
        "partition-table",
        "otadata-node",
        "tender-fw-updater",
        "tender-fw-node",
    )
)
FUSED_IMAGES = tuple(
    (name, f"{name}.bin")
    for name in (
        "bootloader",
        "partition-table",
        "tender-fw-updater-fused",
        "tender-fw-node-fused",
    )
)


class Fault(enum.Enum):
    ALIGNMENT = "bad image alignment"
    FINGERPRINT = "fingerprint mismatch"
    INPUT = "bad input"
    MAGIC = "not an app image"
    MANIFEST = "bad manifest"
    MISSING = "missing file"
    OTADATA = "otadata does not select ota_0"
    REMOTE_MARK = "remote-control image"
    SBV2 = "Secure Boot v2 signature failed"
    SHA256 = "SHA-256 mismatch"
    SIGNATURE = "signature does not verify"
    SIZE = "size mismatch"
    TOOL = "tool failed"
    UPDATE = "bad update file"


class BundleError(Exception):
    def __init__(self, fault: Fault, subject: str, detail: str):
        super().__init__(f"{fault.value}: {subject}: {detail}")
        self.fault, self.subject, self.detail = fault, subject, detail


# Pure functions, and verification, which only reads


def otadata_select_ota0() -> bytes:
    """ESP-IDF's otadata with one `esp_ota_select_entry_t` selecting `ota_0` (spec 04)."""
    seq = struct.pack("<I", 1)
    crc = binascii.crc32(seq, 0xFFFFFFFF) & 0xFFFFFFFF
    entry = seq + b"\xff" * 20 + struct.pack("<II", 0xFFFFFFFF, crc)
    return entry.ljust(OTADATA_SIZE, b"\xff")


def fingerprint_16x4(sha256_hex: str) -> str:
    if not re.fullmatch(r"[0-9a-f]{64}", sha256_hex):
        raise BundleError(Fault.INPUT, "fingerprint", f"not a SHA-256 in lowercase hex: {sha256_hex!r}")
    groups = [sha256_hex[at : at + 4] for at in range(0, 64, 4)]
    return "\n".join(" ".join(groups[at : at + 4]) for at in range(0, 16, 4))


def parse_partition_offsets(csv_text: str, *, fused: bool = False) -> dict[str, tuple[int, int]]:
    """(offset, size) of the partitions a bundle names."""
    wanted = ("nvs_keys", "node", "config", "otadata", "updater") if fused else ("node", "config", "otadata", "updater")
    rows = (
        [cell.strip() for cell in row]
        for row in csv.reader(csv_text.splitlines())
        if row and not row[0].lstrip().startswith("#")
    )
    found = {}
    for row in rows:
        if row[0] not in wanted:
            continue
        try:
            found[row[0]] = (int(row[3], 0), int(row[4], 0))
        except (IndexError, ValueError) as cause:
            raise BundleError(Fault.INPUT, "partition table", f"row {row}: {cause}") from cause
    if missing := [name for name in wanted if name not in found]:
        raise BundleError(Fault.INPUT, "partition table", f"no partition {', '.join(missing)}")
    if fused and found["node"][0] != FUSED_NODE_OFFSET:
        raise BundleError(
            Fault.INPUT,
            "partition table",
            f"fused node offset is 0x{found['node'][0]:X}, expected 0x{FUSED_NODE_OFFSET:X}",
        )
    return found


def describe(data: bytes) -> dict:
    return {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def signed_message(image: bytes) -> bytes:
    return SIGNED_CONTEXT + hashlib.sha256(image).digest()


def normalize_keys(keys: Path | Sequence[Path] | None) -> list[Path]:
    if keys is None:
        return []
    if isinstance(keys, Path):
        return [keys]
    return list(keys)


def check_distinct_key_files(keys: Sequence[Path], label: str) -> None:
    seen: dict[bytes, Path] = {}
    for key in keys:
        if not key.is_file():
            raise BundleError(Fault.MISSING, str(key), label)
        data = key.read_bytes()
        if not data:
            raise BundleError(Fault.INPUT, str(key), f"empty {label}")
        if data in seen:
            raise BundleError(Fault.INPUT, str(key), f"duplicate of {seen[data]}")
        seen[data] = key


def build_manifest(
    *,
    version: str,
    git_rev: str,
    partitions: dict[str, tuple[int, int]],
    images: dict[str, bytes],
    update: bytes | None,
    fused: bool = False,
) -> dict:
    """`images` is keyed by image id; `update` is UPDATE.BIN's contents."""
    if not re.fullmatch(r"[0-9a-f]{40}", git_rev):
        raise BundleError(Fault.INPUT, "git revision", f"not 40 hex digits: {git_rev!r}")
    if fused:
        image_list = FUSED_IMAGES
        node_id = "tender-fw-node-fused"
        offsets = {
            "bootloader": BOOTLOADER_OFFSET,
            "partition-table": FUSED_TABLE_OFFSET,
            "tender-fw-updater-fused": partitions["updater"][0],
            "tender-fw-node-fused": partitions["node"][0],
        }
        config_format = FUSED_CONFIG_FORMAT
    else:
        image_list = IMAGES
        node_id = "tender-fw-node"
        offsets = {
            "bootloader": BOOTLOADER_OFFSET,
            "partition-table": TABLE_OFFSET,
            "otadata-node": partitions["otadata"][0],
            "tender-fw-updater": partitions["updater"][0],
            "tender-fw-node": partitions["node"][0],
        }
        config_format = CONFIG_FORMAT

    entries = []
    for name, file in image_list:
        described = describe(images[name])
        entries.append(
            {
                "id": name,
                "file": file,
                "offset": f"0x{offsets[name]:X}",
                **described,
                "fingerprint": fingerprint_16x4(described["sha256"]),
            }
        )
    update_bin = None
    if update is not None:
        node = describe(images[node_id])["sha256"]
        update_bin = {
            "file": UPDATE_FILE,
            **describe(update),
            "node_sha256": node,
            "node_fingerprint": fingerprint_16x4(node),
        }
    config_offset, config_size = partitions["config"]
    manifest: dict = {
        "schema_version": 1,
        "project": PROJECT,
        "version": version,
        "git_rev": git_rev,
        "chip": CHIP,
        "flash_mode": FLASH_MODE,
        "flash_freq": FLASH_FREQ,
        "flash_size": FLASH_SIZE,
    }
    if fused:
        manifest["profile"] = "fused"
        manifest["partition_table_offset"] = f"0x{FUSED_TABLE_OFFSET:X}"
    manifest["config_partition"] = {
        "offset": f"0x{config_offset:X}",
        "size": config_size,
        "format_version": config_format,
    }
    manifest["images"] = entries
    manifest["update_bin"] = update_bin
    return manifest


def run_tool(*command: str | Path) -> None:
    argv = [str(part) for part in command]
    try:
        done = subprocess.run(argv, capture_output=True, text=True, errors="replace")
    except OSError as cause:
        raise BundleError(Fault.TOOL, " ".join(argv), str(cause)) from cause
    if done.returncode != 0:
        detail = f"exit {done.returncode}: {(done.stderr + done.stdout).strip()}"
        raise BundleError(Fault.TOOL, " ".join(argv), detail)


def verify_signature(image: bytes, signature: bytes, update_key_der: Path) -> None:
    if not update_key_der.is_file():
        raise BundleError(Fault.MISSING, str(update_key_der), "the update key")
    with tempfile.TemporaryDirectory() as tmp:
        message, sigfile = Path(tmp, "message"), Path(tmp, "signature")
        message.write_bytes(signed_message(image))
        sigfile.write_bytes(signature)
        try:
            run_tool(
                "openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                "-inkey", update_key_der, "-in", message, "-sigfile", sigfile,
            )  # fmt: skip
        except BundleError as cause:
            raise BundleError(Fault.SIGNATURE, str(update_key_der), cause.detail) from cause


def verify_signature_any(image: bytes, signature: bytes, update_key_ders: Sequence[Path]) -> Path:
    if not update_key_ders:
        raise BundleError(Fault.INPUT, "update keys", "at least one SLH-DSA DER public key is required")
    check_distinct_key_files(update_key_ders, "update key")
    errors = []
    for key in update_key_ders:
        try:
            verify_signature(image, signature, key)
            return key
        except BundleError as cause:
            if cause.fault is not Fault.SIGNATURE:
                raise
            errors.append(f"{key.name}: {cause.detail}")
    raise BundleError(Fault.SIGNATURE, ", ".join(str(k) for k in update_key_ders), "; ".join(errors))


def verify_sbv2_key(
    image: bytes,
    pub_key_pem: Path,
    *,
    subject: str,
    runner: Callable[..., None] = run_tool,
) -> None:
    if not pub_key_pem.is_file():
        raise BundleError(Fault.MISSING, str(pub_key_pem), "RSA-3072 public key")
    with tempfile.TemporaryDirectory() as tmp:
        img_path = Path(tmp, "signed.bin")
        img_path.write_bytes(image)
        try:
            runner("espsecure.py", "verify_signature", "--version", "2", "--keyfile", pub_key_pem, img_path)
        except BundleError as cause:
            raise BundleError(Fault.SBV2, f"{subject} ({pub_key_pem.name})", cause.detail) from cause


def verify_sbv2_all_keys(
    image: bytes,
    pub_keys: Sequence[Path],
    *,
    subject: str,
    runner: Callable[..., None] = run_tool,
) -> None:
    if len(pub_keys) != SBV2_KEY_COUNT:
        raise BundleError(
            Fault.INPUT,
            subject,
            f"fused Secure Boot v2 requires exactly {SBV2_KEY_COUNT} distinct RSA-3072 public keys (got {len(pub_keys)})",
        )
    check_distinct_key_files(pub_keys, "RSA-3072 public key")
    # espsecure.py verify_signature succeeds if a key matches any one block, so verify each key separately.
    for key in pub_keys:
        verify_sbv2_key(image, key, subject=subject, runner=runner)


def read_file(bundle_dir: Path, file: str) -> bytes:
    try:
        return (bundle_dir / file).read_bytes()
    except OSError as cause:
        raise BundleError(Fault.MISSING, file, str(cause)) from cause


def check_entry(file: str, data: bytes, entry: dict) -> None:
    actual = describe(data)
    for key, fault in (("size", Fault.SIZE), ("sha256", Fault.SHA256)):
        if actual[key] != entry.get(key):
            raise BundleError(fault, file, f"manifest has {entry.get(key)}, the file has {actual[key]}")


def check_fingerprint(file: str, sha256: str, given: object) -> None:
    if given != fingerprint_16x4(sha256):
        raise BundleError(Fault.FINGERPRINT, file, f"manifest has {given!r}, not that of {sha256}")


def check_fused_binary(file: str, data: bytes, *, limit: int) -> None:
    if not data.startswith(APP_MAGIC):
        raise BundleError(Fault.MAGIC, file, f"starts with {data[:1].hex()}, not e9")
    if len(data) <= SBV2_SIG_SECTOR_SIZE or len(data) % SBV2_SIG_SECTOR_SIZE != 0:
        raise BundleError(
            Fault.ALIGNMENT,
            file,
            f"{len(data)} B must exceed {SBV2_SIG_SECTOR_SIZE} B and be {SBV2_SIG_SECTOR_SIZE}-byte aligned",
        )
    if len(data) > limit:
        raise BundleError(Fault.SIZE, file, f"{len(data)} B, over its {limit} B of flash")


def verify_bundle(
    bundle_dir: Path,
    update_key_der: Path | Sequence[Path] | None,
    *,
    fused: bool = False,
    sbv2_pub_keys: Sequence[Path] | None = None,
    node_sbv2_pub_key: Path | None = None,
    runner: Callable[..., None] = run_tool,
) -> None:
    """Checks the files against manifest.json; the manifest itself is not signed."""
    update_keys = normalize_keys(update_key_der)
    sbv2_keys = list(sbv2_pub_keys) if sbv2_pub_keys is not None else []
    try:
        manifest = json.loads(read_file(bundle_dir, "manifest.json"))
        if manifest["schema_version"] != 1:
            raise BundleError(Fault.MANIFEST, "schema_version", f"{manifest['schema_version']!r}, not 1")
        profile = manifest.get("profile")
        if fused:
            if profile != "fused":
                raise BundleError(Fault.MANIFEST, "profile", f"{profile!r}, not 'fused'")
            if manifest.get("partition_table_offset") != f"0x{FUSED_TABLE_OFFSET:X}":
                raise BundleError(
                    Fault.MANIFEST,
                    "partition_table_offset",
                    f"{manifest.get('partition_table_offset')!r}, not 0x{FUSED_TABLE_OFFSET:X}",
                )
            if manifest.get("config_partition", {}).get("format_version") != FUSED_CONFIG_FORMAT:
                raise BundleError(
                    Fault.MANIFEST,
                    "config_partition.format_version",
                    f"{manifest.get('config_partition', {}).get('format_version')!r}, not {FUSED_CONFIG_FORMAT}",
                )
        elif profile is not None:
            raise BundleError(Fault.MANIFEST, "profile", f"unexpected profile {profile!r}; pass --fused")
        entries = manifest["images"]
        listed = tuple((entry["id"], entry["file"]) for entry in entries)
        update = manifest["update_bin"]
    except (KeyError, TypeError, ValueError) as cause:
        raise BundleError(Fault.MANIFEST, "manifest.json", repr(cause)) from cause

    expected_images = FUSED_IMAGES if fused else IMAGES
    if listed != expected_images:
        raise BundleError(Fault.MANIFEST, "images", f"listed {listed}, not {expected_images}")

    images = {}
    for (name, file), entry in zip(expected_images, entries):
        images[name] = read_file(bundle_dir, file)
        check_entry(file, images[name], entry)
        check_fingerprint(file, entry["sha256"], entry.get("fingerprint"))

    if fused:
        if (bundle_dir / "otadata-node.bin").exists():
            raise BundleError(Fault.OTADATA, "otadata-node.bin", "must not exist in a fused factory bundle")
        check_fused_binary("bootloader.bin", images["bootloader"], limit=FUSED_BOOTLOADER_SIZE)
        check_fused_binary("tender-fw-updater-fused.bin", images["tender-fw-updater-fused"], limit=0x100000)
        node_file = "tender-fw-node-fused.bin"
        node = images["tender-fw-node-fused"]
        check_fused_binary(node_file, node, limit=0xDE0000)
        if len(images["partition-table"]) > TABLE_SIZE:
            raise BundleError(Fault.SIZE, "partition-table.bin", f"{len(images['partition-table'])} B, over {TABLE_SIZE} B")
        if sbv2_keys:
            verify_sbv2_all_keys(images["bootloader"], sbv2_keys, subject="bootloader.bin", runner=runner)
            verify_sbv2_all_keys(
                images["tender-fw-updater-fused"], sbv2_keys, subject="tender-fw-updater-fused.bin", runner=runner
            )
            node_key = node_sbv2_pub_key or sbv2_keys[0]
            verify_sbv2_key(node, node_key, subject=node_file, runner=runner)
        elif node_sbv2_pub_key is not None:
            verify_sbv2_key(node, node_sbv2_pub_key, subject=node_file, runner=runner)
    else:
        otadata = images["otadata-node"]
        if otadata != otadata_select_ota0():
            detail = f"{len(otadata)} B, first entry {otadata[:32].hex()}"
            raise BundleError(Fault.OTADATA, "otadata-node.bin", detail)
        node_file = "tender-fw-node.bin"
        node = images["tender-fw-node"]
        if not node.startswith(APP_MAGIC):
            raise BundleError(Fault.MAGIC, node_file, f"starts with {node[:1].hex()}, not e9")

    if REMOTE_MARK in node:
        raise BundleError(Fault.REMOTE_MARK, node_file, f"holds {REMOTE_MARK.decode()}")

    if update is None:
        if (bundle_dir / UPDATE_FILE).exists():
            raise BundleError(Fault.UPDATE, UPDATE_FILE, "present but not in the manifest")
        if update_keys:
            raise BundleError(
                Fault.UPDATE,
                UPDATE_FILE,
                "absent from bundle, cannot verify against update key",
            )
        return
    if not isinstance(update, dict) or update.get("file") != UPDATE_FILE:
        raise BundleError(Fault.MANIFEST, "update_bin", f"{update!r}")
    signed = read_file(bundle_dir, UPDATE_FILE)
    check_entry(UPDATE_FILE, signed, update)
    node_sha256 = describe(node)["sha256"]
    if update.get("node_sha256") != node_sha256:
        detail = f"node_sha256 is {update.get('node_sha256')}, the node's is {node_sha256}"
        raise BundleError(Fault.SHA256, UPDATE_FILE, detail)
    check_fingerprint(UPDATE_FILE, node_sha256, update.get("node_fingerprint"))
    header = len(UPDATE_PREFIX) + SIGNATURE_SIZE
    if not signed.startswith(UPDATE_PREFIX):
        raise BundleError(Fault.UPDATE, UPDATE_FILE, f"starts with {signed[:16].hex()}")
    if signed[header:] != node:
        raise BundleError(Fault.UPDATE, UPDATE_FILE, f"its image is not {node_file}")
    if update_keys:
        verify_signature_any(node, signed[len(UPDATE_PREFIX) : header], update_keys)


def strip_verify(
    update_path: Path,
    unsigned_node_path: Path,
    update_key_ders: Sequence[Path],
    sbv2_pub_key: Path,
    *,
    runner: Callable[..., None] = run_tool,
) -> tuple[str, Path]:
    """Verifies UPDATE.BIN (SLH-DSA + RSA-3072) and matches its stripped body against the unsigned Nix binary."""
    try:
        signed = update_path.read_bytes()
    except OSError as cause:
        raise BundleError(Fault.MISSING, str(update_path), str(cause)) from cause
    try:
        unsigned = unsigned_node_path.read_bytes()
    except OSError as cause:
        raise BundleError(Fault.MISSING, str(unsigned_node_path), str(cause)) from cause

    header = len(UPDATE_PREFIX) + SIGNATURE_SIZE
    if len(signed) <= header or not signed.startswith(UPDATE_PREFIX):
        raise BundleError(Fault.UPDATE, str(update_path), "missing TENDERUP v1 header or truncated payload")
    signature = signed[len(UPDATE_PREFIX) : header]
    embedded = signed[header:]
    check_fused_binary(str(update_path), embedded, limit=0xDE0000)
    if REMOTE_MARK in embedded:
        raise BundleError(Fault.REMOTE_MARK, str(update_path), f"holds {REMOTE_MARK.decode()}")

    matched_key = verify_signature_any(embedded, signature, update_key_ders)
    verify_sbv2_key(embedded, sbv2_pub_key, subject=str(update_path), runner=runner)

    stripped = embedded[:-SBV2_SIG_SECTOR_SIZE]
    if stripped != unsigned:
        actual = describe(stripped)
        expected = describe(unsigned)
        raise BundleError(
            Fault.SHA256,
            str(update_path),
            f"stripped body ({actual['size']} B, {actual['sha256']}) != unsigned node ({expected['size']} B, {expected['sha256']})",
        )
    return describe(stripped)["sha256"], matched_key


# Effects


def sign(image: bytes, sign_key: Path) -> bytes:
    with tempfile.TemporaryDirectory() as tmp:
        message, sigfile = Path(tmp, "message"), Path(tmp, "signature")
        message.write_bytes(signed_message(image))
        run_tool(
            "openssl", "pkeyutl", "-sign", "-rawin",
            "-inkey", sign_key, "-in", message, "-out", sigfile,
        )  # fmt: skip
        signature = sigfile.read_bytes()
    if len(signature) != SIGNATURE_SIZE:
        detail = f"a {len(signature)} B signature, not SLH-DSA-SHA2-128s's {SIGNATURE_SIZE}"
        raise BundleError(Fault.SIGNATURE, str(sign_key), detail)
    return UPDATE_PREFIX + signature + image


def app_image(out: Path, file: str, elf: Path | None, binary: Path | None, bootloader: Path | None) -> None:
    if binary is not None:
        shutil.copyfile(binary, out / file)
        return
    if bootloader is None:
        raise BundleError(Fault.INPUT, file, "an ELF needs its bootloader")
    run_tool(
        "espflash", "save-image", "--chip", CHIP, "--flash-size", FLASH_SIZE,
        "--flash-freq", FLASH_FREQ, "--bootloader", bootloader, elf, out / file,
    )  # fmt: skip


def workspace_version() -> str:
    with (ROOT / "Cargo.toml").open("rb") as file:
        return tomllib.load(file)["workspace"]["package"]["version"]


def head_revision() -> str:
    done = subprocess.run(
        ["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True, text=True
    )
    if done.returncode != 0:
        raise BundleError(Fault.TOOL, "git rev-parse HEAD", done.stderr.strip())
    return done.stdout.strip()


def assemble(args: argparse.Namespace) -> None:
    fused: bool = bool(args.fused)
    out: Path = args.out
    out.mkdir(parents=True, exist_ok=True)
    # A failed run must not leave an earlier run's manifest, update, or stale otadata looking current
    for stale in ("manifest.json", UPDATE_FILE, "otadata-node.bin"):
        (out / stale).unlink(missing_ok=True)
    partitions = parse_partition_offsets(args.partitions.read_text(), fused=fused)

    if fused:
        if args.node_elf is not None or args.updater_elf is not None:
            raise BundleError(
                Fault.INPUT,
                "--fused",
                "requires pre-built RSA-3072-signed --node-bin and --updater-bin (never --*-elf)",
            )
        node_id, node_file = "tender-fw-node-fused", "tender-fw-node-fused.bin"
        updater_id, updater_file = "tender-fw-updater-fused", "tender-fw-updater-fused.bin"
        image_list = FUSED_IMAGES
        boot_limit = FUSED_BOOTLOADER_SIZE
    else:
        node_id, node_file = "tender-fw-node", "tender-fw-node.bin"
        updater_id, updater_file = "tender-fw-updater", "tender-fw-updater.bin"
        image_list = IMAGES
        boot_limit = BOOTLOADER_SIZE

    run_tool("espflash", "partition-table", "--to-binary", "-o", out / "partition-table.bin", args.partitions)
    shutil.copyfile(args.bootloader, out / "bootloader.bin")
    if not fused:
        (out / "otadata-node.bin").write_bytes(otadata_select_ota0())
    app_image(out, updater_file, args.updater_elf, args.updater_bin, args.updater_bootloader)
    app_image(out, node_file, args.node_elf, args.node_bin, args.bootloader)
    run_tool(ROOT / "scripts/remote-mark.sh", "absent", out / node_file)

    images = {name: read_file(out, file) for name, file in image_list}
    for name, file in (("bootloader", "bootloader.bin"), (updater_id, updater_file), (node_id, node_file)):
        if not images[name].startswith(APP_MAGIC):
            raise BundleError(Fault.MAGIC, file, f"starts with {images[name][:1].hex()!r}, not e9")
    limits = [
        ("bootloader", "bootloader.bin", boot_limit),
        ("partition-table", "partition-table.bin", TABLE_SIZE),
        (updater_id, updater_file, partitions["updater"][1]),
        (node_id, node_file, partitions["node"][1]),
    ]
    if not fused:
        limits.append(("otadata-node", "otadata-node.bin", partitions["otadata"][1]))
    for name, file, limit in limits:
        if len(images[name]) > limit:
            raise BundleError(Fault.SIZE, file, f"{len(images[name])} B, over its {limit} B of flash")

    update = None
    if args.sign_key is not None:
        update = sign(images[node_id], args.sign_key)
        (out / UPDATE_FILE).write_bytes(update)

    manifest = build_manifest(
        version=args.version or workspace_version(),
        git_rev=args.git_rev or head_revision(),
        partitions=partitions,
        images=images,
        update=update,
        fused=fused,
    )
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    try:
        verify_bundle(
            out,
            args.update_key if update is not None else None,
            fused=fused,
            sbv2_pub_keys=args.sbv2_pub_key,
            node_sbv2_pub_key=args.node_sbv2_pub_key,
        )
    except BundleError:
        (out / "manifest.json").unlink(missing_ok=True)
        (out / UPDATE_FILE).unlink(missing_ok=True)
        raise


def parser() -> argparse.ArgumentParser:
    top = argparse.ArgumentParser(description=__doc__)
    commands = top.add_subparsers(dest="command", required=True)
    build = commands.add_parser("assemble")
    build.add_argument("--fused", action="store_true")
    for flag in ("--out", "--partitions", "--bootloader"):
        build.add_argument(flag, type=Path, required=True)
    for image in ("node", "updater"):
        source = build.add_mutually_exclusive_group(required=True)
        source.add_argument(f"--{image}-elf", type=Path)
        source.add_argument(f"--{image}-bin", type=Path)
    build.add_argument("--updater-bootloader", type=Path)
    build.add_argument("--update-key", action="append", type=Path)
    build.add_argument("--sign-key", type=Path)
    build.add_argument("--sbv2-pub-key", action="append", type=Path)
    build.add_argument("--node-sbv2-pub-key", type=Path)
    build.add_argument("--version")
    build.add_argument("--git-rev")

    check = commands.add_parser("verify")
    check.add_argument("--fused", action="store_true")
    check.add_argument("--dir", type=Path, required=True)
    check.add_argument("--update-key", action="append", type=Path)
    check.add_argument("--sbv2-pub-key", action="append", type=Path)
    check.add_argument("--node-sbv2-pub-key", type=Path)

    strip = commands.add_parser("strip-verify")
    strip.add_argument("--update", type=Path, required=True)
    strip.add_argument("--unsigned-node", type=Path, required=True)
    strip.add_argument("--update-key", action="append", type=Path, required=True)
    strip.add_argument("--sbv2-pub-key", type=Path, required=True)
    return top


def main(argv: list[str]) -> int:
    args = parser().parse_args(argv)
    try:
        if args.command == "strip-verify":
            digest, matched_key = strip_verify(
                args.update, args.unsigned_node, args.update_key, args.sbv2_pub_key
            )
            print(
                f"{args.update}: SLH-DSA verified ({matched_key.name}), RSA-3072 verified ({args.sbv2_pub_key.name}), "
                f"stripped body matches {args.unsigned_node} ({digest})"
            )
            return 0
        if args.command == "assemble":
            assemble(args)
            directory = args.out
        else:
            verify_bundle(
                args.dir,
                args.update_key,
                fused=args.fused,
                sbv2_pub_keys=args.sbv2_pub_key,
                node_sbv2_pub_key=args.node_sbv2_pub_key,
            )
            directory = args.dir
        manifest = json.loads((directory / "manifest.json").read_bytes())
    except (BundleError, OSError) as error:
        print(f"release-bundle {args.command}: {error}", file=sys.stderr)
        return 1
    print(f"{directory}: {manifest['project']} {manifest['version']} at {manifest['git_rev']}")
    for entry in manifest["images"]:
        print(f"\n{entry['file']} at {entry['offset']}, {entry['size']} B\n{entry['fingerprint']}")
    if manifest["update_bin"] is None:
        print(f"\nunsigned: no {UPDATE_FILE}")
    elif not args.update_key:
        print(f"\n{UPDATE_FILE}: signature NOT checked, no --update-key")
    else:
        keys = ", ".join(str(k) for k in args.update_key)
        print(f"\n{UPDATE_FILE}: signature verifies against [{keys}]")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
