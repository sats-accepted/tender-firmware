#!/usr/bin/env python3
# Spec 05: drives the host program against a regtest stack.

import argparse
import functools
import json
import os
import re
import subprocess
import sys
import threading
import time
from dataclasses import dataclass, field
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

CONNECTED_S = 300
ADDRESS_S = 60
LOGGED_S = 10
RECORDED_S = 90
PAYMENT_S = 120
PAID_S = 60
SPLICE_S = 120
MEMPOOL_S = 60
BALANCE_S = 260
POLL_S = 1.0
ESTIMATE_S = 30
# Past the 15 s the screen waits for a page (spec 01).
ACTIVITY_S = 20
# From a page's log line, written before the UI has it, to its redraw.
SETTLE_S = 2.0
# Entries on one screen of the activity list (spec 01).
ACTIVITY_ROWS = 5
# The smoke test's receive and splice-in, and the send test's sends.
MIN_ACTIVITY_ENTRIES = 3
SHOTS = 5
# Past the 60 s of inactivity after which the screen sleeps (spec 01).
SLEEP_S = 75
BOOT_S = 60
# The radio coming up and its first scan.
SCAN_S = 60
# Past the 15 s the station has to associate (spec 02).
JOIN_S = 60
# The board's staging buffer (spec 05, Protocol).
SCAN_TEXT_MAX = 2048

EXPECTED_CLOSE_DELAY = 1440
JIT_INVOICE_SATS = 2000
JIT_FEE_MSAT = 20_000
# Covers `send` and `onchain-send` while keeping 1% channel reserve below the LSP's 1,980 sat side.
SPLICE_DEPOSIT_SATS = 100_000
SPLICE_DEPOSIT_BTC = "0.001"
MAX_SPLICE_FEE_SATS = 10_000
MAX_SWEEP_FEE_MSAT = 10_000_000
FIXED_SEND_SATS = 500
AMOUNTLESS_SEND_SATS = 300
# Both sends and their fees, with room to spare.
MIN_SEND_SPENDABLE_MSAT = 1_000_000
ONCHAIN_SEND_SATS = 50_000
ONCHAIN_SEND_BTC = "0.0005"
ONCHAIN_CANCEL_SATS = 1000
# The on-chain send, its fee bound and the channel reserve.
MIN_ONCHAIN_SPENDABLE_MSAT = 65_000_000
ONCHAIN_RBF_SATS = 10_000
ONCHAIN_RBF_BTC = "0.0001"
ONCHAIN_RBF_INITIAL_RATE = "0.5"
ONCHAIN_RBF_BUMP_RATE = "2.5"
MIN_ONCHAIN_RBF_SPENDABLE_MSAT = 15_000_000
# Past the 400 ms guard on `Pay` (spec 01) and the redraws before and after it.
GUARD_S = 2.0
GARBAGE_QR = "not-a-payment-request"
TEST_PIN = "123456"
WRONG_PIN = "654321"
# Cooldown after each of the first four wrong PINs, the last one a lockout (spec 07).
WRONG_COOLDOWNS_S = [0, 0, 0, 30]

# The header bar, blank on every screen: a tap there only wakes a sleeping one.
WAKE = (160, 20)
# The centre of each button and key on the 320x480 panel.
RECEIVE = (83, 444)
ADDRESS = (160, 444)
INVOICE = (260, 444)
BACK = (160, 444)
SEND = (237, 444)
# The two-button bar: Back or Cancel on the left, ScanAgain, Next, Pay or Remove on the right.
LEFT = (83, 444)
RIGHT = (237, 444)
# Center third of a three-button bar: `Send all` on SendAmount, `Type address` on CameraFailed.
SEND_ALL = (160, 444)
# `Next`, the right of `Back`, `Send all` and `Next` on the on-chain amount screen.
ONCHAIN_NEXT = (263, 444)
# `Custom` on the single-tier regtest Confirm screen (`CUSTOM_BTN_SINGLE_Y = 255`, h=36).
ONCHAIN_CUSTOM_SINGLE = (160, 273)
# Decimal fee-rate keypad shared by CustomFee and Bump Rate (`KEYPAD_TOP = 192`, h=48, gap=6).
RATE_KEYS = {
    ".": (59, 378),
    "0": (160, 378),
    "1": (59, 216),
    "2": (160, 216),
    "3": (261, 216),
    "4": (59, 270),
    "5": (160, 270),
    "6": (261, 270),
    "7": (59, 324),
    "8": (160, 324),
    "9": (261, 324),
}
# The status screen's menu icon, the menu's Activity button, and the activity list's controls.
MENU = (284, 72)
ACTIVITY = (160, 104)
ACTIVITY_TOGGLE = (268, 68)
ACTIVITY_ROW_0 = (160, 122)
# Back on a list of more than one screen, left of Prev and Next.
ACTIVITY_BACK_PAGED = (57, 444)
# The menu's PIN button, and the PIN manage screen's two.
MENU_PIN = (160, 284)
CHANGE_PIN = (160, 164)
REMOVE_PIN = (160, 224)
# A shop till's first boot: the welcome card, setup's Scan QR, and onboarding's screens. Join
# is `RIGHT`.
SHOP_TILL = (160, 164)
SCAN_QR = (260, 68)
CURRENCY_USD = (83, 140)
SET_PIN = (160, 224)
CREATE_WALLET = (160, 224)
BACK_UP_LATER = (83, 444)
# The menu's More button, its second page's Back up seed button, and the seed words' I saved it.
MENU_MORE = (160, 344)
BACK_UP_SEED = (160, 344)
WRITTEN_DOWN = (237, 444)
# Shop Till menu and More / Auto-sweep buttons (320x480 panel).
ACTIVITY_MERCHANT = (83, 104)
SEND_MERCHANT = (237, 104)
MORE_MODE = (160, 104)
MODE_SHOP_TILL = (160, 104)
MODE_PERSONAL = (160, 164)
MORE_AUTO_SWEEP_MERCHANT = (237, 164)
SWEEP_CHANGE = (83, 324)
SWEEP_REMOVE = (237, 324)
SWEEP_SCAN_QR = (83, 384)
SWEEP_NOW = (83, 384)
SWEEP_PAUSE = (237, 384)
# Auto-sweep regtest stage parameters (msat).
SWEEP_CLAMP_MAX_SATS = 25_000
SWEEP_CLAMP_MAX_MSAT = SWEEP_CLAMP_MAX_SATS * 1000
SWEEP_FUND_SATS = 40_000
SWEEP_RECEIVE_SATS = 10_000
SWEEP_PAUSED_RECEIVE_SATS = 5_000
SWEEP_RESOLVE_S = 35
SWEEP_QUIET_S = 5.0
# Manual LNURL-pay and Lightning Send-All regtest stage parameters.
LNURL_EXACT_SATS = 500
LNURL_FIXED_SATS = 1_000
LNURL_FIXED_MSAT = LNURL_FIXED_SATS * 1000
LNURL_CLAMP_MAX_SATS = 2_000
LNURL_CLAMP_MAX_MSAT = LNURL_CLAMP_MAX_SATS * 1000
LNURL_HIGHMIN_SATS = 500_000
LNURL_HIGHMIN_MSAT = LNURL_HIGHMIN_SATS * 1000
LNURL_SLOW_DELAY_S = 5.0
MIN_LNURL_SEND_SPENDABLE_MSAT = 10_000_000
# Official BOLT 11 mainnet test vector; triggers LnurlVerifyError::Network on regtest.
MAINNET_BOLT11_VECTOR = (
    "lnbc2500u1pvjluezsp5zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zygspp5qqqsyqcyq5rqwz"
    "qfqqqsyqcyq5rqwzqfqqqsyqcyq5rqwzqfqypqdq5xysxxatsyp3k7enxv4jsxqzpu9qrsgquk0rl77nj30yxdy8j9vdx85f"
    "kpmdla2087ne0xh8nhedh8w27kyke0lp53ut353s06fv3qfegext0eh0ymjpf39tuven09sam30g4vgpfna3rh"
)
# The keypad of the amount and PIN screens.
KEYS = {
    "0": (160, 384),
    "1": (59, 216),
    "2": (160, 216),
    "3": (261, 216),
    "4": (59, 272),
    "5": (160, 272),
    "6": (261, 272),
    "7": (59, 328),
    "8": (160, 328),
    "9": (261, 328),
}

REQUIRED_ENV_KEYS = (
    "REGTEST_BITCOIND_RPC",
    "REGTEST_BITCOIND_RPC_USER",
    "REGTEST_BITCOIND_RPC_PASSWORD",
    "REGTEST_LSP_GRPC",
    "REGTEST_LSP_TLS_CERT",
    "REGTEST_LSP_MACAROON",
    "REGTEST_PAYER_GRPC",
    "REGTEST_PAYER_TLS_CERT",
    "REGTEST_PAYER_MACAROON",
)

CHARSET = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"
BECH32_CONST = 1
BECH32M_CONST = 0x2BC830A3
# A signature's 65 bytes and the checksum, in 5-bit words (BOLT 11).
SIGNATURE, CHECKSUM, TIMESTAMP = 104, 6, 7
MSAT_PER = {"": 10**11, "m": 10**8, "u": 10**5, "n": 10**2}

KEY_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
PORT_RE = re.compile(r"[0-9]{1,5}")
REPORT_RE = re.compile(r"(ok|failed) [a-z]+ at=([0-9]+) ms=[0-9]+(?:: | )?(.*)")
# Not ", spendable ": LDK's channelmonitor logs "marked for spending, spendable at height N".
STATUS_NEEDLE = ", balance synced at "
STATUS_RE = re.compile(
    r"node ([0-9a-f]{66}): running (true|false), lsp_connected (true|false), "
    r".*?, spendable ([0-9]+) msat pending ([0-9]+) msat held ([0-9,]+) sat "
    r"uncounted (true|false),"
)
RECORDED_RE = re.compile(
    r"recorded: ([0-9,]+) sat, LSP fee ([0-9]+) msat, ([0-9]+) characters$"
)
PAID_RE = re.compile(r"paid: ([0-9]+) msat received, ([0-9]+) msat withheld$")
PENDING_PARTS_RE = re.compile(r"balance read: pending [0-9]+ msat in [0-9]+ parts: (.*)$")
PENDING_ITEM_RE = re.compile(r"([a-z_]+) ([0-9]+) msat")
PARSE_OK_RE = re.compile(r"send parse ok: amount=([0-9]+|none) msat$")
PARSE_LNURL_OK_RE = re.compile(r"send parse ok: lnurl min=([0-9]+) max=([0-9]+) msat$")
PARSE_REFUSED_RE = re.compile(r"send parse refused: ([A-Za-z0-9]+)$")
LNURL_PREPARE_OK_RE = re.compile(
    r"send lnurl prepare ok: amount=([0-9]+) msat max_fee=([0-9]+) msat clamped=(true|false)$"
)
LNURL_PREPARE_REFUSED_RE = re.compile(
    r"send lnurl prepare refused \(([A-Za-z0-9]+)\) for ticket [0-9]+$"
)
SEND_PREPARE_REFUSED_RE = re.compile(
    r"send prepare refused: ([A-Za-z0-9]+) for ticket [0-9]+$"
)
BOLT11_SEND_ALL_OK_RE = re.compile(
    r"bolt11 send-all ok: amount=([0-9]+) msat max_fee=([0-9]+) msat for ticket [0-9]+$"
)
BOLT11_SEND_ALL_REFUSED_RE = re.compile(
    r"bolt11 send-all refused: ([A-Za-z0-9]+) for ticket [0-9]+$"
)
ATTEMPT_RE = re.compile(r"send attempt: amount=([0-9]+) msat max_fee=([0-9]+) msat$")
SUCCEEDED_RE = re.compile(r"send succeeded: amount=([0-9]+) msat fee=([0-9]+|unknown) msat$")
REFUSED_RE = re.compile(r"send refused: ([A-Za-z0-9]+) retryable=(true|false)$")
FAILED_RE = re.compile(r"send failed: reason=([A-Za-z0-9]+)$")
ONCHAIN_PARSE_OK_RE = re.compile(r"onchain parse ok: asked=([0-9]+|none) sat$")
ONCHAIN_ATTEMPT_RE = re.compile(
    r"onchain send attempt: amount=([0-9]+) sat "
    r"rate=[0-9]+(?:\.[0-9]{1,3})? sat/vB below_estimate=(?:true|false) dup=refuse$"
)
ONCHAIN_CONFIRMING_RE = re.compile(
    r"onchain send confirming: amount=([0-9]+|unknown) sat fee=([0-9]+|unknown) sat "
    r"txid=([0-9a-f]{64})$"
)
BUMP_BUMPED_RE = re.compile(r"onchain-bumped txid=([0-9a-f]{64}) fee_msat=([0-9]+|unknown)$")
BUMP_CONFIRMED_RE = re.compile(r"onchain-bump-confirmed txid=([0-9a-f]{64})$")
BUMP_REFUSED_RE = re.compile(
    r"bump refused: ([A-Za-z0-9]+)(?: \([A-Za-z0-9]+\)| reason=[A-Za-z0-9]+)? "
    r"retryable=(true|false)$"
)

ESTIMATE_RE = re.compile(r"Est\. fee (<1 sat|[0-9,]+ sat|unavailable) for ticket [0-9]+$")
ACTIVITY_PAGE_RE = re.compile(r"activity page of ([0-9]+) entries for ticket [0-9]+$")
PIN_STATE_RE = re.compile(r"owner PIN: (damaged|set|unknown|unset)$")
PIN_STORED_RE = re.compile(r"pin stored \(([0-9]+) ms\)$")
PIN_VERIFIED_RE = re.compile(r"pin verified \(([0-9]+) ms\)$")
PIN_WRONG_RE = re.compile(r"pin wrong: attempts=([0-9]+), cooldown=([0-9]+)s \(([0-9]+) ms\)$")
PIN_REMOVED_RE = re.compile(r"pin removed$")
SWEEP_RESOLVE_REFUSED_RE = re.compile(r"auto-sweep: resolve refused \(([A-Za-z0-9]+)\)$")
SWEEP_HANDED_OVER_RE = re.compile(r"auto-sweep: handed over \(([0-9]+) msat\)$")
SWEEP_SUCCEEDED_RE = re.compile(r"auto-sweep: succeeded \(([0-9]+) msat\)$")

QR_PREFIX = "bitcoin:?lightning="
# The boot ROM's line, one at every reset.
ROM_RESET = "rst:0x"


class DriverError(Exception):
    pass


class EnvError(DriverError):
    pass


class ProtocolError(DriverError):
    pass


class ChannelError(DriverError):
    pass


class BalanceError(DriverError):
    pass


class PollTimeoutError(DriverError):
    pass


class CaseFailed(DriverError):
    pass


class Stop(DriverError):
    pass


@dataclass(frozen=True)
class RegtestEnv:
    bitcoind_host: str
    bitcoind_port: int
    bitcoind_rpc_user: str
    bitcoind_rpc_password: str
    lsp_grpc: str
    lsp_tls_cert: str
    lsp_macaroon: str
    payer_grpc: str
    payer_tls_cert: str
    payer_macaroon: str
    # Holds the network's password, so it stays out of `repr` and of every error.
    wifi_qr: str | None = field(default=None, repr=False)


@dataclass(frozen=True)
class Bolt11:
    currency: str
    msat: int
    payment_hash: str


@dataclass(frozen=True)
class StatusSnapshot:
    node_id: str
    running: bool
    lsp_connected: bool
    spendable_msat: int
    pending_msat: int
    held_sats: int
    uncounted: bool


