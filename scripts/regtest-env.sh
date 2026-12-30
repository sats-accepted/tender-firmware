#!/usr/bin/env bash
# Spec 05, Image: validate a regtest dotenv file against an optional .env.local and emit exports.
set -euo pipefail

exec python3 - "$@" <<'PY'
import ipaddress
import os
import re
import shlex
import sys
from urllib.parse import urlsplit

REQUIRED = (
    "TENDER_FW_ESPLORA_URL",
    "TENDER_FW_LSP_ADDRESS",
    "TENDER_FW_LSP_NODE_ID",
    "TENDER_FW_RGS_URL",
    "TENDER_FW_VSS_URL",
)
BASE_URLS = ("TENDER_FW_ESPLORA_URL", "TENDER_FW_RGS_URL")
URLS = ("TENDER_FW_ESPLORA_URL", "TENDER_FW_RGS_URL", "TENDER_FW_VSS_URL")
ENDPOINTS = ("TENDER_FW_ESPLORA_URL", "TENDER_FW_LSP_ADDRESS", "TENDER_FW_RGS_URL", "TENDER_FW_VSS_URL")
KEY_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
PORT_RE = re.compile(r"^[0-9]{1,5}$")
PUBKEY_RE = re.compile(r"^(02|03)[0-9a-fA-F]{64}$")
ESCAPES = {
    '"': '"',
    "\\": "\\",
    "n": "\n",
    "r": "\r",
    "t": "\t",
}


class ValidationError(Exception):
    pass


def parse_value(raw, path, lineno):
    raw = raw.lstrip(" \t")
    if not raw or raw.startswith("#"):
        return ("", "unquoted")
    if raw[0] == "'":
        end = raw.find("'", 1)
        if end == -1:
            raise ValidationError(f"{path}:{lineno}: unclosed single quote")
        tail = raw[end + 1 :].lstrip(" \t")
        if tail and not tail.startswith("#"):
            raise ValidationError(f"{path}:{lineno}: unexpected trailing text after quoted value")
        return (raw[1:end], "single")
    if raw[0] == '"':
        out = []
        i = 1
        while i < len(raw):
            ch = raw[i]
            if ch == '"':
                tail = raw[i + 1 :].lstrip(" \t")
                if tail and not tail.startswith("#"):
                    raise ValidationError(
                        f"{path}:{lineno}: unexpected trailing text after quoted value"
                    )
                return ("".join(out), "double")
            if ch == "\\":
                i += 1
                if i >= len(raw):
                    raise ValidationError(f"{path}:{lineno}: trailing escape in double-quoted value")
                esc = raw[i]
                out.append(ESCAPES.get(esc, "\\" + esc))
            else:
                out.append(ch)
            i += 1
        raise ValidationError(f"{path}:{lineno}: unclosed double quote")
    comment = raw.find(" #")
    if comment != -1:
        raw = raw[:comment]
    tab_comment = raw.find("\t#")
    if tab_comment != -1:
        raw = raw[:tab_comment]
    return (raw.rstrip(" \t"), "unquoted")


def parse_dotenv(path, reject_duplicates):
    try:
        with open(path, encoding="utf-8") as handle:
            content = handle.read()
    except UnicodeDecodeError as exc:
        raise ValidationError(f"cannot decode {path} as UTF-8") from exc
    except OSError as exc:
        raise ValidationError(f"cannot read {path}: {exc.strerror or exc}") from exc
    values = {}
    for lineno, line in enumerate(content.splitlines(), 1):
        stripped = line.strip(" \t")
        if not stripped or stripped.startswith("#"):
            continue
        if stripped.startswith("export ") or stripped.startswith("export\t"):
            stripped = stripped[6:].lstrip(" \t")
        key, sep, rest = stripped.partition("=")
        if not sep:
            raise ValidationError(f"{path}:{lineno}: missing '='")
        key = key.rstrip(" \t")
        if not KEY_RE.fullmatch(key):
            raise ValidationError(f"{path}:{lineno}: invalid variable name")
        val, quote_kind = parse_value(rest, path, lineno)
        if key.startswith("TENDER_FW_") and quote_kind != "single" and "$" in val:
            raise ValidationError(
                f"{path}:{lineno}: {key} contains '$' outside single quotes (use single quotes per justfile)"
            )
        if reject_duplicates and key in REQUIRED and key in values:
            raise ValidationError(f"{path}:{lineno}: duplicate {key}")
        values[key] = val
    return values


def normalize_host(host, bracketed, label):
    if bracketed:
        try:
            return ipaddress.IPv6Address(host).compressed
        except ipaddress.AddressValueError as exc:
            raise ValidationError(f"invalid IPv6 host for {label}") from exc
    try:
        return ipaddress.ip_address(host).compressed
    except ValueError:
        normalized = host.rstrip(".").lower()
        if not normalized:
            raise ValidationError(f"empty host for {label}")
        return normalized


