#!/usr/bin/env python3
# Spec 05, The receive test: drives the host program's steps and pays the node from a faucet.

import argparse
import fcntl
import functools
import http.client
import json
import os
import re
import subprocess
import sys
import threading
import time
import traceback
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass

FAUCET = "https://faucet.mutinynet.com/api/lnurlw"
# The most one invoice asks, and the most one run asks in all.
MAX_PAYMENT_SATS = 100_000
MAX_RUN_SATS = 150_000

# mutinynet-faucet-rs's reason for a payment LND failed for good with no route (src/lightning.rs):
# the one failure that says no payment left.
NO_ROUTE = "Payment failed: FailureReasonNoRoute"

# Deadlines, in seconds.
CONNECTED_S = 300
ADDRESS_S = 60
# A line the screen already shows the effect of, so in the log by then.
LOGGED_S = 10
RECORDED_S = 90
# The faucet answers only once it has paid (mutinynet-faucet-rs, src/main.rs).
FAUCET_S = 300
# From the faucet's `OK` to the node's own line.
ARRIVE_S = 120
PAID_S = 60
# Two status intervals and a margin.
BALANCE_S = 260
SHOTS = 5
BODY_MAX = 64 * 1024

# The header bar, blank on every screen: a tap there only wakes a sleeping one.
WAKE = (160, 20)
# The centre of each button and key on the 320x480 panel.
RECEIVE = (83, 444)
ADDRESS = (160, 444)
INVOICE = (260, 444)
BACK = (160, 444)
# The amount screens' keypad.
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


def key(digit):
    return KEYS[digit]


class CaseFailed(Exception):
    """This case failed, and no money is unaccounted for."""


class Stop(Exception):
    """The run cannot go on."""


class BadInvoice(Exception):
    pass


@dataclass(frozen=True)
class Bolt11:
    currency: str
    msat: int
    payment_hash: str


CHARSET = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"
# A signature's 65 bytes and the checksum, in 5-bit words (BOLT 11).
SIGNATURE, CHECKSUM, TIMESTAMP = 104, 6, 7
MSAT_PER = {"": 10**11, "m": 10**8, "u": 10**5, "n": 10**2}


def polymod(values):
    """BIP-173's checksum."""
    generator = (0x3B6A57B2, 0x26508E6D, 0x1EA119FA, 0x3D4233DD, 0x2A1462B3)
    check = 1
    for value in values:
        top = check >> 25
        check = (check & 0x1FFFFFF) << 5 ^ value
        for bit, term in enumerate(generator):
            check ^= term if top >> bit & 1 else 0
    return check


def decode(invoice):
    """The amount and payment hash of a lowercase BOLT 11 invoice. Its signature is not checked."""
    hrp, separator, data = invoice.rpartition("1")
    if (
        not separator
        or invoice != invoice.lower()
        or any(character not in CHARSET for character in data)
        or len(data) < TIMESTAMP + SIGNATURE + CHECKSUM
    ):
        raise BadInvoice(f"{invoice!r} is no lowercase bech32 invoice")
    words = [CHARSET.index(character) for character in data]
    expanded = [ord(c) >> 5 for c in hrp] + [0] + [ord(c) & 31 for c in hrp]
    if polymod(expanded + words) != 1:
        raise BadInvoice(f"{invoice!r} fails its checksum")
    prefix = re.fullmatch(r"ln([a-z]+)([0-9]+)([munp]?)", hrp)
    if prefix is None:
        raise BadInvoice(f"{invoice!r} names no amount")
    currency, digits, multiplier = prefix.groups()
    if multiplier == "p":
        if not digits.endswith("0"):
            raise BadInvoice(f"{invoice!r} names a fraction of a millisatoshi")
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
        raise BadInvoice(f"{invoice!r} has no one payment hash in whole fields")
    bits = functools.reduce(lambda sum_, word: sum_ << 5 | word, hashes[0], 0)
    return Bolt11(currency, msat, f"{bits >> 4:064x}")