@dataclass(frozen=True)
class ChannelInfo:
    user_channel_id: str
    counterparty_node_id: str
    channel_id: str
    confirmations: int
    is_usable: bool
    force_close_spend_delay: int | None
    funding_txid: str | None = None


@dataclass(frozen=True)
class Invoice:
    bolt11: str
    payment_hash: str


@dataclass(frozen=True)
class Succeeded:
    amount_msat: int
    fee_msat: int | None


@dataclass(frozen=True)
class Refused:
    variant: str
    retryable: bool


@dataclass(frozen=True)
class Failed:
    reason: str


@dataclass(frozen=True)
class Confirming:
    amount_sats: int | None
    fee_sats: int | None
    txid: str


@dataclass(frozen=True)
class Bumped:
    fee_msat: int | None
    txid: str


@dataclass(frozen=True)
class BumpConfirmed:
    txid: str


@dataclass(frozen=True)
class BumpRefused:
    retryable: bool
    variant: str


@dataclass(frozen=True)
class Codes:
    """The texts of a screen's QR codes, and what a code that did not read says."""

    texts: tuple
    unreadable: str


@dataclass(frozen=True)
class Report:
    ok: bool
    at: int
    rest: str


def key(digit):
    return KEYS[digit]


def _strip_comment(rest, line_no, source):
    stripped = rest.lstrip(" \t")
    if stripped and not stripped.startswith("#"):
        raise EnvError(f"{source}:{line_no}: unexpected trailing characters")


def _parse_env_value(raw, key_name, line_no, source):
    raw = raw.lstrip(" \t")
    if not raw:
        return ""
    if raw[0] == "'":
        end = raw.find("'", 1)
        if end == -1:
            raise EnvError(f"{source}:{line_no}: unterminated single quote for {key_name}")
        _strip_comment(raw[end + 1 :], line_no, source)
        return raw[1:end]
    if raw[0] == '"':
        chars = []
        i = 1
        while i < len(raw):
            ch = raw[i]
            if ch in ("$", "`"):
                raise EnvError(
                    f"{source}:{line_no}: shell expansion rejected in {key_name}"
                )
            if ch == "\\":
                if i + 1 >= len(raw):
                    raise EnvError(
                        f"{source}:{line_no}: trailing backslash in {key_name}"
                    )
                nxt = raw[i + 1]
                chars.append({"n": "\n", "t": "\t"}.get(nxt, nxt))
                i += 2
                continue
            if ch == '"':
                _strip_comment(raw[i + 1 :], line_no, source)
                return "".join(chars)
            chars.append(ch)
            i += 1
        raise EnvError(f"{source}:{line_no}: unterminated double quote for {key_name}")
    chars = []
    i = 0
    while i < len(raw):
        ch = raw[i]
        if ch in ("$", "`"):
            raise EnvError(f"{source}:{line_no}: shell expansion rejected in {key_name}")
        if ch == "\\":
            if i + 1 >= len(raw):
                raise EnvError(f"{source}:{line_no}: trailing backslash in {key_name}")
            chars.append(raw[i + 1])
            i += 2
            continue
        if ch in (" ", "\t"):
            _strip_comment(raw[i:], line_no, source)
            break
        chars.append(ch)
        i += 1
    return "".join(chars)


def parse_host_port(value, label):
    """Parse host:port or [ipv6]:port with strict ASCII port validation."""
    if any(ch.isspace() or ord(ch) < 0x20 for ch in value):
        raise EnvError(f"{label}: whitespace or control character in host:port")
    if value.startswith("["):
        end = value.find("]")
        if end == -1 or end + 2 >= len(value) or value[end + 1] != ":":
            raise EnvError(f"{label}: malformed bracketed IPv6 host:port")
        host, port_text = value[1:end], value[end + 2 :]
    else:
        host, sep, port_text = value.rpartition(":")
        if not sep or ":" in host:
            raise EnvError(f"{label}: expected host:port")
    if not host:
        raise EnvError(f"{label}: empty host")
    if not PORT_RE.fullmatch(port_text):
        raise EnvError(f"{label}: invalid port")
    port = int(port_text)
    if not 1 <= port <= 65535:
        raise EnvError(f"{label}: port out of range 1..65535")
    return host, port


def parse_env_text(text, source="<env>"):
    """Parse a dotenv/export file into a validated RegtestEnv."""
    values = {}
    for line_no, raw_line in enumerate(text.splitlines(), start=1):
        line = raw_line.strip(" \t\r")
        if not line or line.startswith("#"):
            continue
        if line.startswith("export ") or line.startswith("export\t"):
            line = line[6:].lstrip(" \t")
        name, sep, rest = line.partition("=")
        if not sep:
            raise EnvError(f"{source}:{line_no}: expected KEY=VALUE")
        name = name.rstrip(" \t")
        if not KEY_RE.fullmatch(name):
            raise EnvError(f"{source}:{line_no}: invalid key name")
        if name in values:
            raise EnvError(f"{source}:{line_no}: duplicate key {name}")
        values[name] = _parse_env_value(rest, name, line_no, source)
    missing = [key_name for key_name in REQUIRED_ENV_KEYS if not values.get(key_name)]
    if missing:
        raise EnvError(f"{source}: missing or empty required keys: {', '.join(missing)}")
    bitcoind_host, bitcoind_port = parse_host_port(
        values["REGTEST_BITCOIND_RPC"], "REGTEST_BITCOIND_RPC"
    )
    parse_host_port(values["REGTEST_LSP_GRPC"], "REGTEST_LSP_GRPC")
    parse_host_port(values["REGTEST_PAYER_GRPC"], "REGTEST_PAYER_GRPC")
    return RegtestEnv(
        bitcoind_host=bitcoind_host,
        bitcoind_port=bitcoind_port,
        bitcoind_rpc_user=values["REGTEST_BITCOIND_RPC_USER"],
        bitcoind_rpc_password=values["REGTEST_BITCOIND_RPC_PASSWORD"],
        lsp_grpc=values["REGTEST_LSP_GRPC"],
        lsp_tls_cert=values["REGTEST_LSP_TLS_CERT"],
        lsp_macaroon=values["REGTEST_LSP_MACAROON"],
        payer_grpc=values["REGTEST_PAYER_GRPC"],
        payer_tls_cert=values["REGTEST_PAYER_TLS_CERT"],
        payer_macaroon=values["REGTEST_PAYER_MACAROON"],
        wifi_qr=values.get("REGTEST_WIFI_QR") or None,
    )


def parse_env_file(path):
    try:
        with open(path, encoding="utf-8") as handle:
            content = handle.read()
    except UnicodeDecodeError as error:
        raise EnvError(f"cannot decode env file {path}: invalid UTF-8") from error
    except OSError as error:
        raise EnvError(f"cannot read env file {path}: {error}") from error
    return parse_env_text(content, source=path)


def polymod(values):
    """BIP-173/350 checksum."""
    generator = (0x3B6A57B2, 0x26508E6D, 0x1EA119FA, 0x3D4233DD, 0x2A1462B3)
    check = 1
    for value in values:
        top = check >> 25
        check = (check & 0x1FFFFFF) << 5 ^ value
        for bit, term in enumerate(generator):
            check ^= term if top >> bit & 1 else 0
    return check


def hrp_expand(hrp):
    return [ord(ch) >> 5 for ch in hrp] + [0] + [ord(ch) & 31 for ch in hrp]


def convert_bits(data, from_bits, to_bits, pad=False):
    acc = 0
    bits = 0
    out = []
    maxv = (1 << to_bits) - 1
    for value in data:
        if value < 0 or (value >> from_bits):
            raise ProtocolError("bech32 value out of range")
        acc = (acc << from_bits) | value
        bits += from_bits
        while bits >= to_bits:
            bits -= to_bits
            out.append((acc >> bits) & maxv)
    if pad:
        if bits:
            out.append((acc << (to_bits - bits)) & maxv)
    elif bits >= from_bits or ((acc << (to_bits - bits)) & maxv):
        raise ProtocolError("invalid bech32 padding")
    return bytes(out)


def encode_bech32(hrp, words):
    """Encode 5-bit `words` with `hrp` using standard Bech32 (BIP-173)."""
    checksum_words = list(words) + [0] * 6
    mod = polymod(hrp_expand(hrp) + checksum_words) ^ BECH32_CONST
    checksum = [(mod >> 5 * (5 - idx)) & 31 for idx in range(6)]
    return hrp + "1" + "".join(CHARSET[word] for word in list(words) + checksum)


def encode_lnurl(url):
    """Encode an ASCII HTTP(S) URL as a lowercase LUD-01 `lnurl1...` string."""
    try:
        raw = url.encode("ascii")
    except UnicodeEncodeError as error:
        raise ProtocolError(f"LNURL URL is not ASCII: {url!r}") from error
    if not raw:
        raise ProtocolError("LNURL URL is empty")
    return encode_bech32("lnurl", convert_bits(raw, 8, 5, pad=True))


def decode_bolt11(invoice):
    """Decode currency, amount, and payment hash of a lowercase BOLT 11 invoice."""
    hrp, separator, data = invoice.rpartition("1")
    if (
        not separator
        or not hrp
        or invoice != invoice.lower()
        or any(character not in CHARSET for character in data)
        or len(data) < TIMESTAMP + SIGNATURE + CHECKSUM
    ):
        raise ProtocolError(f"{invoice!r} is no lowercase bech32 invoice")
    words = [CHARSET.index(character) for character in data]
    if polymod(hrp_expand(hrp) + words) != BECH32_CONST:
        raise ProtocolError(f"{invoice!r} fails its checksum")
    prefix = re.fullmatch(r"ln([a-z]+)([0-9]+)([munp]?)", hrp)
    if prefix is None:
        raise ProtocolError(f"{invoice!r} names no amount")
    currency, digits, multiplier = prefix.groups()
    if multiplier == "p":
        if not digits.endswith("0"):
            raise ProtocolError(f"{invoice!r} names a fraction of a millisatoshi")
        msat = int(digits) // 10
    else:
        msat = int(digits) * MSAT_PER[multiplier]
    fields = words[TIMESTAMP : -(SIGNATURE + CHECKSUM)]
    at, hashes = 0, []
    while at + 3 <= len(fields):
        kind, length = fields[at], fields[at + 1] * 32 + fields[at + 2]
        value = fields[at + 3 : at + 3 + length]
        # `p`, 52 words: the payment hash. A reader skips one of another length (BOLT 11).
        if kind == 1 and length == 52 and len(value) == 52:
            hashes.append(value)
        at += 3 + length
    if at != len(fields) or len(hashes) != 1:
        raise ProtocolError(f"{invoice!r} has no one payment hash in whole fields")
    bits = functools.reduce(lambda total, word: total << 5 | word, hashes[0], 0)
    return Bolt11(currency, msat, f"{bits >> 4:064x}")


def validate_regtest_invoice(codes, logged_bolt11, expected_sats):
    """Validate an invoice QR payload against its console line and expected regtest amount."""
    if len(codes) != 1 or not codes[0].startswith(QR_PREFIX):
        raise ProtocolError(f"screen codes {codes!r} are not {QR_PREFIX}<INVOICE>")
    payload = codes[0].removeprefix(QR_PREFIX)
    if not payload or payload != payload.upper():
        raise ProtocolError(f"QR invoice payload is not uppercase: {payload!r}")
    bolt11 = payload.lower()
    if bolt11 != logged_bolt11.lower():
        raise ProtocolError("QR invoice does not match console invoice")
    decoded = decode_bolt11(bolt11)
    if decoded.currency != "bcrt":
        raise ProtocolError(f"expected bcrt currency, got {decoded.currency!r}")
    expected_msat = expected_sats * 1000
    if decoded.msat != expected_msat:
        raise ProtocolError(f"expected {expected_msat} msat, got {decoded.msat} msat")
    return decoded


def decode_segwit_address(address):
    """Decode a lowercase BIP-173/350 segwit address into (hrp, version, program)."""
    if not address or len(address) > 90 or address != address.lower():
        raise ProtocolError(f"{address!r} is no lowercase segwit address")
    hrp, separator, data = address.rpartition("1")
    if not separator or not hrp or len(data) < 7:
        raise ProtocolError(f"{address!r} is malformed")
    if any(character not in CHARSET for character in data):
        raise ProtocolError(f"{address!r} has invalid bech32 characters")
    words = [CHARSET.index(character) for character in data]
    version = words[0]
    if not 0 <= version <= 16:
        raise ProtocolError(f"{address!r} has invalid witness version {version}")
    expected_const = BECH32_CONST if version == 0 else BECH32M_CONST
    if polymod(hrp_expand(hrp) + words) != expected_const:
        raise ProtocolError(f"{address!r} fails its bech32 checksum")
    program = convert_bits(words[1:-6], 5, 8, pad=False)
    if not 2 <= len(program) <= 40:
        raise ProtocolError(f"{address!r} has invalid witness program length")
    if version == 0 and len(program) not in (20, 32):
        raise ProtocolError(f"{address!r} has invalid v0 witness program length")
    return hrp, version, program


def validate_regtest_address(codes, logged_address):
    """Validate an on-chain address QR payload against its console line on regtest."""
    hrp, _, _ = decode_segwit_address(logged_address)
    if hrp != "bcrt":
        raise ProtocolError(f"expected bcrt address HRP, got {hrp!r}")
    expected_qr = (f"bitcoin:{logged_address.upper()}",)
    if codes != expected_qr:
        raise ProtocolError(f"screen codes {codes!r} do not match {expected_qr!r}")
    return logged_address


def parse_status_line(line):
    match = STATUS_RE.search(line)
    if match is None:
        raise ProtocolError(f"no status snapshot in {line!r}")
    return StatusSnapshot(
        node_id=match[1],
        running=match[2] == "true",
        lsp_connected=match[3] == "true",
        spendable_msat=int(match[4]),
        pending_msat=int(match[5]),
        held_sats=int(match[6].replace(",", "")),
        uncounted=match[7] == "true",
    )


def parse_recorded_line(line):
    match = RECORDED_RE.search(line)
    if match is None:
        raise ProtocolError(f"no recorded invoice fields in {line!r}")
    return int(match[1].replace(",", "")), int(match[2]), int(match[3])


def parse_paid_line(line):
    match = PAID_RE.search(line)
    if match is None:
        raise ProtocolError(f"no paid invoice fields in {line!r}")
    return int(match[1]), int(match[2])


def parse_pending_parts(line):
    match = PENDING_PARTS_RE.search(line)
    if match is None:
        raise ProtocolError(f"no pending parts in {line!r}")
    body = match[1].strip()
    if body == "none":
        return {}
    parts = {}
    for item in body.split(", "):
        parsed = PENDING_ITEM_RE.fullmatch(item)
        if parsed is None:
            raise ProtocolError(f"malformed pending part {item!r} in {line!r}")
        reason, amount = parsed[1], int(parsed[2])
        parts[reason] = parts.get(reason, 0) + amount
    return parts


def _fields(pattern, line, what):
    match = pattern.search(line.rstrip())
    if match is None:
        raise ProtocolError(f"no {what} in {line!r}")
    return match.groups()


def parse_parse_ok_line(line):
    """The invoice's amount in msat, `None` if it names none."""
    (amount,) = _fields(PARSE_OK_RE, line, "parsed invoice")
    return None if amount == "none" else int(amount)


def parse_lnurl_parse_ok_line(line):
    """The LNURL target's `(min_msat, max_msat)` bounds."""
    low, high = _fields(PARSE_LNURL_OK_RE, line, "parsed lnurl")
    return int(low), int(high)


