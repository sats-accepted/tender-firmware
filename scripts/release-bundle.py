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
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PROJECT = "tender-firmware"
CHIP = "esp32p4"
FLASH_MODE, FLASH_FREQ, FLASH_SIZE = "qio", "80mhz", "16mb"
# The bootloader and the table are in no partition (spec 04, The partition table).
BOOTLOADER_OFFSET, BOOTLOADER_SIZE = 0x2000, 0x6000
TABLE_OFFSET, TABLE_SIZE = 0x8000, 0x1000
CONFIG_FORMAT = 1
OTADATA_SIZE = 0x2000
APP_MAGIC = b"\xe9"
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


class Fault(enum.Enum):
    FINGERPRINT = "fingerprint mismatch"
    INPUT = "bad input"
    MAGIC = "not an app image"
    MANIFEST = "bad manifest"
    MISSING = "missing file"
    OTADATA = "otadata does not select ota_0"
    REMOTE_MARK = "remote-control image"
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


def parse_partition_offsets(csv_text: str) -> dict[str, tuple[int, int]]:
    """(offset, size) of the partitions a bundle names."""
    wanted = ("node", "config", "otadata", "updater")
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
    return found


def describe(data: bytes) -> dict:
    return {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def signed_message(image: bytes) -> bytes:
    return SIGNED_CONTEXT + hashlib.sha256(image).digest()


def build_manifest(
    *,
    version: str,
    git_rev: str,
    partitions: dict[str, tuple[int, int]],
    images: dict[str, bytes],
    update: bytes | None,
) -> dict:
    """`images` is keyed by image id; `update` is UPDATE.BIN's contents."""
    if not re.fullmatch(r"[0-9a-f]{40}", git_rev):
        raise BundleError(Fault.INPUT, "git revision", f"not 40 hex digits: {git_rev!r}")
    offsets = {
        "bootloader": BOOTLOADER_OFFSET,
        "partition-table": TABLE_OFFSET,
        "otadata-node": partitions["otadata"][0],
        "tender-fw-updater": partitions["updater"][0],
        "tender-fw-node": partitions["node"][0],
    }
    entries = []
    for name, file in IMAGES:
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
        node = describe(images["tender-fw-node"])["sha256"]
        update_bin = {
            "file": UPDATE_FILE,
            **describe(update),
            "node_sha256": node,
            "node_fingerprint": fingerprint_16x4(node),
        }
    config_offset, config_size = partitions["config"]
    return {
        "schema_version": 1,
        "project": PROJECT,
        "version": version,
        "git_rev": git_rev,
        "chip": CHIP,
        "flash_mode": FLASH_MODE,
        "flash_freq": FLASH_FREQ,
        "flash_size": FLASH_SIZE,
        "config_partition": {
            "offset": f"0x{config_offset:X}",
            "size": config_size,
            "format_version": CONFIG_FORMAT,
        },
        "images": entries,
        "update_bin": update_bin,
    }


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


def verify_bundle(bundle_dir: Path, update_key_der: Path | None) -> None:
    """Checks the files against manifest.json; the manifest itself is not signed."""
    try:
        manifest = json.loads(read_file(bundle_dir, "manifest.json"))
        if manifest["schema_version"] != 1:
            raise BundleError(Fault.MANIFEST, "schema_version", f"{manifest['schema_version']!r}, not 1")
        entries = manifest["images"]
        listed = tuple((entry["id"], entry["file"]) for entry in entries)
        update = manifest["update_bin"]
    except (KeyError, TypeError, ValueError) as cause:
        raise BundleError(Fault.MANIFEST, "manifest.json", repr(cause)) from cause
    if listed != IMAGES:
        raise BundleError(Fault.MANIFEST, "images", f"listed {listed}, not {IMAGES}")

    images = {}
    for (name, file), entry in zip(IMAGES, entries):
        images[name] = read_file(bundle_dir, file)
        check_entry(file, images[name], entry)
        check_fingerprint(file, entry["sha256"], entry.get("fingerprint"))

    otadata = images["otadata-node"]
    if otadata != otadata_select_ota0():
        detail = f"{len(otadata)} B, first entry {otadata[:32].hex()}"
        raise BundleError(Fault.OTADATA, "otadata-node.bin", detail)
    node = images["tender-fw-node"]
    if not node.startswith(APP_MAGIC):
        raise BundleError(Fault.MAGIC, "tender-fw-node.bin", f"starts with {node[:1].hex()}, not e9")
    if REMOTE_MARK in node:
        raise BundleError(Fault.REMOTE_MARK, "tender-fw-node.bin", f"holds {REMOTE_MARK.decode()}")

    if update is None:
        if (bundle_dir / UPDATE_FILE).exists():
            raise BundleError(Fault.UPDATE, UPDATE_FILE, "present but not in the manifest")
        if update_key_der is not None:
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
        raise BundleError(Fault.UPDATE, UPDATE_FILE, "its image is not tender-fw-node.bin")
    if update_key_der is not None:
        verify_signature(node, signed[len(UPDATE_PREFIX) : header], update_key_der)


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
    out: Path = args.out
    out.mkdir(parents=True, exist_ok=True)
    # A failed run must not leave an earlier run's manifest or update looking current
    for stale in ("manifest.json", UPDATE_FILE):
        (out / stale).unlink(missing_ok=True)
    partitions = parse_partition_offsets(args.partitions.read_text())

    run_tool("espflash", "partition-table", "--to-binary", "-o", out / "partition-table.bin", args.partitions)
    shutil.copyfile(args.bootloader, out / "bootloader.bin")
    (out / "otadata-node.bin").write_bytes(otadata_select_ota0())
    app_image(out, "tender-fw-updater.bin", args.updater_elf, args.updater_bin, args.updater_bootloader)
    app_image(out, "tender-fw-node.bin", args.node_elf, args.node_bin, args.bootloader)
    run_tool(ROOT / "scripts/remote-mark.sh", "absent", out / "tender-fw-node.bin")

    images = {name: read_file(out, file) for name, file in IMAGES}
    for name in ("bootloader", "tender-fw-updater", "tender-fw-node"):
        if not images[name].startswith(APP_MAGIC):
            raise BundleError(Fault.MAGIC, f"{name}.bin", f"starts with {images[name][:1].hex()!r}, not e9")
    for name, limit in (
        ("bootloader", BOOTLOADER_SIZE),
        ("partition-table", TABLE_SIZE),
        ("otadata-node", partitions["otadata"][1]),
        ("tender-fw-updater", partitions["updater"][1]),
        ("tender-fw-node", partitions["node"][1]),
    ):
        if len(images[name]) > limit:
            raise BundleError(Fault.SIZE, f"{name}.bin", f"{len(images[name])} B, over its {limit} B of flash")

    update = None
    if args.sign_key is not None:
        update = sign(images["tender-fw-node"], args.sign_key)
        (out / UPDATE_FILE).write_bytes(update)

    manifest = build_manifest(
        version=args.version or workspace_version(),
        git_rev=args.git_rev or head_revision(),
        partitions=partitions,
        images=images,
        update=update,
    )
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    try:
        verify_bundle(out, args.update_key if update is not None else None)
    except BundleError:
        (out / "manifest.json").unlink(missing_ok=True)
        (out / UPDATE_FILE).unlink(missing_ok=True)
        raise


def parser() -> argparse.ArgumentParser:
    top = argparse.ArgumentParser(description=__doc__)
    commands = top.add_subparsers(dest="command", required=True)
    build = commands.add_parser("assemble")
    for flag in ("--out", "--partitions", "--bootloader"):
        build.add_argument(flag, type=Path, required=True)
    for image in ("node", "updater"):
        source = build.add_mutually_exclusive_group(required=True)
        source.add_argument(f"--{image}-elf", type=Path)
        source.add_argument(f"--{image}-bin", type=Path)
    for flag in ("--updater-bootloader", "--update-key", "--sign-key"):
        build.add_argument(flag, type=Path)
    build.add_argument("--version")
    build.add_argument("--git-rev")
    check = commands.add_parser("verify")
    check.add_argument("--dir", type=Path, required=True)
    check.add_argument("--update-key", type=Path)
    return top


def main(argv: list[str]) -> int:
    args = parser().parse_args(argv)
    try:
        if args.command == "assemble":
            assemble(args)
            directory = args.out
        else:
            verify_bundle(args.dir, args.update_key)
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
    elif args.update_key is None:
        print(f"\n{UPDATE_FILE}: signature NOT checked, no --update-key")
    else:
        print(f"\n{UPDATE_FILE}: signature verifies with {args.update_key}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