@dataclass(frozen=True)
class Accepted:
    pass


@dataclass(frozen=True)
class NoRoute:
    reason: str


@dataclass(frozen=True)
class Unclear:
    why: str


def body_of(text):
    try:
        body = json.loads(text)
    except ValueError:
        return {}
    return body if isinstance(body, dict) else {}


def judge(status, text):
    """What the faucet's answer to the payment says (LUD-03). Only a no-route says none left."""
    body = {} if 300 <= status < 400 else body_of(text)
    if status == 200 and body.get("status") == "OK":
        return Accepted()
    if body.get("status") == "ERROR" and body.get("reason") == NO_ROUTE:
        return NoRoute(NO_ROUTE)
    return Unclear(f"HTTP {status}: {text!r}")


class NoRedirects(urllib.request.HTTPRedirectHandler):
    """A redirect would send the invoice to a server not named, or ask twice: a 3xx is an error."""

    def redirect_request(self, *_):
        return None


OPENER = urllib.request.build_opener(NoRedirects)


def get(url):
    """The status and body of a GET; an OSError or HTTPException if neither came."""
    request = urllib.request.Request(url, headers={"User-Agent": "receive-test"})
    try:
        with OPENER.open(request, timeout=FAUCET_S) as response:
            return response.status, response.read(BODY_MAX).decode("utf-8", "replace")
    except urllib.error.HTTPError as error:
        return error.code, error.read(BODY_MAX).decode("utf-8", "replace")


@dataclass(frozen=True)
class Offer:
    callback: str
    k1: str


def offer(faucet, msat):
    """The faucet's offer to pay `msat`. Nothing is asked of it yet, so a failure costs nothing."""
    try:
        status, text = get(faucet)
    except (OSError, http.client.HTTPException) as error:
        raise CaseFailed(f"getting {faucet}: {error}") from error
    body = body_of(text)
    callback, k1 = body.get("callback"), body.get("k1")
    low, high = body.get("minWithdrawable") or 0, body.get("maxWithdrawable")
    if (
        status != 200
        or body.get("tag") != "withdrawRequest"
        or not isinstance(callback, str)
        or not isinstance(k1, str)
        or not isinstance(low, int)
        or not isinstance(high, int)
    ):
        raise CaseFailed(f"{faucet} offers no withdrawal: HTTP {status}: {text!r}")
    if not low <= msat <= high:
        raise CaseFailed(f"the faucet pays {low} to {high} msat, not {msat}")
    # The invoice goes only to the server that was named.
    try:
        there = urllib.parse.urlsplit(callback)[:2]
    except ValueError as error:
        raise CaseFailed(f"{faucet} gives no callback URL: {callback!r}: {error}") from error
    if there != urllib.parse.urlsplit(faucet)[:2]:
        raise CaseFailed(f"{faucet} sends the invoice elsewhere: {callback!r}")
    return Offer(callback, k1)


def ask(offered, invoice):
    """Asks the faucet to pay `invoice`: once this is sent, money may move."""
    joint = "&" if "?" in offered.callback else "?"
    query = urllib.parse.urlencode({"k1": offered.k1, "pr": invoice})
    try:
        return judge(*get(offered.callback + joint + query))
    except (OSError, http.client.HTTPException) as error:
        return Unclear(f"no answer: {error}")


def claim(ledger, payment_hash):
    """Writes `payment_hash` down before it is asked for, refusing one already there."""
    try:
        with open(ledger, "a+", encoding="ascii") as file:
            fcntl.flock(file, fcntl.LOCK_EX)
            file.seek(0)
            held = file.read()
            if not re.fullmatch(r"(?:[0-9a-f]{64}\n)*", held):
                raise Stop(f"{ledger} is not one payment hash a line")
            if payment_hash in held.split():
                raise CaseFailed(f"{payment_hash} is in {ledger}: never asked twice")
            file.write(payment_hash + "\n")
            file.flush()
            os.fsync(file.fileno())
    except (OSError, UnicodeError) as error:
        raise Stop(f"writing {payment_hash} to {ledger}: {error}") from error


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