def parse_parse_refused_line(line):
    return _fields(PARSE_REFUSED_RE, line, "parse refusal")[0]


def parse_lnurl_prepare_ok_line(line):
    """The prepared LNURL `(amount_msat, max_fee_msat, clamped)` tuple."""
    amount, max_fee, clamped = _fields(LNURL_PREPARE_OK_RE, line, "prepared lnurl")
    return int(amount), int(max_fee), clamped == "true"


def parse_lnurl_prepare_refused_line(line):
    return _fields(LNURL_PREPARE_REFUSED_RE, line, "lnurl prepare refusal")[0]


def parse_send_prepare_refused_line(line):
    return _fields(SEND_PREPARE_REFUSED_RE, line, "send prepare refusal")[0]


def parse_bolt11_send_all_ok_line(line):
    """The prepared BOLT 11 Send-All `(amount_msat, max_fee_msat)` tuple."""
    amount, max_fee = _fields(BOLT11_SEND_ALL_OK_RE, line, "bolt11 send-all")
    return int(amount), int(max_fee)


def parse_bolt11_send_all_refused_line(line):
    return _fields(BOLT11_SEND_ALL_REFUSED_RE, line, "bolt11 send-all refusal")[0]


def parse_attempt_line(line):
    amount, max_fee = _fields(ATTEMPT_RE, line, "send attempt")
    return int(amount), int(max_fee)


def parse_outcome_line(line):
    """How a send ended, `None` for a line that ends none."""
    line = line.rstrip()
    if match := SUCCEEDED_RE.search(line):
        fee = None if match[2] == "unknown" else int(match[2])
        return Succeeded(int(match[1]), fee)
    if match := REFUSED_RE.search(line):
        return Refused(match[1], match[2] == "true")
    if match := FAILED_RE.search(line):
        return Failed(match[1])
    return None


def parse_onchain_parse_ok_line(line):
    """The address's asked amount in sat, `None` if it asks for none."""
    (asked,) = _fields(ONCHAIN_PARSE_OK_RE, line, "parsed address")
    return None if asked == "none" else int(asked)


def parse_onchain_attempt_line(line):
    """The exact amount of a first on-chain attempt."""
    return int(_fields(ONCHAIN_ATTEMPT_RE, line, "first on-chain attempt")[0])


def parse_onchain_outcome_line(line):
    """How an on-chain send ended, `None` for a line that ends none."""
    line = line.rstrip()
    if match := ONCHAIN_CONFIRMING_RE.search(line):
        amount, fee = (None if word == "unknown" else int(word) for word in match.group(1, 2))
        return Confirming(amount, fee, match[3])
    return parse_outcome_line(line)


def parse_bump_outcome_line(line):
    """How an on-chain fee bump ended, `None` for a line that ends none."""
    line = line.rstrip()
    if match := BUMP_BUMPED_RE.search(line):
        fee = None if match[2] == "unknown" else int(match[2])
        return Bumped(fee, match[1])
    if match := BUMP_CONFIRMED_RE.search(line):
        return BumpConfirmed(match[1])
    if match := BUMP_REFUSED_RE.search(line):
        return BumpRefused(match[2] == "true", match[1])
    return None


def rate_points(text):
    """The tap points on the decimal fee-rate keypad for `text`."""
    return [RATE_KEYS[ch] for ch in text]


def parse_estimate_line(line):
    """The routing fee estimate as the screen words it."""
    return _fields(ESTIMATE_RE, line, "fee estimate")[0]


def parse_activity_page_line(line):
    return int(_fields(ACTIVITY_PAGE_RE, line, "activity page")[0])


def parse_pin_state_line(line):
    return _fields(PIN_STATE_RE, line, "PIN state")[0]


def parse_pin_stored_line(line):
    return int(_fields(PIN_STORED_RE, line, "stored PIN")[0])


def parse_pin_verified_line(line):
    return int(_fields(PIN_VERIFIED_RE, line, "verified PIN")[0])


def parse_pin_wrong_line(line):
    """The attempts counted, the cooldown in s and the check's time in ms."""
    return tuple(int(word) for word in _fields(PIN_WRONG_RE, line, "wrong PIN"))


def parse_pin_removed_line(line):
    _fields(PIN_REMOVED_RE, line, "removed PIN")


def parse_sweep_resolve_refused_line(line):
    return _fields(SWEEP_RESOLVE_REFUSED_RE, line, "sweep resolve refused")[0]


def parse_sweep_handed_over_line(line):
    return int(_fields(SWEEP_HANDED_OVER_RE, line, "sweep handed over")[0])


def parse_sweep_succeeded_line(line):
    return int(_fields(SWEEP_SUCCEEDED_RE, line, "sweep succeeded")[0])


def default_max_fee_msat(amount_msat):
    """The board's routing-fee cap, 1% plus 50 sat (spec 01)."""
    return amount_msat // 100 + 50_000


def check_wifi_qr(payload):
    """The Wi-Fi code if `scan` can carry it; an error never quotes it."""
    if payload is None:
        raise EnvError("REGTEST_WIFI_QR is not set in the env file")
    if not payload.startswith("WIFI:"):
        raise EnvError("REGTEST_WIFI_QR does not start with WIFI:")
    if any(not "!" <= character <= "~" for character in payload):
        raise EnvError(
            "REGTEST_WIFI_QR holds a space or a non-ASCII byte, which `scan` cannot carry"
        )
    if len(payload) > SCAN_TEXT_MAX:
        raise EnvError(f"REGTEST_WIFI_QR is over {SCAN_TEXT_MAX} bytes")
    return payload


def amount_points(sats):
    """Where to tap, in order, to type `sats` on the keypad."""
    return [key(digit) for digit in str(sats)]


# Mirrors `crates/ui/src/keyboard.rs` geometry: MARGIN=12, HALF=15, GAP=4, KEY_HEIGHT=40, ROW_STEP=46, TOP=230.
_KB_LAYERS = {
    "lower": ("qwertyuiop", "asdfghjkl", "zxcvbnm"),
    "upper": ("QWERTYUIOP", "ASDFGHJKL", "ZXCVBNM"),
    "digits": ("1234567890", "-/:;()$&@", ".,?!'\"_"),
    "symbols": ("[]{}#%^*+=", "\\|~<>`", ""),
}


def _kb_center(row, col_half, wide_half):
    x = 12 + col_half * 15 + (wide_half * 15 - 4 - 1) // 2
    y = 230 + row * 46 + (40 - 1) // 2
    return (x, y)


_KB_SHIFT = _kb_center(2, 0, 3)
_KB_LAYER = _kb_center(3, 0, 5)
_KB_SPACE = _kb_center(3, 5, 10)
_KB_CHAR_MAP = {}
for _layer_name, (_r0, _r1, _r2) in _KB_LAYERS.items():
    for _row_idx, (_from_half, _chars) in enumerate(((0, _r0), (1, _r1), (3, _r2))):
        for _idx, _ch in enumerate(_chars):
            _KB_CHAR_MAP[_ch] = (_layer_name, _kb_center(_row_idx, _from_half + 2 * _idx, 2))

_KB_SWITCH = {
    ("lower", "upper"): (_KB_SHIFT,),
    ("lower", "digits"): (_KB_LAYER,),
    ("lower", "symbols"): (_KB_LAYER, _KB_SHIFT),
    ("upper", "lower"): (_KB_SHIFT,),
    ("upper", "digits"): (_KB_LAYER,),
    ("upper", "symbols"): (_KB_LAYER, _KB_SHIFT),
    ("digits", "lower"): (_KB_LAYER,),
    ("digits", "upper"): (_KB_LAYER, _KB_SHIFT),
    ("digits", "symbols"): (_KB_SHIFT,),
    ("symbols", "digits"): (_KB_SHIFT,),
    ("symbols", "lower"): (_KB_LAYER,),
    ("symbols", "upper"): (_KB_LAYER, _KB_SHIFT),
}


def keyboard_points(text):
    """Tap points on the on-screen QWERTY keyboard (starting on Lower) to type printable ASCII `text`."""
    layer = "lower"
    points = []
    for ch in text:
        if ch == " ":
            points.append(_KB_SPACE)
            continue
        if ch not in _KB_CHAR_MAP:
            raise ProtocolError(f"character {ch!r} cannot be typed on the on-screen keyboard")
        target_layer, point = _KB_CHAR_MAP[ch]
        if target_layer != layer:
            points.extend(_KB_SWITCH[(layer, target_layer)])
            layer = target_layer
        points.append(point)
    return points


def bolt11_receive_args(sats):
    """`ldk-server-cli`'s words for an invoice of `sats`, or of no amount."""
    amount = [] if sats is None else [f"{sats}sat"]
    return ["bolt11-receive", *amount, "-d", "tender regtest send"]


def parse_invoice_response(data):
    try:
        bolt11, payment_hash = data["invoice"], data["payment_hash"]
    except (KeyError, TypeError) as error:
        raise ProtocolError(f"bolt11-receive missing invoice or payment_hash: {data!r}") from error
    if not isinstance(bolt11, str) or not bolt11.startswith("lnbcrt"):
        raise ProtocolError(f"bolt11-receive gave no regtest invoice: {bolt11!r}")
    if not isinstance(payment_hash, str) or not re.fullmatch(r"[0-9a-f]{64}", payment_hash):
        raise ProtocolError(f"bolt11-receive invalid payment_hash: {payment_hash!r}")
    return Invoice(bolt11, payment_hash)


def find_bolt11_inbound(data, payment_hash):
    """Status and amount_msat for an inbound BOLT 11 payment matching `payment_hash`, or None."""
    try:
        items = data["list"]
    except (KeyError, TypeError) as error:
        raise Stop(f"lsp list-payments missing list: {data!r}") from error
    if not isinstance(items, list):
        raise Stop(f"lsp list-payments returned non-list: {items!r}")
    for item in items:
        if not isinstance(item, dict) or item.get("direction") != "INBOUND":
            continue
        kind = item.get("kind")
        inner = kind.get("kind") if isinstance(kind, dict) else None
        bolt11 = inner.get("bolt11") if isinstance(inner, dict) else None
        if not isinstance(bolt11, dict) or bolt11.get("hash") != payment_hash:
            continue
        status = item.get("status")
        if not isinstance(status, str):
            raise Stop(f"lsp list-payments invalid status: {item!r}")
        if status == "SUCCEEDED":
            amount = item.get("amount_msat")
            if isinstance(amount, bool) or not isinstance(amount, int):
                raise Stop(f"lsp list-payments invalid bolt11 amount: {item!r}")
            return status, amount
        return status, None
    return None


def parse_channel(raw):
    if not isinstance(raw, dict):
        raise ChannelError(f"channel entry is not an object: {raw!r}")
    confirmations = raw.get("confirmations")
    if confirmations is None:
        confirmations = 0
    if isinstance(confirmations, bool) or not isinstance(confirmations, int):
        raise ChannelError(f"channel field confirmations must be an integer, got {confirmations!r}")
    delay = raw.get("force_close_spend_delay")
    if delay is not None and (isinstance(delay, bool) or not isinstance(delay, int)):
        raise ChannelError(
            f"channel field force_close_spend_delay must be an integer or null, got {delay!r}"
        )
    user_channel_id = raw.get("user_channel_id")
    counterparty_node_id = raw.get("counterparty_node_id")
    channel_id = raw.get("channel_id")
    is_usable = raw.get("is_usable", False)
    funding = raw.get("funding_txo")
    funding_txid = funding.get("txid") if isinstance(funding, dict) else None
    if funding is not None and not isinstance(funding_txid, str):
        raise ChannelError(f"channel funding_txo has no txid: {raw!r}")
    if not all(isinstance(v, str) and v for v in (user_channel_id, counterparty_node_id, channel_id)):
        raise ChannelError(f"channel missing required string IDs: {raw!r}")
    if not isinstance(is_usable, bool):
        raise ChannelError(f"channel is_usable must be boolean: {raw!r}")
    return ChannelInfo(
        user_channel_id=user_channel_id,
        counterparty_node_id=counterparty_node_id.lower(),
        channel_id=channel_id,
        confirmations=confirmations,
        is_usable=is_usable,
        force_close_spend_delay=delay,
        funding_txid=funding_txid,
    )


def select_confirmed_channel(channels, board_node_id, expected_delay=EXPECTED_CLOSE_DELAY):
    target = board_node_id.lower()
    matches = [ch for ch in channels if ch.counterparty_node_id.lower() == target]
    if not matches:
        raise ChannelError(f"no channel found for board node {target}")
    if len(matches) > 1:
        raise ChannelError(f"expected 1 channel for board node {target}, found {len(matches)}")
    channel = matches[0]
    if channel.confirmations < 1:
        raise ChannelError(f"channel {channel.channel_id} is unconfirmed ({channel.confirmations})")
    if channel.force_close_spend_delay != expected_delay:
        raise ChannelError(
            f"channel {channel.channel_id} has force_close_spend_delay "
            f"{channel.force_close_spend_delay}, expected {expected_delay}"
        )
    return channel


def check_jit_receive(received_msat, withheld_msat, invoice_msat, quoted_fee_msat):
    if quoted_fee_msat <= 0:
        raise BalanceError(f"expected positive JIT fee, got {quoted_fee_msat} msat")
    if received_msat <= 0:
        raise BalanceError(f"expected positive received amount, got {received_msat} msat")
    if received_msat + withheld_msat != invoice_msat:
        raise BalanceError(
            f"received {received_msat} + withheld {withheld_msat} != invoice {invoice_msat} msat"
        )
    if withheld_msat != quoted_fee_msat:
        raise BalanceError(
            f"withheld {withheld_msat} msat != quoted fee {quoted_fee_msat} msat"
        )


def check_splice_balance(before_msat, after_msat, deposit_sats, max_fee_sats):
    """Return splice fee in msat after checking deposit and fee bounds."""
    deposit_msat = deposit_sats * 1000
    max_fee_msat = max_fee_sats * 1000
    gained = after_msat - before_msat
    if gained <= 0:
        raise BalanceError(
            f"splice did not increase spendable balance: {before_msat} -> {after_msat} msat"
        )
    if gained > deposit_msat:
        raise BalanceError(
            f"splice gained {gained} msat, above deposit {deposit_msat} msat"
        )
    fee_msat = deposit_msat - gained
    if fee_msat > max_fee_msat:
        raise BalanceError(
            f"splice fee {fee_msat} msat exceeds bound {max_fee_msat} msat"
        )
    return fee_msat


def check_sweep_balance(pre_close_msat, recovered_msat, max_sweep_fee_msat):
    """Return sweep fee in msat after checking recovered balance bounds."""
    if pre_close_msat <= 0:
        raise BalanceError(f"expected positive pre-close balance, got {pre_close_msat} msat")
    if recovered_msat <= 0:
        raise BalanceError(f"expected positive recovered balance, got {recovered_msat} msat")
    if recovered_msat > pre_close_msat:
        raise BalanceError(
            f"recovered {recovered_msat} msat exceeds pre-close {pre_close_msat} msat"
        )
    fee_msat = pre_close_msat - recovered_msat
    if fee_msat > max_sweep_fee_msat:
        raise BalanceError(
            f"sweep fee {fee_msat} msat exceeds bound {max_sweep_fee_msat} msat"
        )
    return fee_msat


def check_splice_out_balance(before_msat, after_msat, amount_sats, fee_sats):
    """Return the msat the board's spendable fell by, after checking it against the send."""
    spent = before_msat - after_msat
    # A smaller channel holds a smaller reserve, so the fall can be under amount plus fee.
    lowest = amount_sats * 980
    highest = (amount_sats + fee_sats) * 1000 + 1000
    if not lowest <= spent <= highest:
        raise BalanceError(
            f"spendable fell by {spent} msat ({before_msat} -> {after_msat}), "
            f"not within {lowest}..{highest} msat"
        )
    return spent