def parse_host_port(authority, default_port, label):
    if not authority or any(c.isspace() for c in authority) or "@" in authority:
        raise ValidationError(f"invalid host:port for {label}")
    if authority.startswith("["):
        end = authority.find("]")
        if end == -1:
            raise ValidationError(f"invalid IPv6 host for {label}")
        host = authority[1:end]
        rest = authority[end + 1 :]
        if not host:
            raise ValidationError(f"empty host for {label}")
        if rest:
            if not rest.startswith(":"):
                raise ValidationError(f"invalid port syntax for {label}")
            port_str = rest[1:]
        else:
            port_str = None
        norm_host = normalize_host(host, True, label)
    else:
        if authority.count(":") > 1:
            raise ValidationError(f"invalid host:port for {label}")
        if ":" in authority:
            host, port_str = authority.split(":", 1)
        else:
            host, port_str = authority, None
        if not host:
            raise ValidationError(f"empty host for {label}")
        norm_host = normalize_host(host, False, label)
    if port_str is None:
        if default_port is None:
            raise ValidationError(f"missing port for {label}")
        port = default_port
    else:
        if not PORT_RE.fullmatch(port_str):
            raise ValidationError(f"invalid port for {label}")
        port = int(port_str)
        if not 1 <= port <= 65535:
            raise ValidationError(f"port out of range for {label}")
    return (norm_host, port)


def parse_url_authority(name, value, is_base, source):
    label = f"{name} in {source}"
    if any(c.isspace() for c in value):
        raise ValidationError(f"{label} contains whitespace")
    if is_base and value.endswith("/"):
        raise ValidationError(f"{label} must not end with a trailing '/'")
    if not (value.startswith("http://") or value.startswith("https://")):
        raise ValidationError(f"{label} must start with http:// or https://")
    try:
        parts = urlsplit(value)
    except ValueError as exc:
        raise ValidationError(f"{label} is not a valid URL") from exc
    if "@" in parts.netloc:
        raise ValidationError(f"{label} must not contain userinfo")
    if is_base and ("?" in value or "#" in value):
        raise ValidationError(f"{label} must be a base URL without query or fragment")
    default_port = 80 if parts.scheme == "http" else 443
    return parse_host_port(parts.netloc, default_port, label)


def parse_endpoint(name, value, source):
    if name in URLS:
        return parse_url_authority(name, value, name in BASE_URLS and source == "regtest", source)
    label = f"{name} in {source}"
    if "://" in value or "/" in value:
        raise ValidationError(f"{label} must be host:port without a scheme or path")
    return parse_host_port(value, None, label)


def main(argv):
    if len(argv) not in (2, 3):
        raise ValidationError("usage: regtest-env.sh <regtest-env> [local-env]")
    regtest_path = argv[1]
    local_path = argv[2] if len(argv) == 3 else None

    if not os.path.lexists(regtest_path):
        raise ValidationError(f"regtest env file not found: {regtest_path}")
    regtest_env = parse_dotenv(regtest_path, reject_duplicates=True)

    missing = [key for key in REQUIRED if not regtest_env.get(key)]
    if missing:
        raise ValidationError(f"{regtest_path}: missing or empty: {', '.join(missing)}")

    regtest_authorities = {
        key: parse_endpoint(key, regtest_env[key], "regtest") for key in ENDPOINTS
    }
    if not PUBKEY_RE.fullmatch(regtest_env["TENDER_FW_LSP_NODE_ID"]):
        raise ValidationError(
            "TENDER_FW_LSP_NODE_ID in regtest must be 66 hex digits starting with 02 or 03"
        )

    if local_path is not None and os.path.lexists(local_path):
        local_env = parse_dotenv(local_path, reject_duplicates=False)
        local_authorities = {}
        for key in ENDPOINTS:
            val = local_env.get(key, "")
            if val:
                local_authorities[key] = parse_endpoint(key, val, local_path)
        for reg_key, reg_auth in regtest_authorities.items():
            for loc_key, loc_auth in local_authorities.items():
                if reg_auth == loc_auth:
                    raise ValidationError(
                        f"regtest {reg_key} shares host:port with {local_path}'s {loc_key}"
                    )
        local_node = local_env.get("TENDER_FW_LSP_NODE_ID", "")
        if local_node and regtest_env["TENDER_FW_LSP_NODE_ID"].lower() == local_node.lower():
            raise ValidationError(
                f"regtest TENDER_FW_LSP_NODE_ID matches {local_path}'s TENDER_FW_LSP_NODE_ID"
            )

    for key in REQUIRED:
        print(f"{key}={shlex.quote(regtest_env[key])}")


if __name__ == "__main__":
    try:
        main(sys.argv)
    except ValidationError as exc:
        print(f"regtest-env: {exc}", file=sys.stderr)
        sys.exit(1)
PY