REPORT = re.compile(r"(ok|failed) [a-z]+ at=([0-9]+) ms=[0-9]+(?:: | )?(.*)")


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

    def step(self, line):
        try:
            self.process.stdin.write(line + "\n")
            self.process.stdin.flush()
            answer = self.process.stdout.readline()
        except OSError as error:
            raise Stop(f"the host program, at {line!r}: {error}") from error
        report = REPORT.fullmatch(answer.rstrip("\n"))
        if report is None:
            raise Stop(f"the host program answered {line!r} with {answer!r}")
        return Report(report[1] == "ok", int(report[2]), report[3])

    def done(self, line):
        report = self.step(line)
        if not report.ok:
            raise CaseFailed(f"{line!r}: {report.rest}")
        return report

    def tap(self, point):
        """Where the log stood when the tap went out."""
        return self.done(f"tap {point[0]} {point[1]}").at

    def find(self, seconds, since, needle):
        """The first line holding `needle` begun since, and the log's byte after it, or None."""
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
        """The codes on the screen, which is saved as `name`."""
        report = self.done(f"shot {os.path.join(self.shots, name)}.png")
        texts, mark, unreadable = report.rest.partition("qr-error=")
        return Codes(
            tuple(word[3:] for word in texts.split(" ") if word.startswith("qr=")),
            mark + unreadable,
        )

    def shoot_until(self, name, wanted):
        """Shots the screen until its codes are `wanted`, as a screen takes a moment to draw."""
        for _ in range(SHOTS):
            codes = self.shot(name)
            if wanted(codes):
                return codes
            time.sleep(1)
        raise CaseFailed(f"the {name} screen still shows {codes} after {SHOTS} shots")

    def shoot_until_no_code(self, name):
        """A code that does not read is a code."""
        self.shoot_until(name, lambda codes: codes == Codes((), ""))

    def close(self):
        try:
            self.process.stdin.close()
        except OSError as error:
            print(f"closing the host program's input: {error}", file=sys.stderr)
        self.process.wait()


@dataclass(frozen=True)
class Shown:
    """An invoice on the screen, checked against the console."""

    bolt11: str
    payment_hash: str
    msat: int
    fee_msat: int
    # Where the log stood when the Invoice button was tapped.
    since: int
    recorded_s: float


RECORDED = re.compile(r"recorded: ([0-9,]+) sat, LSP fee ([0-9]+) msat, ([0-9]+) characters$")
PAID = re.compile(r"paid: ([0-9]+) msat received, ([0-9]+) msat withheld$")
SPENDABLE = re.compile(r", spendable ([0-9]+) msat ")
# Not ", spendable ": LDK's channelmonitor logs "marked for spending, spendable at height N".
STATUS_NEEDLE = ", balance synced at "
QR_PREFIX = "bitcoin:?lightning="
# The boot ROM's line, one at every reset.
ROM_RESET = "rst:0x"


def spendable_in(line):
    found = SPENDABLE.search(line)
    if found is None:
        raise CaseFailed(f"no spendable balance in {line!r}")
    return int(found[1])