def bitcoin_cli_cmd(bin_path, env, wallet, *args):
    cmd = [
        bin_path,
        "-regtest",
        f"-rpcconnect={env.bitcoind_host}",
        f"-rpcport={env.bitcoind_port}",
        f"-rpcuser={env.bitcoind_rpc_user}",
        "-stdinrpcpass",
    ]
    if wallet:
        cmd.append(f"-rpcwallet={wallet}")
    cmd.extend(args)
    return cmd


def ldk_cli_cmd(bin_path, grpc, tls_cert, macaroon_hex, *args):
    return [bin_path, "-b", grpc, "-t", tls_cert, "-m", macaroon_hex, *args]


def poll_until(check, timeout_s, interval_s, label, clock=time.monotonic, sleep=time.sleep):
    deadline = clock() + timeout_s
    while True:
        result = check()
        if result:
            return result
        remaining = deadline - clock()
        if remaining <= 0:
            raise PollTimeoutError(f"timed out after {timeout_s} s waiting for {label}")
        sleep(min(interval_s, remaining))


def _common_parser():
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--env-file", default=argparse.SUPPRESS)
    parser.add_argument("--port", default=argparse.SUPPRESS)
    parser.add_argument("--bitcoin-cli", default=argparse.SUPPRESS)
    parser.add_argument("--ldk-server-cli", default=argparse.SUPPRESS)
    parser.add_argument("--wallet", default=argparse.SUPPRESS)
    parser.add_argument("--shots", "--shots-dir", default=argparse.SUPPRESS)
    parser.add_argument("--log", default=argparse.SUPPRESS)
    return parser


def parse_args(argv):
    if "--" in argv:
        split = argv.index("--")
        words, remote = argv[:split], argv[split + 1 :]
    else:
        words, remote = list(argv), []
    shared = _common_parser()
    parser = argparse.ArgumentParser(
        description="Regtest board tests for tender-fw (spec 05).",
        parents=[shared],
    )
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("smoke", parents=[shared], help="JIT receive, splice-in, and restart")
    sub.add_parser(
        "force-close", parents=[shared], help="LSP-initiated force-close and sweep"
    )
    sub.add_parser(
        "send", parents=[shared], help="refused QRs and BOLT 11 sends, on a funded board"
    )
    sub.add_parser(
        "onchain-send",
        parents=[shared],
        help="a cancelled and a paid on-chain send, on a funded board",
    )
    sub.add_parser(
        "onchain-rbf",
        parents=[shared],
        help="a sub-1 sat/vB on-chain send sped up via Activity Detail RBF",
    )
    sub.add_parser(
        "activity", parents=[shared], help="the activity screens, after smoke and send"
    )
    sub.add_parser(
        "pin", parents=[shared], help="the owner PIN set, gating, locking out and removed"
    )
    sub.add_parser(
        "sleep", parents=[shared], help="the screen sleeps, and a tap wakes it"
    )
    sub.add_parser(
        "sweep",
        parents=[shared],
        help="Shop Till auto-sweep against a loopback HTTP LNURL-pay server",
    )
    sub.add_parser(
        "lnurl-send",
        parents=[shared],
        help="manual LNURL-pay, Lightning Send-All, and Shop Till PIN-gated Send",
    )
    sub.add_parser(
        "suite",
        parents=[shared],
        help="smoke, send, onchain-send, onchain-rbf, activity, pin, then force-close",
    )
    sub.add_parser(
        "onboarding",
        parents=[shared],
        help="a shop till's first boot and deferred backup; needs blank NVS and REGTEST_WIFI_QR",
    )
    args = parser.parse_args(words)
    defaults = {
        "env_file": None,
        "port": "/dev/ttyACM0",
        "bitcoin_cli": "bitcoin-cli",
        "ldk_server_cli": "ldk-server-cli",
        "wallet": "harness",
        "shots": "target/regtest-board",
        "log": "target/regtest-board.log",
    }
    for attr, value in defaults.items():
        if not hasattr(args, attr):
            setattr(args, attr, value)
    if not args.env_file:
        parser.error("--env-file is required")
    args.remote = remote if remote else ["just", "remote", args.port, args.log]
    return args


class Board:
    """The host program, a step at a time (spec 05, The host program)."""

    def __init__(self, command, shots):
        self.shots = shots
        self.process = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            encoding="utf-8",
            errors="replace",
        )

    def step(self, line, shown=None):
        """Runs one step, which errors name as `shown` where `line` holds a secret."""
        shown = line if shown is None else shown
        try:
            self.process.stdin.write(line + "\n")
            self.process.stdin.flush()
            answer = self.process.stdout.readline()
        except OSError as error:
            raise Stop(f"the host program, at {shown!r}: {error}") from error
        report = REPORT_RE.fullmatch(answer.rstrip("\n"))
        if report is None:
            raise Stop(f"the host program answered {shown!r} with {answer!r}")
        return Report(report[1] == "ok", int(report[2]), report[3])

    def done(self, line, shown=None):
        report = self.step(line, shown)
        if not report.ok:
            raise CaseFailed(f"{(line if shown is None else shown)!r}: {report.rest}")
        return report

    def scan_secret(self, text):
        """As a `scan` step, with `text` kept out of every error."""
        return self.done(f"scan {text}", shown="scan <redacted>").at

    def tap(self, point):
        return self.done(f"tap {point[0]} {point[1]}").at

    def find(self, seconds, since, needle):
        line = f"wait {seconds} {since} {needle}"
        report = self.step(line)
        if not report.ok:
            if report.rest.startswith("no line holding "):
                return None
            raise CaseFailed(f"{line!r}: {report.rest}")
        found = re.fullmatch(r"next=([0-9]+) line=(.*)", report.rest)
        if found is None:
            raise Stop(f"the host program answered {line!r} with {report.rest!r}")
        return found[2].rstrip(), int(found[1])

    def wait(self, seconds, since, needle):
        found = self.find(seconds, since, needle)
        if found is None:
            raise CaseFailed(f"no line holding {needle!r} in {seconds} s")
        return found[0]

    def shot(self, name):
        report = self.done(f"shot {os.path.join(self.shots, name)}.png")
        texts, mark, unreadable = report.rest.partition("qr-error=")
        return Codes(
            tuple(word[3:] for word in texts.split(" ") if word.startswith("qr=")),
            mark + unreadable,
        )

    def shoot_until(self, name, wanted):
        for _ in range(SHOTS):
            codes = self.shot(name)
            if wanted(codes):
                return codes
            time.sleep(1)
        raise CaseFailed(f"the {name} screen still shows {codes} after {SHOTS} shots")

    def shoot_until_no_code(self, name):
        self.shoot_until(name, lambda codes: codes == Codes((), ""))

    def close(self):
        try:
            self.process.stdin.close()
        except OSError as error:
            print(f"closing the host program's input: {error}", file=sys.stderr)
        self.process.wait()


class BoardSession:
    def __init__(self, board):
        self.board = board
        self.booted = None

    def unasked_reset(self):
        if self.booted is None:
            return
        found = self.board.find(0, self.booted, ROM_RESET)
        if found is not None:
            self.booted = found[1]
            raise CaseFailed(f"the board reset unasked: {found[0]!r}")

    def expect_reset(self, since):
        """Takes the reset logged after `since` as one asked for."""
        rom = self.board.find(LOGGED_S, since, ROM_RESET)
        if rom is None:
            raise CaseFailed(f"no {ROM_RESET!r} line after the reset")
        self.booted = rom[1]

    def reset(self):
        self.unasked_reset()
        self.booted = None
        self.board.done("reset")
        self.expect_reset("-")

    def connected(self):
        """The first status with the LSP connected since the boot, and where the log stood."""
        found = self.board.find(CONNECTED_S, self.booted, ", lsp_connected true, ")
        if found is None:
            raise CaseFailed(f"node did not connect to LSP within {CONNECTED_S} s")
        line, cursor = found
        return parse_status_line(line), cursor

    def home(self):
        self.reset()
        return self.connected()

    def wait_status(self, since, predicate, label, timeout_s=BALANCE_S):
        cursor = since
        deadline = time.monotonic() + timeout_s
        while (left := int(deadline - time.monotonic())) > 0:
            found = self.board.find(left, cursor, STATUS_NEEDLE)
            if found is None:
                break
            line, cursor = found
            snapshot = parse_status_line(line)
            if predicate(snapshot):
                return snapshot, cursor
        raise CaseFailed(f"timed out after {timeout_s} s waiting for status: {label}")

    def wait_pending_parts(self, since, predicate, label, timeout_s=BALANCE_S):
        cursor = since
        deadline = time.monotonic() + timeout_s
        while (left := int(deadline - time.monotonic())) > 0:
            found = self.board.find(left, cursor, "balance read: pending ")
            if found is None:
                break
            line, cursor = found
            parts = parse_pending_parts(line)
            if predicate(parts):
                return parts, cursor
        raise CaseFailed(f"timed out after {timeout_s} s waiting for pending parts: {label}")


def _read_macaroon(path):
    try:
        with open(path, encoding="utf-8") as handle:
            value = handle.read().strip()
    except (OSError, UnicodeDecodeError) as error:
        raise EnvError(f"cannot read macaroon {path}: {type(error).__name__}") from error
    if not value:
        raise EnvError(f"macaroon file {path} is empty")
    return value


class RegtestClients:
    def __init__(self, env, bitcoin_cli, ldk_server_cli, wallet):
        self.env = env
        self.bitcoin_cli = bitcoin_cli
        self.ldk_server_cli = ldk_server_cli
        self.wallet = wallet
        self.lsp_macaroon = _read_macaroon(env.lsp_macaroon)
        self.payer_macaroon = _read_macaroon(env.payer_macaroon)

    def _run(self, cmd, label, input_text=None):
        try:
            proc = subprocess.run(
                cmd,
                input=input_text,
                capture_output=True,
                text=True,
                check=False,
            )
        except OSError as error:
            raise Stop(f"{label} failed to execute: {error}") from error
        if proc.returncode != 0:
            detail = (proc.stderr or proc.stdout).strip()
            raise Stop(f"{label} exited {proc.returncode}: {detail}")
        return proc.stdout.strip()

    def _json(self, text, label):
        try:
            return json.loads(text)
        except json.JSONDecodeError as error:
            raise Stop(f"{label} returned invalid JSON: {error}") from error

    def _btc(self, *args, use_wallet=True):
        wallet = self.wallet if use_wallet else None
        return self._run(
            bitcoin_cli_cmd(self.bitcoin_cli, self.env, wallet, *args),
            f"bitcoin-cli {args[0]}",
            input_text=f"{self.env.bitcoind_rpc_password}\n",
        )

    def _ldk(self, grpc, cert, macaroon, *args, label="ldk-server-cli"):
        return self._run(
            ldk_cli_cmd(self.ldk_server_cli, grpc, cert, macaroon, *args),
            label,
        )

    def mine(self, blocks):
        address = self._btc("getnewaddress")
        hashes = self._json(self._btc("generatetoaddress", str(blocks), address), "generatetoaddress")
        if (
            not isinstance(hashes, list)
            or len(hashes) != blocks
            or not all(isinstance(h, str) for h in hashes)
        ):
            raise Stop(f"generatetoaddress returned unexpected payload: {hashes!r}")
        return hashes

    def send_to_address(self, address, btc_amount):
        return self._btc("sendtoaddress", address, btc_amount)

    def get_raw_mempool(self):
        data = self._json(self._btc("getrawmempool", use_wallet=False), "getrawmempool")
        if not isinstance(data, list) or not all(isinstance(item, str) for item in data):
            raise Stop(f"getrawmempool returned unexpected payload: {data!r}")
        return data

    def payer_bolt11_send(self, invoice):
        data = self._json(
            self._ldk(
                self.env.payer_grpc,
                self.env.payer_tls_cert,
                self.payer_macaroon,
                "bolt11-send",
                invoice,
                label="payer bolt11-send",
            ),
            "payer bolt11-send",
        )
        try:
            payment_id = data["payment_id"]
        except (KeyError, TypeError) as error:
            raise Stop(f"payer bolt11-send missing payment_id: {data!r}") from error
        if not isinstance(payment_id, str) or not payment_id:
            raise Stop(f"payer bolt11-send invalid payment_id: {payment_id!r}")
        return payment_id

    def payer_payment_status(self, payment_id):
        data = self._json(
            self._ldk(
                self.env.payer_grpc,
                self.env.payer_tls_cert,
                self.payer_macaroon,
                "get-payment-details",
                payment_id,
                label="payer get-payment-details",
            ),
            "payer get-payment-details",
        )
        try:
            status = data["payment"]["status"]
        except (KeyError, TypeError) as error:
            raise Stop(f"payer get-payment-details missing payment.status: {data!r}") from error
        if not isinstance(status, str) or not status:
            raise Stop(f"payer get-payment-details invalid payment.status: {status!r}")
        return status

    def lsp_list_channels(self):
        data = self._json(
            self._ldk(
                self.env.lsp_grpc,
                self.env.lsp_tls_cert,
                self.lsp_macaroon,
                "list-channels",
                label="lsp list-channels",
            ),
            "lsp list-channels",
        )
        try:
            channels = data["channels"]
        except (KeyError, TypeError) as error:
            raise Stop(f"lsp list-channels missing channels: {data!r}") from error
        if not isinstance(channels, list):
            raise Stop(f"lsp list-channels returned non-list channels: {channels!r}")
        return [parse_channel(item) for item in channels]

    def lsp_invoice(self, sats):
        """An invoice of the LSP's, for `sats` or of no amount."""
        label = "lsp bolt11-receive"
        text = self._ldk(
            self.env.lsp_grpc,
            self.env.lsp_tls_cert,
            self.lsp_macaroon,
            *bolt11_receive_args(sats),
            label=label,
        )
        return parse_invoice_response(self._json(text, label))

    def lsp_payment(self, payment_hash):
        """The status and amount of an inbound BOLT 11 payment at the LSP, or None if absent."""
        label = "lsp list-payments"
        text = self._ldk(
            self.env.lsp_grpc,
            self.env.lsp_tls_cert,
            self.lsp_macaroon,
            "list-payments",
            label=label,
        )
        return find_bolt11_inbound(self._json(text, label), payment_hash)

    def new_address(self):
        return self._btc("getnewaddress")

    def received_sats(self, txid, block_hash, address):
        """What `address` received in confirmed transaction `txid` in `block_hash`, in satoshis."""
        text = self._btc("getrawtransaction", txid, "true", block_hash, use_wallet=False)
        try:
            tx = json.loads(text, parse_float=Decimal, parse_int=Decimal)
        except json.JSONDecodeError as error:
            raise Stop(f"getrawtransaction returned invalid JSON: {error}") from error
        if not isinstance(tx, dict) or not isinstance(tx.get("vout"), list):
            raise Stop(f"getrawtransaction returned no transaction: {text!r}")
        confs = tx.get("confirmations", 0)
        if not isinstance(confs, (int, Decimal)) or isinstance(confs, bool):
            raise Stop(f"getrawtransaction returned unexpected confirmations: {confs!r}")
        if confs < 1:
            return 0
        total = Decimal(0)
        for output in tx["vout"]:
            spk = output.get("scriptPubKey") if isinstance(output, dict) else None
            if isinstance(spk, dict) and spk.get("address") == address:
                value = output.get("value")
                if not isinstance(value, Decimal):
                    raise Stop(f"getrawtransaction output has no amount: {output!r}")
                total += value
        return int(total * 100_000_000)

    def lsp_force_close(self, user_channel_id, counterparty_node_id):
        self._ldk(
            self.env.lsp_grpc,
            self.env.lsp_tls_cert,
            self.lsp_macaroon,
            "force-close-channel",
            user_channel_id,
            counterparty_node_id,
            label="lsp force-close-channel",
        )


def _wait_payer_succeeded(clients, payment_id):
    def check():
        status = clients.payer_payment_status(payment_id)
        if status == "FAILED":
            raise CaseFailed(f"payer payment {payment_id} failed")
        return status == "SUCCEEDED"

    poll_until(check, PAYMENT_S, POLL_S, f"payer payment {payment_id}")


def run_smoke(session, clients):
    initial, cursor = session.home()
    session.board.tap(WAKE)
    if not initial.lsp_connected:
        raise CaseFailed(f"initial status is not connected: {initial}")
    session.board.shoot_until_no_code("smoke-status-initial")

    session.board.tap(RECEIVE)
    for digit in str(JIT_INVOICE_SATS):
        session.board.tap(key(digit))
    since = session.board.tap(INVOICE)
    session.board.wait(RECORDED_S, since, " recorded: ")
    codes = session.board.shoot_until("smoke-invoice", lambda c: c.texts).texts
    created = session.board.wait(LOGGED_S, since, "nvoice created: ")
    bolt11 = created.rsplit("nvoice created: ", 1)[1].strip()
    decoded = validate_regtest_invoice(codes, bolt11, JIT_INVOICE_SATS)
    recorded_line = session.board.wait(
        LOGGED_S, since, f"invoice {decoded.payment_hash} recorded: "
    )
    sats, fee_msat, char_len = parse_recorded_line(recorded_line)
    if (sats, fee_msat, char_len) != (JIT_INVOICE_SATS, JIT_FEE_MSAT, len(bolt11)):
        raise CaseFailed(
            f"unexpected recorded line: sats={sats} fee_msat={fee_msat} len={char_len}"
        )

    payment_id = clients.payer_bolt11_send(bolt11)
    _wait_payer_succeeded(clients, payment_id)
    session.board.wait(PAYMENT_S, since, f"PaymentReceived {decoded.payment_hash}")
    paid_line = session.board.wait(PAID_S, since, f"invoice {decoded.payment_hash} paid: ")
    received_msat, withheld_msat = parse_paid_line(paid_line)
    check_jit_receive(received_msat, withheld_msat, JIT_INVOICE_SATS * 1000, JIT_FEE_MSAT)
    session.board.shoot_until_no_code("smoke-received")
    session.board.tap(WAKE)
    session.board.tap(BACK)
    expected_post_jit = initial.spendable_msat + received_msat
    post_jit, cursor = session.wait_status(
        cursor,
        lambda snap: snap.spendable_msat == expected_post_jit,
        f"spendable {expected_post_jit} msat after JIT receive",
    )
    session.board.tap(WAKE)

    clients.mine(1)
    session.board.tap(RECEIVE)
    addr_since = session.board.tap(ADDRESS)
    addr_line = session.board.wait(ADDRESS_S, addr_since, "new on-chain address ")
    address = addr_line.split()[-1]
    addr_codes = session.board.shoot_until("smoke-address", lambda c: c.texts).texts
    validate_regtest_address(addr_codes, address)
    session.board.tap(BACK)

    before_splice = set(clients.get_raw_mempool())
    clients.send_to_address(address, SPLICE_DEPOSIT_BTC)
    clients.mine(1)
    session.board.wait(SPLICE_S, cursor, "SpliceInStarted")
    poll_until(
        lambda: set(clients.get_raw_mempool()) - before_splice,
        MEMPOOL_S,
        POLL_S,
        "splice transaction in mempool",
    )
    clients.mine(1)
    session.board.wait(SPLICE_S, cursor, "SpliceInConfirmed")
    post_splice, _ = session.wait_status(
        cursor,
        lambda snap: snap.spendable_msat > post_jit.spendable_msat,
        "spendable increase after splice-in",
    )
    splice_fee_msat = check_splice_balance(
        post_jit.spendable_msat,
        post_splice.spendable_msat,
        SPLICE_DEPOSIT_SATS,
        MAX_SPLICE_FEE_SATS,
    )

    restarted, _ = session.home()
    if restarted.node_id != initial.node_id:
        raise CaseFailed("node id changed across restart")
    if restarted.spendable_msat != post_splice.spendable_msat:
        raise CaseFailed(
            f"spendable changed across restart: {post_splice.spendable_msat} -> "
            f"{restarted.spendable_msat} msat"
        )
    session.board.shoot_until_no_code("smoke-status-restarted")
    session.unasked_reset()
    print(
        f"PASS smoke: jit_received={received_msat} msat jit_fee={withheld_msat} msat "
        f"splice_fee={splice_fee_msat} msat spendable={restarted.spendable_msat} msat",
        flush=True,
    )


def run_force_close(session, clients):
    initial, cursor = session.home()
    if initial.spendable_msat <= 0:
        raise CaseFailed(f"expected positive spendable balance, got {initial.spendable_msat}")
    session.board.shoot_until_no_code("force-close-initial")

    channel = select_confirmed_channel(
        clients.lsp_list_channels(), initial.node_id, expected_delay=EXPECTED_CLOSE_DELAY
    )
    before_fc = set(clients.get_raw_mempool())
    clients.lsp_force_close(channel.user_channel_id, initial.node_id)
    poll_until(
        lambda: set(clients.get_raw_mempool()) - before_fc,
        MEMPOOL_S,
        POLL_S,
        "force-close transaction in mempool",
    )
    clients.mine(1)
    closing, cursor = session.wait_status(
        cursor,
        lambda snap: snap.spendable_msat == 0 and (snap.pending_msat > 0 or snap.uncounted),
        "spendable 0 msat and closing/uncounted",
    )
    session.board.shoot_until_no_code("force-close-closing")

    before_sweep = set(clients.get_raw_mempool())
    clients.mine(6)
    poll_until(
        lambda: set(clients.get_raw_mempool()) - before_sweep,
        MEMPOOL_S,
        POLL_S,
        "sweep transaction in mempool",
    )
    clients.mine(1)
    parts, cursor = session.wait_pending_parts(
        cursor,
        lambda pending: pending.get("no_channel", 0) > 0,
        "no_channel pending part after sweep",
    )
    recovered_msat = parts["no_channel"]
    sweep_fee_msat = check_sweep_balance(
        initial.spendable_msat, recovered_msat, MAX_SWEEP_FEE_MSAT
    )
    # Tender clears uncounted when the sweep confirms on-chain (spec 01, External evidence).
    swept, _ = session.wait_status(
        cursor,
        lambda snap: (
            snap.spendable_msat == 0
            and snap.pending_msat == recovered_msat
            and not snap.uncounted
        ),
        f"recovered pending balance {recovered_msat} msat after sweep",
    )
    session.board.shoot_until_no_code("force-close-swept")
    session.unasked_reset()
    print(
        f"PASS force-close: channel={channel.channel_id} pre_close={initial.spendable_msat} msat "
        f"closing_pending={closing.pending_msat} msat no_channel={recovered_msat} msat "
        f"recovered={swept.pending_msat} msat sweep_fee={sweep_fee_msat} msat",
        flush=True,
    )


def _scan(board, text):
    """Gives the camera screen `text`; where the log stood then."""
    return board.done(f"scan {text}").at


def _expect_parse_refusal(board, text, variant):
    since = _scan(board, text)
    line = board.wait(LOGGED_S, since, "send parse ")
    found = parse_parse_refused_line(line)
    if found != variant:
        raise CaseFailed(f"expected parse refusal {variant}, got {found}")


def _expect_parsed(board, invoice, amount_msat):
    since = _scan(board, invoice.bolt11)
    line = board.wait(LOGGED_S, since, "send parse ")
    found = parse_parse_ok_line(line)
    if found != amount_msat:
        raise CaseFailed(f"expected a parsed amount of {amount_msat} msat, got {found}")
    return since


def _outcome(board, since):
    """The next line after `since` that ends a send."""
    cursor = since
    deadline = time.monotonic() + PAYMENT_S
    while (left := int(deadline - time.monotonic())) > 0:
        found = board.find(left, cursor, "send ")
        if found is None:
            break
        line, cursor = found
        outcome = parse_outcome_line(line)
        if outcome is not None:
            return outcome
    raise CaseFailed(f"the send did not end in {PAYMENT_S} s")


def _pay(board, amount_msat, confirm_since, shot, sleep):
    """Shots the confirm screen and taps `Pay` on it, once; how the send ended."""
    estimate = parse_estimate_line(board.wait(ESTIMATE_S, confirm_since, "Est. fee "))
    if estimate == "unavailable":
        raise CaseFailed("the confirm screen's fee estimate is unavailable")
    sleep(GUARD_S)
    board.shot(shot)
    since = board.tap(RIGHT)
    attempt = parse_attempt_line(board.wait(LOGGED_S, since, "send attempt: "))
    expected = (amount_msat, default_max_fee_msat(amount_msat))
    if attempt != expected:
        raise CaseFailed(f"expected an attempt of (amount, max_fee) {expected}, got {attempt}")
    return _outcome(board, since)


def _paid(session, clients, cursor, spendable_msat, invoice, amount_msat, outcome):
    """Checks a send's end at both ends; the fee and the board's balance after it."""
    if not isinstance(outcome, Succeeded) or outcome.amount_msat != amount_msat:
        raise CaseFailed(f"expected {amount_msat} msat sent, got {outcome}")
    if outcome.fee_msat is None:
        raise CaseFailed("the send's fee is unknown, so the balance cannot be checked")

    def received():
        found = clients.lsp_payment(invoice.payment_hash)
        if found is None:
            return False
        status, received_msat = found
        if status == "FAILED":
            raise CaseFailed(f"the LSP's payment {invoice.payment_hash} failed")
        return status == "SUCCEEDED" and (received_msat,)

    (received_msat,) = poll_until(
        received, PAID_S, POLL_S, f"LSP payment {invoice.payment_hash}"
    )
    if received_msat != amount_msat:
        raise CaseFailed(f"the LSP received {received_msat} msat, not {amount_msat}")
    expected = spendable_msat - amount_msat - outcome.fee_msat
    _, cursor = session.wait_status(
        cursor,
        lambda snap: snap.spendable_msat == expected,
        f"spendable {expected} msat after sending {amount_msat} msat",
    )
    return outcome.fee_msat, expected, cursor


def run_send(session, clients, sleep=time.sleep):
    board = session.board
    initial, cursor = session.home()
    if initial.spendable_msat < MIN_SEND_SPENDABLE_MSAT:
        raise CaseFailed(
            f"spendable {initial.spendable_msat} msat is under {MIN_SEND_SPENDABLE_MSAT}: "
            "fund the board first, as `just regtest-smoke` does"
        )

    board.tap(WAKE)
    board.tap(SEND)
    _expect_parse_refusal(board, GARBAGE_QR, "Malformed")
    board.tap(RIGHT)
    _expect_parse_refusal(board, f"bitcoin:{clients.new_address()}?amount=0", "ZeroAmount")
    board.tap(LEFT)

    fixed_msat = FIXED_SEND_SATS * 1000
    fixed = clients.lsp_invoice(FIXED_SEND_SATS)
    board.tap(SEND)
    confirm_since = _expect_parsed(board, fixed, fixed_msat)
    outcome = _pay(board, fixed_msat, confirm_since, "send-confirm-fixed", sleep)
    fixed_fee, spendable, cursor = _paid(
        session, clients, cursor, initial.spendable_msat, fixed, fixed_msat, outcome
    )
    board.tap(WAKE)
    board.tap(BACK)

    board.tap(SEND)
    _expect_parse_refusal(board, fixed.bolt11, "AlreadyPaid")
    board.tap(LEFT)

    open_msat = AMOUNTLESS_SEND_SATS * 1000
    amountless = clients.lsp_invoice(None)
    board.tap(SEND)
    _expect_parsed(board, amountless, None)
    for point in amount_points(AMOUNTLESS_SEND_SATS):
        board.tap(point)
    confirm_since = board.tap(RIGHT)
    outcome = _pay(board, open_msat, confirm_since, "send-confirm-amountless", sleep)
    open_fee, spendable, cursor = _paid(
        session, clients, cursor, spendable, amountless, open_msat, outcome
    )
    board.tap(WAKE)
    board.tap(BACK)

    over_sats = spendable // 1000 + 1000
    over = clients.lsp_invoice(over_sats)
    board.tap(SEND)
    _expect_parse_refusal(board, over.bolt11, "AmountOverLimit")
    board.tap(LEFT)

    restarted, _ = session.home()
    if restarted.spendable_msat != spendable:
        raise CaseFailed(
            f"spendable is {restarted.spendable_msat} msat after a restart, not {spendable}"
        )
    session.unasked_reset()
    print(
        f"PASS send: fixed={fixed_msat} msat fee={fixed_fee} msat amountless={open_msat} msat "
        f"fee={open_fee} msat spendable={restarted.spendable_msat} msat",
        flush=True,
    )


def _expect_onchain_parsed(board, text, asked_sats):
    since = _scan(board, text)
    found = parse_onchain_parse_ok_line(board.wait(LOGGED_S, since, "parse "))
    if found != asked_sats:
        raise CaseFailed(f"expected an asked amount of {asked_sats} sat, got {found}")
    return since


def _onchain_outcome(board, since):
    """The next line after `since` that ends an on-chain send."""
    cursor = since
    deadline = time.monotonic() + PAYMENT_S
    while (left := int(deadline - time.monotonic())) > 0:
        found = board.find(left, cursor, "onchain send ")
        if found is None:
            break
        line, cursor = found
        outcome = parse_onchain_outcome_line(line)
        if outcome is not None:
            return outcome
    raise CaseFailed(f"the on-chain send did not end in {PAYMENT_S} s")