class Run:
    def __init__(self, board, faucet, ledger):
        self.board = board
        self.faucet = faucet
        self.ledger = ledger
        self.asked_sats = 0
        self.last_asked = None
        self.received_msat = 0
        # Where the log stood after the last payment's line.
        self.paid_at = "-"
        # Where the log stood after the ROM's line of the last reset asked for.
        self.booted = None

    def home(self):
        """Resets to the status screen; the spendable millisatoshis the node logs once connected."""
        self.unasked_reset()
        self.booted = None
        self.board.done("reset")
        rom = self.board.find(LOGGED_S, "-", ROM_RESET)
        if rom is None:
            raise CaseFailed(f"no {ROM_RESET!r} line after the reset")
        self.booted = rom[1]
        line = self.board.wait(CONNECTED_S, self.booted, ", lsp_connected true, ")
        self.board.tap(WAKE)
        return spendable_in(line)

    def unasked_reset(self):
        """Fails if the board has reset since the reset last asked for, which no step need see."""
        if self.booted is None:
            return
        found = self.board.find(0, self.booted, ROM_RESET)
        if found is not None:
            # Told once: the next check looks past it.
            self.booted = found[1]
            raise CaseFailed(f"the board reset unasked: {found[0]!r}")

    def address(self):
        self.board.shot("status")
        self.board.tap(WAKE)
        self.board.tap(RECEIVE)
        since = self.board.tap(ADDRESS)
        line = self.board.wait(ADDRESS_S, since, "new on-chain address ")
        address = line.split()[-1]
        codes = self.board.shoot_until("address", lambda codes: codes.texts).texts
        if codes != (f"bitcoin:{address.upper()}",):
            raise CaseFailed(f"the screen's codes {codes} are not the console's {address}")
        self.board.tap(BACK)
        return f"address {address}"

    def invoice(self, sats, name):
        """Types `sats` and reads the invoice off the screen. The console must agree."""
        self.board.tap(RECEIVE)
        for digit in str(sats):
            self.board.tap(key(digit))
        tapped = time.monotonic()
        since = self.board.tap(INVOICE)
        self.board.wait(RECORDED_S, since, " recorded: ")
        recorded_s = time.monotonic() - tapped
        codes = self.board.shoot_until(name, lambda codes: codes.texts).texts
        payload = codes[0].removeprefix(QR_PREFIX)
        if len(codes) != 1 or payload == codes[0] or payload != payload.upper():
            raise CaseFailed(f"the screen's codes {codes} are not {QR_PREFIX}<INVOICE>")
        bolt11 = payload.lower()
        try:
            decoded = decode(bolt11)
        except BadInvoice as error:
            raise CaseFailed(str(error)) from error
        if (decoded.currency, decoded.msat) != ("tbs", sats * 1000):
            raise CaseFailed(f"asked {sats} sat of signet, the code asks {decoded}")
        # Spec 05: matched by content, never by order.
        created = self.board.wait(LOGGED_S, since, f"nvoice created: {bolt11}")
        if not created.endswith(f"nvoice created: {bolt11}"):
            raise CaseFailed(f"the console's invoice is longer than the code's: {created!r}")
        line = self.board.wait(LOGGED_S, since, f"invoice {decoded.payment_hash} recorded: ")
        recorded = RECORDED.search(line)
        if recorded is None or (int(recorded[1].replace(",", "")), int(recorded[3])) != (
            sats,
            len(bolt11),
        ):
            raise CaseFailed(f"the recorded line is not this invoice's: {line!r}")
        return Shown(
            bolt11, decoded.payment_hash, decoded.msat, int(recorded[2]), since, recorded_s
        )

    def pay(self, shown):
        """Has the faucet pay `shown` and waits for the node's line that it arrived, its times
        counted from the asking."""
        sats = shown.msat // 1000
        if sats > MAX_PAYMENT_SATS:
            raise CaseFailed(f"{sats} sat is over one payment's {MAX_PAYMENT_SATS}")
        if self.asked_sats + sats > MAX_RUN_SATS:
            raise CaseFailed(f"{sats} sat takes the run over {MAX_RUN_SATS}")
        offered = offer(self.faucet, shown.msat)
        self.unasked_reset()
        claim(self.ledger, shown.payment_hash)
        self.asked_sats += sats
        self.last_asked = shown.payment_hash
        answers = []
        asking = threading.Thread(
            target=lambda: answers.append(ask(offered, shown.bolt11)), daemon=True
        )
        asked = time.monotonic()
        asking.start()
        # From here money may move: anything but the node's line or a clear no stops the run.
        try:
            return self.arrival(shown, asked, asking, answers)
        except CaseFailed as error:
            if answers and isinstance(answers[0], NoRoute):
                raise
            raise Stop(str(error)) from error

    def arrival(self, shown, asked, asking, answers):
        needle = f"PaymentReceived {shown.payment_hash}"
        accepted = None
        while True:
            found = self.board.find(2, shown.since, needle)
            if found is not None:
                arrived_s = time.monotonic() - asked
                break
            if asking.is_alive():
                if time.monotonic() - asked > FAUCET_S:
                    raise CaseFailed(f"no answer from the faucet in {FAUCET_S} s")
                continue
            answer = answers[0] if answers else Unclear("the request died")
            match answer:
                case Accepted():
                    accepted = accepted or time.monotonic()
                    if time.monotonic() - accepted > ARRIVE_S:
                        raise CaseFailed(f"the faucet said OK, and nothing came in {ARRIVE_S} s")
                case NoRoute(reason):
                    raise CaseFailed(f"the faucet found no route: {reason}")
                case Unclear(why):
                    raise CaseFailed(f"the faucet's answer is unclear: {why}")
        asking.join(FAUCET_S)
        answer = answers[0] if answers else Unclear("no answer")
        if answer != Accepted():
            # The money came, and the answer still says something else: a person looks.
            raise Stop(f"the payment arrived, but the faucet answered {answer}")
        self.paid_at = found[1]
        return arrived_s, asked

    def paid(self, shown, asked):
        """The node's `paid` line: its times, and the millisatoshis received."""
        line = self.board.wait(PAID_S, shown.since, f"invoice {shown.payment_hash} paid: ")
        paid_s = time.monotonic() - asked
        amounts = PAID.search(line)
        if amounts is None:
            raise CaseFailed(f"the paid line has no amounts: {line!r}")
        received, withheld = int(amounts[1]), int(amounts[2])
        self.received_msat += received
        if received + withheld != shown.msat or withheld > shown.fee_msat:
            raise CaseFailed(
                f"of {shown.msat} msat at a fee of {shown.fee_msat}: {line!r}"
            )
        return paid_s, received

    def invoice_for_case(self, sats, name, fee):
        """An invoice shown with an LSP fee or without, as `fee` says; else nothing is paid."""
        self.board.tap(WAKE)
        shown = self.invoice(sats, name)
        if (shown.fee_msat > 0) != fee:
            expected = "a fee" if fee else "no fee"
            raise CaseFailed(f"wanted {expected}: LSP fee {shown.fee_msat} msat")
        return shown

    def followed(self, shown):
        """Pays `shown`, which the node still follows; what arrived and when, as a report."""
        arrived_s, asked = self.pay(shown)
        paid_s, received = self.paid(shown, asked)
        return (
            f"{received} msat, recorded {shown.recorded_s:.1f} s, "
            f"arrived {arrived_s:.1f} s, paid {paid_s:.1f} s"
        )

    def receive(self, sats, name, fee):
        shown = self.invoice_for_case(sats, name, fee)
        report = self.followed(shown)
        self.board.shoot_until_no_code(f"{name}-received")
        self.board.tap(WAKE)
        self.board.tap(BACK)
        return report

    def after_back(self, sats):
        shown = self.invoice_for_case(sats, "back", fee=False)
        self.board.tap(BACK)
        # A tap that lands on nothing is `ok` too (spec 05): the code must be gone.
        self.board.shoot_until_no_code("after-back")
        return self.followed(shown)

    def after_reset(self, sats):
        """A reset ends the following (spec 01), so no `paid` line can come."""
        shown = self.invoice_for_case(sats, "reset", fee=False)
        self.home()
        arrived_s, _ = self.pay(shown)
        # No fee, so all of it.
        self.received_msat += shown.msat
        return (
            f"{shown.msat} msat, recorded {shown.recorded_s:.1f} s, "
            f"arrived {arrived_s:.1f} s, no paid line after a reset"
        )

    def balance(self, baseline):
        """Waits for a status line whose spendable is `baseline` and all that arrived."""
        wanted = baseline + self.received_msat
        since, seen = self.paid_at, None
        deadline = time.monotonic() + BALANCE_S
        while (left := int(deadline - time.monotonic())) > 0:
            found = self.board.find(left, since, STATUS_NEEDLE)
            if found is None:
                break
            line, since = found
            seen = spendable_in(line)
            if seen == wanted:
                return f"spendable {baseline} + {self.received_msat} = {seen} msat"
            if seen > wanted:
                break
        raise CaseFailed(
            f"spendable {seen} msat, not {baseline} + {self.received_msat} = {wanted}"
        )


def attempt(run, name, case):
    """Whether `case` passed, reported either way. An unasked reset fails it, whatever it did."""
    try:
        try:
            report = case()
        except CaseFailed as error:
            try:
                run.unasked_reset()
            except CaseFailed as reset:
                raise CaseFailed(f"{reset}; and {error}") from error
            raise
        run.unasked_reset()
    except Stop as error:
        raise Stop(f"{name}: {error}") from error
    except CaseFailed as error:
        print(f"FAIL {name}: {error}", flush=True)
        return False
    print(f"PASS {name}: {report}", flush=True)
    return True


def test(run, amount, fee_amount):
    """Whether every case passed."""
    baseline = run.home()
    cases = [
        ("address", run.address),
        ("invoice", lambda: run.receive(amount, "invoice", fee=False)),
        ("paid after Back", lambda: run.after_back(amount)),
        ("paid after a reset", lambda: run.after_reset(amount)),
    ]
    if fee_amount:
        cases.append(("with a fee", lambda: run.receive(fee_amount, "fee", fee=True)))
    passed = []
    for at, (name, case) in enumerate(cases):
        passed.append(attempt(run, name, case))
        # A failed case may leave any screen.
        if not passed[-1] and at + 1 < len(cases):
            run.home()
    passed.append(attempt(run, "balance", lambda: run.balance(baseline)))
    return all(passed)