def run_onchain_send(session, clients, sleep=time.sleep):
    board = session.board
    initial, cursor = session.home()
    if initial.spendable_msat < MIN_ONCHAIN_SPENDABLE_MSAT:
        raise CaseFailed(
            f"spendable {initial.spendable_msat} msat is under {MIN_ONCHAIN_SPENDABLE_MSAT}: "
            "fund the board first, as `just regtest-smoke` does"
        )

    board.tap(WAKE)
    board.tap(SEND)
    _expect_onchain_parsed(board, clients.new_address(), None)
    sleep(SETTLE_S)
    board.shot("onchain-amount")
    for point in amount_points(ONCHAIN_CANCEL_SATS):
        board.tap(point)
    since = board.tap(ONCHAIN_NEXT)
    board.wait(LOGGED_S, since, "onchain preflight ok: ")
    sleep(GUARD_S)
    board.shot("onchain-confirm-cancel")
    since = board.tap(LEFT)
    if board.find(int(SETTLE_S), since, "onchain send attempt: ") is not None:
        raise CaseFailed("`Cancel` started a send")

    address = clients.new_address()
    board.tap(SEND)
    since = _expect_onchain_parsed(
        board, f"bitcoin:{address}?amount={ONCHAIN_SEND_BTC}", ONCHAIN_SEND_SATS
    )
    board.wait(LOGGED_S, since, "onchain preflight ok: ")
    sleep(GUARD_S)
    board.shot("onchain-confirm")
    since = board.tap(RIGHT)
    attempted = parse_onchain_attempt_line(
        board.wait(LOGGED_S, since, "onchain send attempt: ")
    )
    if attempted != ONCHAIN_SEND_SATS:
        raise CaseFailed(f"expected an attempt of {ONCHAIN_SEND_SATS} sat, got {attempted}")
    sent = _onchain_outcome(board, since)
    if not isinstance(sent, Confirming) or sent.amount_sats != ONCHAIN_SEND_SATS:
        raise CaseFailed(f"expected {ONCHAIN_SEND_SATS} sat confirming, got {sent}")
    if sent.fee_sats is None or sent.fee_sats > MAX_SPLICE_FEE_SATS:
        raise CaseFailed(f"expected a fee of at most {MAX_SPLICE_FEE_SATS} sat, got {sent}")
    sleep(SETTLE_S)
    board.shot("onchain-sent")
    board.tap(BACK)

    poll_until(
        lambda: sent.txid in clients.get_raw_mempool(),
        MEMPOOL_S,
        POLL_S,
        f"splice-out {sent.txid} in mempool",
    )
    mined = clients.mine(1)
    # The LSP's funding moves to the splice only once `splice_locked` is exchanged.
    poll_until(
        lambda: any(
            channel.counterparty_node_id == initial.node_id
            and channel.funding_txid == sent.txid
            for channel in clients.lsp_list_channels()
        ),
        SPLICE_S,
        POLL_S,
        f"splice-out {sent.txid} locked at the LSP",
    )
    received = clients.received_sats(sent.txid, mined[-1], address)
    if received != ONCHAIN_SEND_SATS:
        raise CaseFailed(f"{address} received {received} sat, not {ONCHAIN_SEND_SATS}")

    def spent_as_sent(snap):
        try:
            check_splice_out_balance(
                initial.spendable_msat, snap.spendable_msat, ONCHAIN_SEND_SATS, sent.fee_sats
            )
        except BalanceError:
            return False
        return True

    after, _ = session.wait_status(
        cursor, spent_as_sent, f"spendable down by {ONCHAIN_SEND_SATS} sat and its fee"
    )
    session.unasked_reset()
    print(
        f"PASS onchain-send: amount={ONCHAIN_SEND_SATS} sat fee={sent.fee_sats} sat "
        f"txid={sent.txid} spendable={after.spendable_msat} msat",
        flush=True,
    )


def _bump_outcome(board, since):
    """The next line after `since` that ends a fee bump."""
    cursor = since
    deadline = time.monotonic() + PAYMENT_S
    while (left := int(deadline - time.monotonic())) > 0:
        found = board.find(left, cursor, "bump")
        if found is None:
            break
        line, cursor = found
        outcome = parse_bump_outcome_line(line)
        if outcome is not None:
            return outcome
    raise CaseFailed(f"the on-chain fee bump did not end in {PAYMENT_S} s")


def run_onchain_rbf(session, clients, sleep=time.sleep):
    board = session.board
    initial, cursor = session.home()
    if initial.spendable_msat < MIN_ONCHAIN_RBF_SPENDABLE_MSAT:
        raise CaseFailed(
            f"spendable {initial.spendable_msat} msat is under {MIN_ONCHAIN_RBF_SPENDABLE_MSAT}: "
            "fund the board first, as `just regtest-smoke` does"
        )

    address = clients.new_address()
    board.tap(WAKE)
    board.tap(SEND)
    since = _expect_onchain_parsed(
        board, f"bitcoin:{address}?amount={ONCHAIN_RBF_BTC}", ONCHAIN_RBF_SATS
    )
    board.wait(LOGGED_S, since, "onchain preflight ok: ")
    sleep(SETTLE_S)
    board.tap(ONCHAIN_CUSTOM_SINGLE)
    for point in rate_points(ONCHAIN_RBF_INITIAL_RATE):
        board.tap(point)
    since = board.tap(RIGHT)
    board.wait(LOGGED_S, since, "onchain preflight ok: custom=")
    sleep(GUARD_S)
    board.shot("onchain-rbf-confirm-sub1")
    since = board.tap(RIGHT)
    attempt_line = board.wait(LOGGED_S, since, "onchain send attempt: ")
    attempted = parse_onchain_attempt_line(attempt_line)
    if attempted != ONCHAIN_RBF_SATS:
        raise CaseFailed(f"expected an attempt of {ONCHAIN_RBF_SATS} sat, got {attempted}")
    expected_rate = f"rate={ONCHAIN_RBF_INITIAL_RATE} sat/vB"
    if expected_rate not in attempt_line:
        raise CaseFailed(f"expected {expected_rate!r} in {attempt_line!r}")
    sent = _onchain_outcome(board, since)
    if not isinstance(sent, Confirming) or sent.amount_sats != ONCHAIN_RBF_SATS:
        raise CaseFailed(f"expected {ONCHAIN_RBF_SATS} sat confirming, got {sent}")
    sleep(SETTLE_S)
    board.tap(BACK)

    poll_until(
        lambda: sent.txid in clients.get_raw_mempool(),
        MEMPOOL_S,
        POLL_S,
        f"initial sub-1 send {sent.txid} in mempool",
    )

    board.tap(MENU)
    since = board.tap(ACTIVITY)
    board.wait(LOGGED_S, since, "activity page of ")
    sleep(SETTLE_S)
    board.tap(ACTIVITY_ROW_0)
    sleep(SETTLE_S)
    board.shot("onchain-rbf-detail")
    board.tap(RIGHT)
    sleep(SETTLE_S)
    board.shot("onchain-rbf-rate")
    for point in rate_points(ONCHAIN_RBF_BUMP_RATE):
        board.tap(point)
    board.tap(RIGHT)
    sleep(GUARD_S)
    board.shot("onchain-rbf-confirm")
    since = board.tap(RIGHT)
    board.wait(LOGGED_S, since, f"bump-onchain rate={ONCHAIN_RBF_BUMP_RATE} sat/vB")
    bumped = _bump_outcome(board, since)
    if not isinstance(bumped, Bumped):
        raise CaseFailed(f"expected Bumped outcome, got {bumped}")
    if bumped.txid == sent.txid:
        raise CaseFailed(f"expected a replacement txid different from {sent.txid}")
    sleep(SETTLE_S)
    board.shot("onchain-rbf-sent")
    board.tap(BACK)

    poll_until(
        lambda: bumped.txid in clients.get_raw_mempool(),
        MEMPOOL_S,
        POLL_S,
        f"replacement tx {bumped.txid} in mempool",
    )
    mined = clients.mine(1)
    poll_until(
        lambda: any(
            channel.counterparty_node_id == initial.node_id
            and channel.funding_txid == bumped.txid
            for channel in clients.lsp_list_channels()
        ),
        SPLICE_S,
        POLL_S,
        f"bumped splice-out {bumped.txid} locked at the LSP",
    )
    received = clients.received_sats(bumped.txid, mined[-1], address)
    if received != ONCHAIN_RBF_SATS:
        raise CaseFailed(f"{address} received {received} sat, not {ONCHAIN_RBF_SATS}")
    session.unasked_reset()
    print(
        f"PASS onchain-rbf: amount={ONCHAIN_RBF_SATS} sat initial={sent.txid} "
        f"bumped={bumped.txid} fee_msat={bumped.fee_msat}",
        flush=True,
    )


def _shot_png(board, name):
    """Shots the screen; the PNG's bytes."""
    board.shot(name)
    path = os.path.join(board.shots, f"{name}.png")
    try:
        with open(path, "rb") as handle:
            return handle.read()
    except OSError as error:
        raise CaseFailed(f"reading the shot {path}: {error}") from error


def run_activity(session, clients, sleep=time.sleep):
    board = session.board
    session.home()

    board.tap(WAKE)
    board.tap(MENU)
    menu = _shot_png(board, "menu")
    since = board.tap(ACTIVITY)
    line = board.wait(ACTIVITY_S, since, "activity page of ")
    entries = parse_activity_page_line(line)
    if entries < MIN_ACTIVITY_ENTRIES:
        raise CaseFailed(
            f"{entries} activity entries, under {MIN_ACTIVITY_ENTRIES}: "
            "run `just regtest-smoke` and `just regtest-send` first"
        )
    sleep(SETTLE_S)
    ages = _shot_png(board, "activity-list")

    board.tap(ACTIVITY_TOGGLE)
    dates = _shot_png(board, "activity-list-utc")
    if dates == ages:
        raise CaseFailed("the time toggle left the activity list unchanged")

    board.tap(ACTIVITY_ROW_0)
    if _shot_png(board, "activity-detail") == dates:
        raise CaseFailed("the first row opened no detail")

    board.tap(BACK)
    board.tap(BACK if entries <= ACTIVITY_ROWS else ACTIVITY_BACK_PAGED)
    if _shot_png(board, "activity-menu") != menu:
        raise CaseFailed("Back from the activity list did not reach the menu")
    board.tap(BACK)
    board.shot("activity-status")
    session.unasked_reset()
    print(f"PASS activity: entries={entries} shots={board.shots}", flush=True)


def run_sleep(session):
    board = session.board
    session.home()
    since = board.tap(WAKE)
    asleep = board.find(SLEEP_S, since, "screen asleep")
    if asleep is None:
        raise CaseFailed(f"the screen did not sleep in {SLEEP_S} s")
    dark = _shot_png(board, "sleep-asleep")
    if board.find(0, asleep[1], "screen awake") is not None:
        raise CaseFailed("a shot woke the screen")

    since = board.tap(RECEIVE)
    board.wait(LOGGED_S, since, "screen awake")
    woken = _shot_png(board, "sleep-woken")
    if woken != dark:
        raise CaseFailed("the tap that woke the screen was not swallowed")
    board.tap(RECEIVE)
    if _shot_png(board, "sleep-amount") == woken:
        raise CaseFailed("the second tap opened no amount screen")
    session.unasked_reset()
    print(f"PASS sleep: shots={board.shots}", flush=True)


def _type_pin(board, pin):
    """Taps the six digits of `pin`; where the log stood at the last."""
    return [board.tap(key(digit)) for digit in pin][-1]


def _verify_pin(board, sleep):
    """Enters the test PIN on a prompt; where the log stood then, and the check's time in ms."""
    since = _type_pin(board, TEST_PIN)
    ms = parse_pin_verified_line(board.wait(LOGGED_S, since, "pin verified"))
    sleep(SETTLE_S)
    return since, ms


def _pin_state(session):
    """What the boot read of the PIN said, after `session.home()`."""
    return parse_pin_state_line(session.board.wait(LOGGED_S, session.booted, "owner PIN: "))


def _remove_pin(board, sleep, shot=None):
    """From the status screen, unlocks the PIN menu and removes the test PIN."""
    board.tap(MENU)
    board.tap(MENU_PIN)
    _verify_pin(board, sleep)
    if shot is not None:
        board.shot(shot)
    board.tap(REMOVE_PIN)
    sleep(GUARD_S)
    since = board.tap(RIGHT)
    parse_pin_removed_line(board.wait(LOGGED_S, since, "pin removed"))
    sleep(SETTLE_S)
    board.tap(BACK)
    board.tap(BACK)


def _clean_up_pin(session, sleep):
    """Restarts the board and removes the test PIN, if it still holds one. Reports a failure
    instead of raising it, so the stage's own error stands."""
    try:
        # A reset already reported must not end the cleanup too.
        session.booted = None
        session.home()
        state = _pin_state(session)
        if state == "unset":
            return
        if state != "set":
            raise CaseFailed(f"the PIN is {state}")
        # A lockout starts over at boot.
        sleep(WRONG_COOLDOWNS_S[-1] + SETTLE_S)
        session.board.tap(WAKE)
        _remove_pin(session.board, sleep)
    except DriverError as error:
        print(
            f"pin cleanup failed, the board may still hold the PIN {TEST_PIN}: {error}",
            file=sys.stderr,
            flush=True,
        )


def _locked_stage(session, sleep):
    """What a set PIN leaves open and what it gates; the times of a right and a wrong check."""
    board = session.board

    # Receiving and past activity ask for no PIN.
    board.tap(RECEIVE)
    since = board.tap(ADDRESS)
    board.wait(ADDRESS_S, since, "new on-chain address ")
    board.tap(BACK)
    board.tap(MENU)
    since = board.tap(ACTIVITY)
    entries = parse_activity_page_line(board.wait(ACTIVITY_S, since, "activity page of "))
    sleep(SETTLE_S)
    board.tap(BACK if entries <= ACTIVITY_ROWS else ACTIVITY_BACK_PAGED)
    board.tap(BACK)

    board.tap(SEND)
    sleep(SETTLE_S)
    board.shot("pin-enter")
    for attempt, cooldown_s in enumerate(WRONG_COOLDOWNS_S, start=1):
        since = _type_pin(board, WRONG_PIN)
        line = board.wait(LOGGED_S, since, "pin wrong: ")
        attempts, waits_s, wrong_ms = parse_pin_wrong_line(line)
        if (attempts, waits_s) != (attempt, cooldown_s):
            raise CaseFailed(
                f"expected (attempts, cooldown) {(attempt, cooldown_s)}, "
                f"got {(attempts, waits_s)}"
            )
        sleep(SETTLE_S)
    board.shot("pin-locked")
    sleep(WRONG_COOLDOWNS_S[-1])
    since, verify_ms = _verify_pin(board, sleep)
    # Only the camera screen takes a scan, and the board logs nothing when its camera opens.
    _expect_parse_refusal(board, GARBAGE_QR, "Malformed")
    board.wait(LOGGED_S, since, "camera thread exiting")
    board.tap(LEFT)

    _remove_pin(board, sleep, shot="pin-manage")
    return verify_ms, wrong_ms


def run_pin(session, sleep=time.sleep):
    board = session.board
    session.home()
    state = _pin_state(session)
    if state != "unset":
        raise CaseFailed(
            f"the PIN is {state}, not unset: remove it on the board, or erase NVS (spec 07)"
        )

    board.tap(WAKE)
    removed = False
    try:
        board.tap(MENU)
        board.tap(MENU_PIN)
        _type_pin(board, TEST_PIN)
        since = _type_pin(board, TEST_PIN)
        set_ms = parse_pin_stored_line(board.wait(LOGGED_S, since, "pin stored"))
        sleep(SETTLE_S)
        board.tap(BACK)
        board.tap(BACK)
        verify_ms, wrong_ms = _locked_stage(session, sleep)
        removed = True
    finally:
        if not removed:
            _clean_up_pin(session, sleep)
    session.unasked_reset()
    print(
        f"PASS pin: set_ms={set_ms} verify_ms={verify_ms} wrong_ms={wrong_ms} shots={board.shots}",
        flush=True,
    )


def _shot_once_open(board, name, sleep):
    """Shots until the board allows it: a starting boot withholds its frame (spec 05)."""
    line = f"shot {os.path.join(board.shots, name)}.png"
    for _ in range(JOIN_S):
        report = board.step(line)
        if report.ok:
            return
        sleep(POLL_S)
    raise CaseFailed(f"{line!r} still fails after {JOIN_S} tries: {report.rest}")


def _join_wifi(session, wifi_qr, sleep):
    """From the welcome screen to onboarding's currency screen, across the Join's restart."""
    board = session.board
    since = board.tap(SHOP_TILL)
    board.wait(SCAN_S, since, "scan found ")
    sleep(SETTLE_S)
    board.tap(SCAN_QR)
    board.scan_secret(wifi_qr)
    sleep(GUARD_S)
    session.unasked_reset()
    since = board.tap(RIGHT)
    board.wait(LOGGED_S, since, "storing the credentials entered")
    session.expect_reset(since)
    board.wait(JOIN_S, session.booted, "joining the stored network")
    _shot_once_open(board, "onboarding-currency", sleep)
    # A join that failed opens setup, whose frame a shot takes too.
    if board.find(0, session.booted, "so opening setup") is not None:
        raise CaseFailed("the board did not join the network of REGTEST_WIFI_QR")


def _create_till(session, sleep):
    """From the currency screen to the restart into the till, its backup put off."""
    board = session.board
    currency = _shot_png(board, "onboarding-currency")
    board.tap(CURRENCY_USD)
    sleep(SETTLE_S)
    if _shot_png(board, "onboarding-pin-prompt") == currency:
        raise CaseFailed("`USD` left the currency screen unchanged")

    board.tap(SET_PIN)
    _type_pin(board, TEST_PIN)
    since = _type_pin(board, TEST_PIN)
    parse_pin_stored_line(board.wait(LOGGED_S, since, "pin stored"))
    sleep(SETTLE_S)

    board.shot("onboarding-wallet")
    since = board.tap(CREATE_WALLET)
    board.wait(LOGGED_S, since, "storing a new seed of 12 words")
    sleep(SETTLE_S)
    board.shot("onboarding-wallet-ready")
    session.unasked_reset()
    since = board.tap(BACK_UP_LATER)
    board.wait(LOGGED_S, since, "seed backup put off; restarting")
    session.expect_reset(since)


def _back_up(session, sleep):
    """Confirms the owed backup from the status screen, checking its button goes."""
    board = session.board
    board.tap(MENU)
    owing_menu = _shot_png(board, "onboarding-menu")
    board.tap(MENU_MORE)
    owing = _shot_png(board, "onboarding-more")
    board.tap(BACK_UP_SEED)
    sleep(SETTLE_S)
    _verify_pin(board, sleep)
    board.shot("onboarding-seed-words")
    since = board.tap(WRITTEN_DOWN)
    board.wait(LOGGED_S, since, "storing the seed's backup as acknowledged")
    sleep(SETTLE_S)
    backed_up = _shot_png(board, "onboarding-more-backed-up")
    if backed_up == owing:
        raise CaseFailed("More is unchanged by the confirmed backup")
    board.tap(BACK_UP_SEED)
    sleep(SETTLE_S)
    if _shot_png(board, "onboarding-more-retapped") != backed_up:
        raise CaseFailed("More still offers `Back up seed` after the backup")
    board.tap(BACK)
    if _shot_png(board, "onboarding-menu-backed-up") == owing_menu:
        raise CaseFailed("the menu still notes a backup needed")
    board.tap(BACK)


def run_onboarding(session, wifi_qr, sleep=time.sleep):
    """A shop till's first boot and deferred backup. It stores a seed, so it needs blank NVS,
    which the maintainer erases by hand (spec 03), and it is no part of `suite`."""
    check_wifi_qr(wifi_qr)
    board = session.board
    session.reset()
    board.wait(BOOT_S, session.booted, "seed: none in NVS")
    state = _pin_state(session)
    if state != "unset":
        raise CaseFailed(f"the PIN is {state}, not unset: erase NVS (spec 07)")
    sleep(SETTLE_S)
    board.tap(WAKE)
    board.shot("onboarding-welcome")
    _join_wifi(session, wifi_qr, sleep)
    _create_till(session, sleep)
    till, _ = session.connected()
    board.tap(WAKE)
    _back_up(session, sleep)
    session.unasked_reset()
    print(f"PASS onboarding: node={till.node_id} shots={board.shots}", flush=True)


class LoopbackLnurlServer:
    """Loopback HTTP LNURL-pay mock backed by `clients.lsp_invoice` for regtest LNURL E2E."""

    def __init__(
        self,
        invoice_fn,
        clamped_max_msat=SWEEP_CLAMP_MAX_MSAT,
        wrongnet_invoice=MAINNET_BOLT11_VECTOR,
        fixed_msat=LNURL_FIXED_MSAT,
        highmin_msat=LNURL_HIGHMIN_MSAT,
        slow_delay_s=LNURL_SLOW_DELAY_S,
    ):
        self._invoice_fn = invoice_fn
        self._clamped_max_msat = clamped_max_msat
        self._wrongnet_invoice = wrongnet_invoice
        self._fixed_msat = fixed_msat
        self._highmin_msat = highmin_msat
        self._slow_delay_s = slow_delay_s
        self._slow_started = threading.Event()
        self._slow_release = threading.Event()
        self._lock = threading.Lock()
        self._issued = []
        outer = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, _fmt, *_args):
                pass

            def _send_json(self, status, payload):
                body = json.dumps(payload).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                parsed = urlparse(self.path)
                path = parsed.path
                base = f"http://127.0.0.1:{outer.port}"
                if path == "/.well-known/lnurlp/till":
                    self._send_json(
                        200,
                        {
                            "tag": "payRequest",
                            "callback": f"{base}/callback/till",
                            "minSendable": 1_000,
                            "maxSendable": 1_000_000_000,
                            "metadata": json.dumps([["text/plain", "Regtest till sweep"]]),
                        },
                    )
                    return
                if path == "/.well-known/lnurlp/clamped":
                    self._send_json(
                        200,
                        {
                            "tag": "payRequest",
                            "callback": f"{base}/callback/clamped",
                            "minSendable": 1_000,
                            "maxSendable": outer._clamped_max_msat,
                            "metadata": json.dumps([["text/plain", "Regtest clamped sweep"]]),
                        },
                    )
                    return
                if path == "/.well-known/lnurlp/fixed":
                    self._send_json(
                        200,
                        {
                            "tag": "payRequest",
                            "callback": f"{base}/callback/fixed",
                            "minSendable": outer._fixed_msat,
                            "maxSendable": outer._fixed_msat,
                            "metadata": json.dumps([["text/plain", "Regtest fixed LNURL"]]),
                        },
                    )
                    return
                if path == "/.well-known/lnurlp/highmin":
                    self._send_json(
                        200,
                        {
                            "tag": "payRequest",
                            "callback": f"{base}/callback/highmin",
                            "minSendable": outer._highmin_msat,
                            "maxSendable": outer._highmin_msat * 10,
                            "metadata": json.dumps([["text/plain", "Regtest high-min LNURL"]]),
                        },
                    )
                    return
                if path == "/.well-known/lnurlp/slow":
                    outer._slow_started.set()
                    outer._slow_release.wait(outer._slow_delay_s)
                    self._send_json(
                        200,
                        {
                            "tag": "payRequest",
                            "callback": f"{base}/callback/till",
                            "minSendable": 1_000,
                            "maxSendable": 1_000_000_000,
                            "metadata": json.dumps([["text/plain", "Regtest slow LNURL"]]),
                        },
                    )
                    return
                if path == "/.well-known/lnurlp/wrongnet":
                    self._send_json(
                        200,
                        {
                            "tag": "payRequest",
                            "callback": f"{base}/callback/wrongnet",
                            "minSendable": 1_000,
                            "maxSendable": 1_000_000_000,
                            "metadata": json.dumps([["text/plain", "Wrong network target"]]),
                        },
                    )
                    return
                if path == "/callback/wrongnet":
                    self._send_json(200, {"pr": outer._wrongnet_invoice, "routes": []})
                    return
                bounds = {
                    "/callback/till": ("till", 1_000, 1_000_000_000),
                    "/callback/clamped": ("clamped", 1_000, outer._clamped_max_msat),
                    "/callback/fixed": ("fixed", outer._fixed_msat, outer._fixed_msat),
                    "/callback/highmin": ("highmin", outer._highmin_msat, outer._highmin_msat * 10),
                }
                if path in bounds:
                    route, min_msat, max_msat = bounds[path]
                    params = parse_qs(parsed.query)
                    raw_amount = params.get("amount", [None])[0]
                    try:
                        amount_msat = int(raw_amount)
                    except (TypeError, ValueError):
                        self._send_json(400, {"status": "ERROR", "reason": "invalid amount"})
                        return
                    if (
                        amount_msat < min_msat
                        or amount_msat > max_msat
                        or amount_msat % 1_000 != 0
                    ):
                        self._send_json(400, {"status": "ERROR", "reason": "amount out of range"})
                        return
                    invoice = outer._invoice_fn(amount_msat // 1_000)
                    with outer._lock:
                        outer._issued.append((route, amount_msat, invoice.payment_hash))
                    self._send_json(200, {"pr": invoice.bolt11, "routes": []})
                    return
                self._send_json(404, {"status": "ERROR", "reason": "not found"})

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()

    def address(self, user):
        return f"{user}@127.0.0.1:{self.port}"

    def lnurl(self, user):
        return encode_lnurl(f"http://127.0.0.1:{self.port}/.well-known/lnurlp/{user}")

    def wait_slow_started(self, timeout_s=LOGGED_S):
        if not self._slow_started.wait(timeout_s):
            raise CaseFailed(f"slow LNURL endpoint was not requested within {timeout_s} s")

    def release_slow(self):
        self._slow_release.set()

    def issued(self, route=None):
        with self._lock:
            if route is None:
                return list(self._issued)
            return [item for item in self._issued if item[0] == route]

    def close(self):
        self._slow_release.set()
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=5)

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        self.close()


def _receive_on_till(session, clients, sats, shot_prefix, sleep=time.sleep):
    """Issues a `sats` invoice in Shop Till mode, pays it from payer, and returns to Status.

    Returns the log offset captured when the invoice was requested so callers waiting for an
    auto-sweep triggered by `PaymentReceived` do not miss completions emitted before `BACK`.
    """
    board = session.board
    board.tap(WAKE)
    board.tap(RECEIVE)
    for digit in str(sats):
        board.tap(key(digit))
    since = board.tap(RIGHT)
    board.wait(RECORDED_S, since, " recorded: ")
    created = board.wait(LOGGED_S, since, "nvoice created: ")
    bolt11 = created.rsplit("nvoice created: ", 1)[1].strip()
    decoded = decode_bolt11(bolt11)
    payment_id = clients.payer_bolt11_send(bolt11)
    _wait_payer_succeeded(clients, payment_id)
    board.wait(PAYMENT_S, since, f"PaymentReceived {decoded.payment_hash}")
    board.wait(PAID_S, since, f"invoice {decoded.payment_hash} paid: ")
    sleep(SETTLE_S)
    board.shot(f"{shot_prefix}-paid")
    board.tap(WAKE)
    board.tap(BACK)
    return since


def _wait_lsp_settled(clients, payment_hash, expected_msat):
    def check():
        found = clients.lsp_payment(payment_hash)
        if found is None:
            return False
        status, received_msat = found
        if status == "FAILED":
            raise CaseFailed(f"LSP sweep payment {payment_hash} failed")
        return status == "SUCCEEDED" and (received_msat,)

    (received_msat,) = poll_until(check, PAID_S, POLL_S, f"LSP sweep payment {payment_hash}")
    if received_msat != expected_msat:
        raise CaseFailed(
            f"LSP sweep payment {payment_hash} received {received_msat} msat, "
            f"expected {expected_msat}"
        )


def _switch_mode(board, mode_point, pin_code=None, sleep=time.sleep):
    """From Status, switches device mode via Menu -> More -> Mode and returns to Status."""
    board.tap(MENU)
    board.tap(MENU_MORE)
    board.tap(MORE_MODE)
    if pin_code is not None:
        sleep(SETTLE_S)
        _verify_pin(board, sleep)
    board.tap(mode_point)
    sleep(SETTLE_S)
    board.tap(BACK)
    board.tap(BACK)