def sats(word):
    value = int(word)
    if not 0 <= value <= MAX_PAYMENT_SATS:
        raise argparse.ArgumentTypeError(f"0 to {MAX_PAYMENT_SATS} sat, not {word}")
    return value


def arguments(words):
    parser = argparse.ArgumentParser(description="The receive test of spec 05.")
    parser.add_argument("--amount", type=sats, default=1000, help="sat an invoice asks")
    parser.add_argument(
        "--fee-amount", type=sats, default=0, help="sat above the room, 0 for no fee case"
    )
    parser.add_argument("--faucet", default=FAUCET)
    parser.add_argument("--ledger", required=True, help="the payment hashes ever asked for")
    parser.add_argument("--shots", required=True, help="the directory for the screens")
    parser.add_argument("remote", nargs="+", help="after --, the host program's command")
    args = parser.parse_args(words)
    if not args.amount:
        parser.error("--amount must be at least 1 sat")
    total = 3 * args.amount + args.fee_amount
    if total > MAX_RUN_SATS:
        parser.error(f"the run would ask {total} sat, over {MAX_RUN_SATS}")
    return args


def summary(run, ledger, why):
    print(f"STOPPED: {why}", flush=True)
    print(
        f"asked {run.asked_sats} sat in all, {run.received_msat} msat seen to arrive; "
        f"the last payment hash asked for is {run.last_asked}; all are in {ledger}",
        flush=True,
    )
    return 2


def main(words):
    args = arguments(words)
    os.makedirs(args.shots, exist_ok=True)
    board = Board(args.remote, args.shots)
    run = Run(board, args.faucet, args.ledger)
    try:
        return 0 if test(run, args.amount, args.fee_amount) else 1
    except (CaseFailed, Stop) as error:
        return summary(run, args.ledger, error)
    except BaseException as error:
        # A stop by hand, or a bug: once a payment is asked for, a person needs the summary.
        if run.last_asked is None:
            raise
        traceback.print_exc()
        return summary(run, args.ledger, type(error).__name__)
    finally:
        board.close()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