def run_sweep(session, clients, sleep=time.sleep):
    """Exercises Shop Till auto-sweep against a loopback HTTP LNURL-pay server."""
    board = session.board
    initial, _ = session.home()
    if _pin_state(session) != "unset":
        raise CaseFailed("run_sweep requires owner PIN unset at start")

    with LoopbackLnurlServer(clients.lsp_invoice) as lnurl:
        board.tap(WAKE)
        _switch_mode(board, MODE_SHOP_TILL, sleep=sleep)
        if initial.spendable_msat < SWEEP_FUND_SATS * 1000:
            _receive_on_till(session, clients, SWEEP_FUND_SATS, "sweep-fund", sleep=sleep)

        cleaned = False
        try:
            # Open Auto-sweep -> SetForSweep prompts for a new PIN -> ReadSweep -> Off.
            board.tap(MENU)
            board.tap(MENU_MORE)
            board.tap(MORE_AUTO_SWEEP_MERCHANT)
            sleep(SETTLE_S)
            _type_pin(board, TEST_PIN)
            since = _type_pin(board, TEST_PIN)
            parse_pin_stored_line(board.wait(LOGGED_S, since, "pin stored"))
            sleep(SETTLE_S)
            board.shot("sweep-off")

            # Wrong-network refusal.
            board.tap(SWEEP_SCAN_QR)
            since = _scan(board, lnurl.address("wrongnet"))
            tag = parse_sweep_resolve_refused_line(
                board.wait(SWEEP_RESOLVE_S, since, "auto-sweep: resolve refused")
            )
            if tag != "InvoiceWrongNetwork":
                raise CaseFailed(f"expected InvoiceWrongNetwork, got {tag}")
            sleep(SETTLE_S)
            board.shot("sweep-wrong-network")
            board.tap(LEFT)
            sleep(SETTLE_S)

            # Clamped target: verify exactly one 25,000 sat sweep settles and no follow-up loop.
            board.tap(SWEEP_SCAN_QR)
            since = _scan(board, lnurl.address("clamped"))
            board.wait(SWEEP_RESOLVE_S, since, "auto-sweep: resolve ok")
            sleep(GUARD_S)
            board.shot("sweep-confirm-clamped")
            clamped_before = len(lnurl.issued("clamped"))
            enable_since = board.tap(RIGHT)
            handed_msat = parse_sweep_handed_over_line(
                board.wait(PAYMENT_S, enable_since, "auto-sweep: handed over")
            )
            settled_msat = parse_sweep_succeeded_line(
                board.wait(PAYMENT_S, enable_since, "auto-sweep: succeeded")
            )
            if handed_msat != SWEEP_CLAMP_MAX_MSAT or settled_msat != SWEEP_CLAMP_MAX_MSAT:
                raise CaseFailed(
                    f"expected clamped sweep {SWEEP_CLAMP_MAX_MSAT} msat, "
                    f"got handed={handed_msat} settled={settled_msat}"
                )
            sleep(SWEEP_QUIET_S)
            clamped_after = lnurl.issued("clamped")[clamped_before:]
            if len(clamped_after) != 1:
                raise CaseFailed(
                    f"expected exactly 1 clamped callback invoice, got {len(clamped_after)}"
                )
            _wait_lsp_settled(clients, clamped_after[0][2], SWEEP_CLAMP_MAX_MSAT)

            # Change target to full till address -> sweeps remaining balance automatically.
            board.tap(SWEEP_CHANGE)
            since = _scan(board, lnurl.address("till"))
            board.wait(SWEEP_RESOLVE_S, since, "auto-sweep: resolve ok")
            sleep(GUARD_S)
            board.shot("sweep-confirm-till")
            till_before = len(lnurl.issued("till"))
            change_since = board.tap(RIGHT)
            first_full = parse_sweep_succeeded_line(
                board.wait(PAYMENT_S, change_since, "auto-sweep: succeeded")
            )
            till_issued = lnurl.issued("till")[till_before:]
            if not till_issued:
                raise CaseFailed("expected at least 1 till callback invoice after Change")
            _wait_lsp_settled(clients, till_issued[-1][2], first_full)
            board.shot("sweep-active")

            # Return to Status, receive a fresh payment, and verify automatic sweep on receive.
            board.tap(BACK)
            board.tap(BACK)
            board.tap(BACK)
            till_before = len(lnurl.issued("till"))
            recv_since = _receive_on_till(
                session, clients, SWEEP_RECEIVE_SATS, "sweep-auto", sleep=sleep
            )
            auto_msat = parse_sweep_succeeded_line(
                board.wait(PAYMENT_S, recv_since, "auto-sweep: succeeded")
            )
            till_issued = lnurl.issued("till")[till_before:]
            if not till_issued:
                raise CaseFailed("expected till callback invoice on automatic receive sweep")
            _wait_lsp_settled(clients, till_issued[-1][2], auto_msat)

            # Pause, restart, confirm paused persists across restart, then Resume and Sweep now.
            board.tap(MENU)
            board.tap(MENU_MORE)
            board.tap(MORE_AUTO_SWEEP_MERCHANT)
            sleep(SETTLE_S)
            _verify_pin(board, sleep)
            board.tap(SWEEP_PAUSE)
            sleep(SETTLE_S)
            board.shot("sweep-paused")

            session.home()
            board.tap(WAKE)
            paused_before = len(lnurl.issued("till"))
            _receive_on_till(
                session, clients, SWEEP_PAUSED_RECEIVE_SATS, "sweep-while-paused", sleep=sleep
            )
            sleep(SWEEP_QUIET_S)
            if len(lnurl.issued("till")) != paused_before:
                raise CaseFailed("auto-sweep fired while paused across restart")

            # Resume -> sweeps the balance accumulated while paused.
            board.tap(MENU)
            board.tap(MENU_MORE)
            board.tap(MORE_AUTO_SWEEP_MERCHANT)
            sleep(SETTLE_S)
            _verify_pin(board, sleep)
            resume_since = board.tap(RIGHT)
            resumed_msat = parse_sweep_succeeded_line(
                board.wait(PAYMENT_S, resume_since, "auto-sweep: succeeded")
            )
            till_issued = lnurl.issued("till")[paused_before:]
            if not till_issued:
                raise CaseFailed("expected till callback invoice after Resume")
            _wait_lsp_settled(clients, till_issued[-1][2], resumed_msat)

            # Manual Sweep now trigger and Activity visibility.
            board.tap(SWEEP_NOW)
            sleep(SETTLE_S)
            board.shot("sweep-active-requested")
            board.tap(BACK)
            board.tap(BACK)
            act_since = board.tap(ACTIVITY_MERCHANT)
            entries = parse_activity_page_line(
                board.wait(ACTIVITY_S, act_since, "activity page of ")
            )
            if entries < ACTIVITY_ROWS + 1:
                raise CaseFailed(
                    f"expected paged Activity entries (> {ACTIVITY_ROWS}) after auto-sweeps, "
                    f"got {entries}"
                )
            sleep(SETTLE_S)
            board.shot("sweep-activity")
            board.tap(BACK if entries <= ACTIVITY_ROWS else ACTIVITY_BACK_PAGED)

            # Remove auto-sweep, switch back to Personal, and remove PIN.
            board.tap(MENU_MORE)
            board.tap(MORE_AUTO_SWEEP_MERCHANT)
            sleep(SETTLE_S)
            board.tap(SWEEP_REMOVE)
            sleep(GUARD_S)
            board.tap(RIGHT)
            sleep(SETTLE_S)
            board.tap(BACK)
            board.tap(BACK)
            board.tap(BACK)
            _switch_mode(board, MODE_PERSONAL, pin_code=TEST_PIN, sleep=sleep)
            _remove_pin(board, sleep)
            # Confirm Status is back in Personal Wallet (SEND opens camera, not Shop Till Receive).
            board.tap(SEND)
            _expect_parse_refusal(board, GARBAGE_QR, "Malformed")
            board.tap(LEFT)
            cleaned = True
        finally:
            if not cleaned:
                _clean_up_pin(session, sleep)

    session.unasked_reset()
    print(
        f"PASS sweep: clamped={SWEEP_CLAMP_MAX_MSAT} msat auto={auto_msat} msat "
        f"resumed={resumed_msat} msat shots={board.shots}",
        flush=True,
    )


def _expect_lnurl_parsed(board, since, expected_bounds):
    line = board.wait(SWEEP_RESOLVE_S, since, "send parse ok: lnurl ")
    bounds = parse_lnurl_parse_ok_line(line)
    if bounds != expected_bounds:
        raise CaseFailed(f"expected LNURL bounds {expected_bounds}, got {bounds}")
    return line


def _expect_lnurl_prepared(board, since, expected_amount, expected_clamped):
    line = board.wait(SWEEP_RESOLVE_S, since, "send lnurl prepare ok: ")
    amount_msat, max_fee_msat, clamped = parse_lnurl_prepare_ok_line(line)
    expected_fee = default_max_fee_msat(expected_amount)
    if (amount_msat, max_fee_msat, clamped) != (expected_amount, expected_fee, expected_clamped):
        raise CaseFailed(
            f"expected LNURL prepare {(expected_amount, expected_fee, expected_clamped)}, "
            f"got {(amount_msat, max_fee_msat, clamped)}"
        )
    return amount_msat


def _verify_lnurl_settled(session, clients, lnurl, route, before_count, cursor, spendable, amount_msat, outcome):
    issued = lnurl.issued(route)[before_count:]
    if len(issued) != 1 or issued[0][1] != amount_msat:
        raise CaseFailed(f"expected 1 {route} callback invoice for {amount_msat} msat, got {issued}")
    invoice = Invoice("", issued[0][2])
    return _paid(session, clients, cursor, spendable, invoice, amount_msat, outcome)


def run_lnurl_send(session, clients, sleep=time.sleep):
    """Exercises manual LNURL-pay, Lightning Send-All, slow-server busy/superseding,
    and Shop Till PIN-gated Send against a loopback HTTP LNURL-pay server."""
    board = session.board
    initial, cursor = session.home()
    if _pin_state(session) != "unset":
        raise CaseFailed("run_lnurl_send requires owner PIN unset at start")
    if initial.spendable_msat < MIN_LNURL_SEND_SPENDABLE_MSAT:
        raise CaseFailed(
            f"spendable {initial.spendable_msat} msat is under {MIN_LNURL_SEND_SPENDABLE_MSAT}: "
            "fund the board first, as `just regtest-smoke` does"
        )

    spendable = initial.spendable_msat
    with LoopbackLnurlServer(
        clients.lsp_invoice,
        clamped_max_msat=LNURL_CLAMP_MAX_MSAT,
        fixed_msat=LNURL_FIXED_MSAT,
        highmin_msat=LNURL_HIGHMIN_MSAT,
    ) as lnurl:
        board.tap(WAKE)

        # 1. Manual Lightning Address typed via keyboard -> exact-amount send.
        exact_msat = LNURL_EXACT_SATS * 1000
        board.tap(SEND)
        board.tap(RIGHT)
        for point in keyboard_points(lnurl.address("till")):
            board.tap(point)
        sleep(SETTLE_S)
        board.shot("lnurl-type-address")
        since = board.tap(RIGHT)
        _expect_lnurl_parsed(board, since, (1_000, 1_000_000_000))
        sleep(SETTLE_S)
        board.shot("lnurl-send-amount")
        for point in amount_points(LNURL_EXACT_SATS):
            board.tap(point)
        till_before = len(lnurl.issued("till"))
        prep_since = board.tap(RIGHT)
        _expect_lnurl_prepared(board, prep_since, exact_msat, False)
        outcome = _pay(board, exact_msat, prep_since, "lnurl-confirm-exact", sleep)
        exact_fee, spendable, cursor = _verify_lnurl_settled(
            session, clients, lnurl, "till", till_before, cursor, spendable, exact_msat, outcome
        )
        board.tap(WAKE)
        board.tap(BACK)

        # 2. Fixed-amount LUD-01 bech32 QR skips SendAmount straight to Preparing -> Confirm.
        board.tap(SEND)
        fixed_before = len(lnurl.issued("fixed"))
        since = _scan(board, lnurl.lnurl("fixed"))
        _expect_lnurl_parsed(board, since, (LNURL_FIXED_MSAT, LNURL_FIXED_MSAT))
        _expect_lnurl_prepared(board, since, LNURL_FIXED_MSAT, False)
        outcome = _pay(board, LNURL_FIXED_MSAT, since, "lnurl-confirm-fixed", sleep)
        fixed_fee, spendable, cursor = _verify_lnurl_settled(
            session,
            clients,
            lnurl,
            "fixed",
            fixed_before,
            cursor,
            spendable,
            LNURL_FIXED_MSAT,
            outcome,
        )
        board.tap(WAKE)
        board.tap(BACK)

        # 3. Clamped LNURL-pay Send-All (maxSendable < spendable).
        board.tap(SEND)
        since = _scan(board, lnurl.address("clamped"))
        _expect_lnurl_parsed(board, since, (1_000, LNURL_CLAMP_MAX_MSAT))
        clamped_before = len(lnurl.issued("clamped"))
        prep_since = board.tap(SEND_ALL)
        _expect_lnurl_prepared(board, prep_since, LNURL_CLAMP_MAX_MSAT, True)
        outcome = _pay(board, LNURL_CLAMP_MAX_MSAT, prep_since, "lnurl-confirm-clamped", sleep)
        clamped_fee, spendable, cursor = _verify_lnurl_settled(
            session,
            clients,
            lnurl,
            "clamped",
            clamped_before,
            cursor,
            spendable,
            LNURL_CLAMP_MAX_MSAT,
            outcome,
        )
        board.tap(WAKE)
        board.tap(BACK)

        # 4. LNURL-pay Send-All BelowMinimum keeps SendAmount open with fee-inclusive notice.
        board.tap(SEND)
        since = _scan(board, lnurl.address("highmin"))
        _expect_lnurl_parsed(board, since, (LNURL_HIGHMIN_MSAT, LNURL_HIGHMIN_MSAT * 10))
        prep_since = board.tap(SEND_ALL)
        tag = parse_lnurl_prepare_refused_line(
            board.wait(SWEEP_RESOLVE_S, prep_since, "send lnurl prepare refused (")
        )
        if tag != "BelowMinimum":
            raise CaseFailed(f"expected BelowMinimum prepare refusal, got {tag}")
        sleep(SETTLE_S)
        board.shot("lnurl-below-minimum")
        board.tap(LEFT)

        # 5. Slow server abandon -> immediate retry gets LnurlBusy -> release discards superseded.
        board.tap(SEND)
        slow_since = _scan(board, lnurl.address("slow"))
        lnurl.wait_slow_started(LOGGED_S)
        board.tap(BACK)
        board.tap(SEND)
        _expect_parse_refusal(board, lnurl.address("till"), "LnurlBusy")
        lnurl.release_slow()
        board.wait(SWEEP_RESOLVE_S, slow_since, "send lnurl resolve for superseded ticket ")
        board.tap(RIGHT)
        since = _scan(board, lnurl.address("till"))
        _expect_lnurl_parsed(board, since, (1_000, 1_000_000_000))
        board.tap(LEFT)

        # 6. Shop Till PIN-gated Send (I75) + amountless BOLT 11 Send-All.
        cleaned = False
        try:
            _switch_mode(board, MODE_SHOP_TILL, sleep=sleep)
            board.tap(MENU)
            board.tap(MENU_PIN)
            _type_pin(board, TEST_PIN)
            since = _type_pin(board, TEST_PIN)
            parse_pin_stored_line(board.wait(LOGGED_S, since, "pin stored"))
            sleep(SETTLE_S)
            board.tap(BACK)
            board.tap(BACK)

            board.tap(MENU)
            board.tap(SEND_MERCHANT)
            sleep(SETTLE_S)
            board.shot("lnurl-merchant-send-pin")
            _verify_pin(board, sleep)

            amountless = clients.lsp_invoice(None)
            _expect_parsed(board, amountless, None)
            prep_since = board.tap(SEND_ALL)
            bolt11_all_msat, bolt11_max_fee = parse_bolt11_send_all_ok_line(
                board.wait(LOGGED_S, prep_since, "bolt11 send-all ok: ")
            )
            if bolt11_all_msat <= 0 or bolt11_max_fee != default_max_fee_msat(bolt11_all_msat):
                raise CaseFailed(
                    f"unexpected bolt11 send-all quote: amount={bolt11_all_msat} "
                    f"max_fee={bolt11_max_fee}"
                )
            outcome = _pay(board, bolt11_all_msat, prep_since, "lnurl-confirm-bolt11-all", sleep)
            bolt11_fee, spendable, cursor = _paid(
                session, clients, cursor, spendable, amountless, bolt11_all_msat, outcome
            )
            board.tap(WAKE)
            board.tap(BACK)

            _switch_mode(board, MODE_PERSONAL, pin_code=TEST_PIN, sleep=sleep)
            _remove_pin(board, sleep)
            cleaned = True
        finally:
            if not cleaned:
                _clean_up_pin(session, sleep)

    restarted, _ = session.home()
    if restarted.spendable_msat != spendable:
        raise CaseFailed(
            f"spendable is {restarted.spendable_msat} msat after a restart, not {spendable}"
        )
    session.unasked_reset()
    print(
        f"PASS lnurl-send: exact={exact_msat} msat fee={exact_fee} msat "
        f"fixed={LNURL_FIXED_MSAT} msat fee={fixed_fee} msat "
        f"clamped={LNURL_CLAMP_MAX_MSAT} msat fee={clamped_fee} msat "
        f"bolt11_all={bolt11_all_msat} msat fee={bolt11_fee} msat "
        f"spendable={restarted.spendable_msat} msat",
        flush=True,
    )


def run_suite(session, clients, sleep=time.sleep):
    stages = (
        ("smoke", lambda: run_smoke(session, clients)),
        ("send", lambda: run_send(session, clients, sleep=sleep)),
        ("onchain-send", lambda: run_onchain_send(session, clients, sleep=sleep)),
        ("onchain-rbf", lambda: run_onchain_rbf(session, clients, sleep=sleep)),
        ("activity", lambda: run_activity(session, clients, sleep=sleep)),
        ("pin", lambda: run_pin(session, sleep=sleep)),
        ("force-close", lambda: run_force_close(session, clients)),
    )
    for name, stage in stages:
        try:
            stage()
        except DriverError as error:
            raise type(error)(f"suite stage {name}: {error}") from error


def main(argv):
    args = parse_args(argv)
    board = None
    try:
        os.makedirs(args.shots, exist_ok=True)
        env = parse_env_file(args.env_file)
        clients = RegtestClients(env, args.bitcoin_cli, args.ldk_server_cli, args.wallet)
        board = Board(args.remote, args.shots)
        session = BoardSession(board)
        run = {
            "activity": run_activity,
            "force-close": run_force_close,
            "lnurl-send": run_lnurl_send,
            "onboarding": lambda session, _clients: run_onboarding(session, env.wifi_qr),
            "onchain-rbf": run_onchain_rbf,
            "onchain-send": run_onchain_send,
            "pin": lambda session, _clients: run_pin(session),
            "send": run_send,
            "sleep": lambda session, _clients: run_sleep(session),
            "smoke": run_smoke,
            "suite": run_suite,
            "sweep": run_sweep,
        }
        run[args.command](session, clients)
        return 0
    except DriverError as error:
        print(f"FAIL {args.command}: {error}", file=sys.stderr, flush=True)
        return 1
    except OSError as error:
        print(f"FAIL {args.command}: {error}", file=sys.stderr, flush=True)
        return 1
    finally:
        if board is not None:
            board.close()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
