#!/usr/bin/env python3
# Spec 05: unit tests for scripts/regtest-board.py pure helpers.

import contextlib
import importlib.util
import io
import pathlib
import tempfile
import unittest
from decimal import Decimal
from unittest import mock

SCRIPT = pathlib.Path(__file__).with_name("regtest-board.py")
SPEC = importlib.util.spec_from_file_location("regtest_board", SCRIPT)
MOD = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(MOD)


def encode_bech32(hrp, words, const):
    checksum_words = words + [0] * 6
    mod = MOD.polymod(MOD.hrp_expand(hrp) + checksum_words) ^ const
    checksum = [(mod >> 5 * (5 - i)) & 31 for i in range(6)]
    return hrp + "1" + "".join(MOD.CHARSET[w] for w in words + checksum)


def convert_8_to_5(raw):
    acc = 0
    bits = 0
    out = []
    for byte in raw:
        acc = (acc << 8) | byte
        bits += 8
        while bits >= 5:
            bits -= 5
            out.append((acc >> bits) & 31)
    if bits:
        out.append((acc << (5 - bits)) & 31)
    return out


def make_segwit_address(hrp, version, program, const=None):
    if const is None:
        const = MOD.BECH32_CONST if version == 0 else MOD.BECH32M_CONST
    return encode_bech32(hrp, [version] + convert_8_to_5(program), const)


def make_bolt11(currency, amount_part, payment_hash_hex=None):
    if payment_hash_hex is None:
        payment_hash_hex = "11" * 32
    timestamp = [0, 0, 0, 0, 0, 0, 1]
    hash_words = convert_8_to_5(bytes.fromhex(payment_hash_hex))
    assert len(hash_words) == 52
    tagged = [1, 1, 20] + hash_words
    sig = [0] * MOD.SIGNATURE
    return encode_bech32(f"ln{currency}{amount_part}", timestamp + tagged + sig, MOD.BECH32_CONST)


def valid_env_text(**overrides):
    data = {
        "REGTEST_BITCOIND_RPC": "192.0.2.1:11111",
        "REGTEST_BITCOIND_RPC_USER": "testuser",
        "REGTEST_BITCOIND_RPC_PASSWORD": "testpassword",
        "REGTEST_LSP_GRPC": "192.0.2.1:11112",
        "REGTEST_LSP_TLS_CERT": "/tmp/lsp.crt",
        "REGTEST_LSP_MACAROON": "/tmp/lsp.mac",
        "REGTEST_PAYER_GRPC": "198.51.100.1:22221",
        "REGTEST_PAYER_TLS_CERT": "/tmp/payer.crt",
        "REGTEST_PAYER_MACAROON": "/tmp/payer.mac",
    }
    data.update(overrides)
    lines = ["# sample regtest env", ""]
    for key, value in data.items():
        if value is not None:
            lines.append(f"export {key}={value}")
    return "\n".join(lines) + "\n"


def sample_channel(**overrides):
    data = {
        "user_channel_id": "01" * 16,
        "counterparty_node_id": "03" + "bb" * 32,
        "channel_id": "cc" * 32,
        "confirmations": 1,
        "is_usable": True,
        "force_close_spend_delay": 1440,
    }
    data.update(overrides)
    return MOD.ChannelInfo(**data)


class TestEnvParsing(unittest.TestCase):
    def test_valid_env_with_quotes_escapes_and_comments(self):
        text = (
            "# header\n"
            "export REGTEST_BITCOIND_RPC='[2001:db8::1]:11111' # v6\n"
            'REGTEST_BITCOIND_RPC_USER="user_1"\n'
            "export REGTEST_BITCOIND_RPC_PASSWORD=pa\\ ss\\$word\n"
            "export REGTEST_LSP_GRPC=192.0.2.1:11112\n"
            "export REGTEST_LSP_TLS_CERT=/tmp/lsp.crt\n"
            "export REGTEST_LSP_MACAROON=/tmp/lsp.mac\n"
            "export REGTEST_PAYER_GRPC=198.51.100.1:22221\n"
            "export REGTEST_PAYER_TLS_CERT=/tmp/payer.crt\n"
            "export REGTEST_PAYER_MACAROON=/tmp/payer.mac\n"
        )
        env = MOD.parse_env_text(text)
        self.assertEqual(env.bitcoind_host, "2001:db8::1")
        self.assertEqual(env.bitcoind_port, 11111)
        self.assertEqual(env.bitcoind_rpc_user, "user_1")
        self.assertEqual(env.bitcoind_rpc_password, "pa ss$word")

    def test_missing_each_required_key_rejected(self):
        for key in MOD.REQUIRED_ENV_KEYS:
            with self.subTest(key=key):
                with self.assertRaisesRegex(MOD.EnvError, key):
                    MOD.parse_env_text(valid_env_text(**{key: None}))

    def test_duplicate_key_rejected(self):
        text = valid_env_text() + "export REGTEST_LSP_GRPC=192.0.2.1:11113\n"
        with self.assertRaisesRegex(MOD.EnvError, "duplicate key REGTEST_LSP_GRPC"):
            MOD.parse_env_text(text)

    def test_shell_expansion_rejected_outside_single_quotes(self):
        with self.assertRaisesRegex(MOD.EnvError, "shell expansion"):
            MOD.parse_env_text(valid_env_text(REGTEST_BITCOIND_RPC_PASSWORD="$SECRET"))
        with self.assertRaisesRegex(MOD.EnvError, "shell expansion"):
            MOD.parse_env_text(valid_env_text(REGTEST_BITCOIND_RPC_PASSWORD='"$SECRET"'))

    def test_bad_host_port_variants_rejected(self):
        for bad, pattern in (
            ("192.0.2.1", "expected host:port"),
            ("192.0.2.1:0", "port out of range"),
            ("192.0.2.1:65536", "port out of range"),
            ("192.0.2.1:\u0661\u0662", "invalid port"),
            (":11111", "empty host"),
            ("[2001:db8::1:11111", "malformed bracketed IPv6"),
        ):
            with self.subTest(bad=bad):
                with self.assertRaisesRegex(MOD.EnvError, pattern):
                    MOD.parse_host_port(bad, "TEST")

    def test_missing_file_and_invalid_utf8(self):
        with self.assertRaisesRegex(MOD.EnvError, "No such file or directory"):
            MOD.parse_env_file("/nonexistent/regtest-board-test.env")
        with tempfile.NamedTemporaryFile(delete=True) as tmp:
            tmp.write(b"\xff\xfe\xfd")
            tmp.flush()
            with self.assertRaisesRegex(MOD.EnvError, "invalid UTF-8"):
                MOD.parse_env_file(tmp.name)


class TestBolt11AndAddressValidation(unittest.TestCase):
    def test_valid_regtest_invoice_multipliers(self):
        payment_hash = "ab" * 32
        for amount_part, sats in (("20u", 2000), ("2m", 200_000), ("20000n", 2000)):
            with self.subTest(amount_part=amount_part):
                invoice = make_bolt11("bcrt", amount_part, payment_hash)
                decoded = MOD.validate_regtest_invoice(
                    (f"bitcoin:?lightning={invoice.upper()}",), invoice, sats
                )
                self.assertEqual(decoded.currency, "bcrt")
                self.assertEqual(decoded.msat, sats * 1000)
                self.assertEqual(decoded.payment_hash, payment_hash)

    def test_wrong_currency_invoices_rejected(self):
        for currency in ("tbs", "tb", "bc"):
            with self.subTest(currency=currency):
                invoice = make_bolt11(currency, "20u")
                with self.assertRaisesRegex(MOD.ProtocolError, "expected bcrt currency"):
                    MOD.validate_regtest_invoice(
                        (f"bitcoin:?lightning={invoice.upper()}",), invoice, 2000
                    )

    def test_invoice_checksum_amount_case_and_mismatch_rejected(self):
        invoice = make_bolt11("bcrt", "20u")
        damaged = invoice[:-1] + ("q" if invoice[-1] != "q" else "p")
        with self.assertRaisesRegex(MOD.ProtocolError, "checksum"):
            MOD.decode_bolt11(damaged)
        with self.assertRaisesRegex(MOD.ProtocolError, "expected 3000000 msat"):
            MOD.validate_regtest_invoice(
                (f"bitcoin:?lightning={invoice.upper()}",), invoice, 3000
            )
        with self.assertRaisesRegex(MOD.ProtocolError, "uppercase"):
            MOD.validate_regtest_invoice((f"bitcoin:?lightning={invoice}",), invoice, 2000)
        other = make_bolt11("bcrt", "20u", "22" * 32)
        with self.assertRaisesRegex(MOD.ProtocolError, "does not match console"):
            MOD.validate_regtest_invoice(
                (f"bitcoin:?lightning={invoice.upper()}",), other, 2000
            )

    def test_valid_regtest_addresses(self):
        for version, program in (
            (0, bytes(range(20))),
            (0, bytes(range(32))),
            (1, bytes(range(32))),
        ):
            with self.subTest(version=version, length=len(program)):
                address = make_segwit_address("bcrt", version, program)
                self.assertEqual(
                    MOD.validate_regtest_address((f"bitcoin:{address.upper()}",), address),
                    address,
                )

    def test_wrong_hrp_const_checksum_and_mismatch_rejected(self):
        for hrp in ("tb", "bc"):
            addr = make_segwit_address(hrp, 0, bytes(range(20)))
            with self.assertRaisesRegex(MOD.ProtocolError, "expected bcrt address HRP"):
                MOD.validate_regtest_address((f"bitcoin:{addr.upper()}",), addr)
        wrong_v0 = make_segwit_address("bcrt", 0, bytes(range(20)), const=MOD.BECH32M_CONST)
        with self.assertRaisesRegex(MOD.ProtocolError, "checksum"):
            MOD.decode_segwit_address(wrong_v0)
        wrong_v1 = make_segwit_address("bcrt", 1, bytes(range(32)), const=MOD.BECH32_CONST)
        with self.assertRaisesRegex(MOD.ProtocolError, "checksum"):
            MOD.decode_segwit_address(wrong_v1)
        valid = make_segwit_address("bcrt", 0, bytes(range(20)))
        with self.assertRaisesRegex(MOD.ProtocolError, "do not match"):
            MOD.validate_regtest_address(("bitcoin:BCRT1QWRONG",), valid)


class TestLogParsers(unittest.TestCase):
    def test_parse_status_line(self):
        node_id = "03" + "ab" * 32
        line = (
            f"I (1234) tender-fw: node {node_id}: running true, lsp_connected true, "
            "graph 2 nodes and 1 channels, RGS snapshot of Some(100), "
            "lightning synced at Some(100), onchain synced at Some(100), "
            "spendable 1980000 msat pending 5000 msat held 0 sat uncounted false, "
            "balance synced at Some(100)"
        )
        snap = MOD.parse_status_line(line)
        self.assertEqual(snap.node_id, node_id)
        self.assertTrue(snap.running)
        self.assertTrue(snap.lsp_connected)
        self.assertEqual(snap.spendable_msat, 1_980_000)
        self.assertEqual(snap.pending_msat, 5_000)
        self.assertEqual(snap.held_sats, 0)
        self.assertFalse(snap.uncounted)
        held_line = (
            f"I (1235) tender-fw: node {node_id}: running true, lsp_connected true, "
            "graph 2 nodes and 1 channels, RGS snapshot of Some(100), "
            "lightning synced at Some(100), onchain synced at Some(100), "
            "spendable 0 msat pending 0 msat held 1,000 sat uncounted false, "
            "balance synced at Some(100)"
        )
        self.assertEqual(MOD.parse_status_line(held_line).held_sats, 1000)

    def test_parse_recorded_paid_and_pending_parts(self):
        self.assertEqual(
            MOD.parse_recorded_line(
                "invoice abcd recorded: 2,000 sat, LSP fee 20000 msat, 387 characters"
            ),
            (2000, 20_000, 387),
        )
        self.assertEqual(
            MOD.parse_paid_line("invoice abcd paid: 1980000 msat received, 20000 msat withheld"),
            (1_980_000, 20_000),
        )
        self.assertEqual(
            MOD.parse_pending_parts("balance read: pending 0 msat in 0 parts: none"), {}
        )
        self.assertEqual(
            MOD.parse_pending_parts(
                "balance read: pending 51000 msat in 2 parts: closing 1000 msat, no_channel 50000 msat"
            ),
            {"closing": 1000, "no_channel": 50_000},
        )
        with self.assertRaisesRegex(MOD.ProtocolError, "no status snapshot"):
            MOD.parse_status_line("not a status line")
        with self.assertRaisesRegex(MOD.ProtocolError, "malformed pending part 'broken'"):
            MOD.parse_pending_parts("balance read: pending 1 msat in 1 parts: broken")


class TestChannelsAndAccounting(unittest.TestCase):
    def test_select_confirmed_channel(self):
        board = "03" + "bb" * 32
        ch = sample_channel(counterparty_node_id=board)
        unrelated = sample_channel(
            user_channel_id="02" * 16,
            counterparty_node_id="02" + "ee" * 32,
            channel_id="ee" * 32,
            confirmations=0,
            is_usable=False,
            force_close_spend_delay=None,
        )
        self.assertEqual(MOD.select_confirmed_channel([unrelated, ch], board), ch)
        with self.assertRaisesRegex(MOD.ChannelError, "no channel found"):
            MOD.select_confirmed_channel([], board)
        with self.assertRaisesRegex(MOD.ChannelError, "expected 1 channel"):
            MOD.select_confirmed_channel([ch, sample_channel(channel_id="dd" * 32)], board)
        with self.assertRaisesRegex(MOD.ChannelError, "unconfirmed"):
            MOD.select_confirmed_channel([sample_channel(confirmations=0)], board)
        with self.assertRaisesRegex(MOD.ChannelError, "force_close_spend_delay 144, expected 1440"):
            MOD.select_confirmed_channel(
                [sample_channel(force_close_spend_delay=144)], board
            )

    def test_parse_channel_valid_null_delay_and_rejects_bool_int(self):
        parsed = MOD.parse_channel(
            {
                "user_channel_id": "01" * 16,
                "counterparty_node_id": "03" + "BB" * 32,
                "channel_id": "cc" * 32,
                "confirmations": 3,
                "is_usable": True,
                "force_close_spend_delay": 1440,
            }
        )
        self.assertEqual(parsed.counterparty_node_id, "03" + "bb" * 32)
        self.assertEqual(parsed.confirmations, 3)
        self.assertEqual(parsed.force_close_spend_delay, 1440)
        unaccepted = MOD.parse_channel(
            {
                "user_channel_id": "02" * 16,
                "counterparty_node_id": "02" + "ee" * 32,
                "channel_id": "ee" * 32,
                "confirmations": None,
                "is_usable": False,
                "force_close_spend_delay": None,
            }
        )
        self.assertEqual(unaccepted.confirmations, 0)
        self.assertIsNone(unaccepted.force_close_spend_delay)
        raw = {
            "user_channel_id": "01",
            "counterparty_node_id": "02",
            "channel_id": "03",
            "confirmations": True,
            "is_usable": True,
            "force_close_spend_delay": 1440,
        }
        with self.assertRaisesRegex(MOD.ChannelError, "confirmations"):
            MOD.parse_channel(raw)

    def test_accounting_checks(self):
        MOD.check_jit_receive(1_980_000, 20_000, 2_000_000, 20_000)
        with self.assertRaisesRegex(MOD.BalanceError, "withheld"):
            MOD.check_jit_receive(1_990_000, 10_000, 2_000_000, 20_000)
        with self.assertRaisesRegex(MOD.BalanceError, "positive JIT fee"):
            MOD.check_jit_receive(2_000_000, 0, 2_000_000, 0)

        self.assertEqual(
            MOD.check_splice_balance(1_980_000, 51_480_000, 50_000, 10_000), 500_000
        )
        with self.assertRaisesRegex(MOD.BalanceError, "did not increase"):
            MOD.check_splice_balance(1_980_000, 1_980_000, 50_000, 10_000)
        with self.assertRaisesRegex(MOD.BalanceError, "above deposit"):
            MOD.check_splice_balance(1_980_000, 52_000_000, 50_000, 10_000)
        with self.assertRaisesRegex(MOD.BalanceError, "exceeds bound"):
            MOD.check_splice_balance(1_980_000, 40_000_000, 50_000, 10_000)

        parts = MOD.parse_pending_parts(
            "balance read: pending 51100000 msat in 1 parts: no_channel 51100000 msat"
        )
        self.assertEqual(
            MOD.check_sweep_balance(51_480_000, parts["no_channel"], 10_000_000), 380_000
        )
        with self.assertRaisesRegex(MOD.BalanceError, "positive recovered"):
            MOD.check_sweep_balance(51_480_000, 0, 10_000_000)
        with self.assertRaisesRegex(MOD.BalanceError, "exceeds pre-close"):
            MOD.check_sweep_balance(51_480_000, 52_000_000, 10_000_000)
        with self.assertRaisesRegex(MOD.BalanceError, "exceeds bound"):
            MOD.check_sweep_balance(51_480_000, 40_000_000, 10_000_000)


class TestPollingAndCommands(unittest.TestCase):
    def test_poll_until_succeeds_and_times_out(self):
        now = [0.0]
        sleeps = []
        calls = [0]

        def clock():
            return now[0]

        def sleep(seconds):
            sleeps.append(seconds)
            now[0] += seconds

        def eventually():
            calls[0] += 1
            return "tx1" if calls[0] == 3 else None

        result = MOD.poll_until(eventually, 5.0, 1.0, "sweep", clock=clock, sleep=sleep)
        self.assertEqual(result, "tx1")
        self.assertEqual(sleeps, [1.0, 1.0])

        now[0] = 0.0
        sleeps.clear()
        with self.assertRaisesRegex(MOD.PollTimeoutError, "waiting for sweep"):
            MOD.poll_until(lambda: None, 2.5, 1.0, "sweep", clock=clock, sleep=sleep)
        self.assertEqual(sleeps, [1.0, 1.0, 0.5])

    def test_command_builders_and_parse_args(self):
        env = MOD.parse_env_text(valid_env_text())
        cmd = MOD.bitcoin_cli_cmd("/bin/bitcoin-cli", env, "harness", "getblockcount")
        self.assertEqual(
            cmd,
            [
                "/bin/bitcoin-cli",
                "-regtest",
                "-rpcconnect=192.0.2.1",
                "-rpcport=11111",
                "-rpcuser=testuser",
                "-stdinrpcpass",
                "-rpcwallet=harness",
                "getblockcount",
            ],
        )
        self.assertNotIn("testpassword", " ".join(cmd))
        self.assertEqual(
            MOD.ldk_cli_cmd("/bin/ldk-server-cli", "192.0.2.1:11112", "/tmp/c", "deadbeef", "list-channels"),
            [
                "/bin/ldk-server-cli",
                "-b",
                "192.0.2.1:11112",
                "-t",
                "/tmp/c",
                "-m",
                "deadbeef",
                "list-channels",
            ],
        )
        args_before = MOD.parse_args(
            ["--env-file", "stack.env", "--port", "/dev/ttyACM9", "smoke"]
        )
        self.assertEqual(args_before.command, "smoke")
        self.assertEqual(args_before.env_file, "stack.env")
        self.assertEqual(args_before.remote, ["just", "remote", "/dev/ttyACM9", "target/regtest-board.log"])
        args_after = MOD.parse_args(
            ["force-close", "--env-file", "stack.env", "--", "just", "remote", "/dev/ttyACM1", "out.log"]
        )
        self.assertEqual(args_after.command, "force-close")
        self.assertEqual(args_after.remote, ["just", "remote", "/dev/ttyACM1", "out.log"])

    def test_status_needle_ignores_ldk_spendable_output_log(self):
        ldk_line = (
            "I (169200) lightning::chain::channelmonitor: Received spendable output "
            "StaticPaymentOutput 0000:2 marked for spending, spendable at height 130"
        )
        status_line = (
            "I (170000) tender_fw_esp32p4::node: node "
            + "02"
            + "a" * 64
            + ": running true, lsp_connected true, graph 2 nodes and 1 channels, "
            "RGS snapshot of Some(1798178400s), lightning synced at Some(1798183682s), "
            "onchain synced at Some(1798183601s), spendable 0 msat pending 51650000 msat "
            "held 0 sat uncounted true, balance synced at Some(1798183601s)"
        )
        self.assertNotIn(MOD.STATUS_NEEDLE, ldk_line)
        self.assertIn(MOD.STATUS_NEEDLE, status_line)

        class FakeBoard:
            def __init__(self, lines):
                self.lines = lines

            def find(self, _seconds, since, needle):
                start = 0 if since == "-" else since
                for idx in range(start, len(self.lines)):
                    if needle in self.lines[idx]:
                        return self.lines[idx], idx + 1
                return None

        session = MOD.BoardSession(FakeBoard([ldk_line, status_line]))
        snap, cursor = session.wait_status(0, lambda s: s.spendable_msat == 0, "closing")
        self.assertEqual(snap.spendable_msat, 0)
        self.assertEqual(snap.pending_msat, 51_650_000)
        self.assertTrue(snap.uncounted)
        self.assertEqual(cursor, 2)


HASH = "ab" * 32


class TestSendHelpers(unittest.TestCase):
    def test_log_lines_are_parsed(self):
        prefix = "I (1234) tender_fw_esp32p4::node: "
        self.assertEqual(MOD.parse_parse_ok_line(prefix + "send parse ok: amount=500000 msat"), 500_000)
        self.assertIsNone(MOD.parse_parse_ok_line(prefix + "send parse ok: amount=none msat\r"))
        self.assertEqual(
            MOD.parse_parse_refused_line(prefix + "send parse refused: Malformed"), "Malformed"
        )
        self.assertEqual(
            MOD.parse_attempt_line(prefix + "send attempt: amount=500000 msat max_fee=55000 msat"),
            (500_000, 55_000),
        )
        for line, outcome in (
            ("send succeeded: amount=500000 msat fee=0 msat", MOD.Succeeded(500_000, 0)),
            ("send succeeded: amount=500000 msat fee=unknown msat", MOD.Succeeded(500_000, None)),
            ("send refused: AlreadyPaid retryable=false", MOD.Refused("AlreadyPaid", False)),
            ("send refused: NoRoute retryable=true", MOD.Refused("NoRoute", True)),
            ("send failed: reason=none", MOD.Failed("none")),
            ("send attempt: amount=1 msat max_fee=50000 msat", None),
            ("send answer for ticket 3 superseded", None),
        ):
            with self.subTest(line=line):
                self.assertEqual(MOD.parse_outcome_line(prefix + line), outcome)

    def test_a_line_of_another_kind_is_an_error(self):
        for parser, line in (
            (MOD.parse_parse_ok_line, "send parse refused: Expired"),
            (MOD.parse_parse_refused_line, "send parse ok: amount=1 msat"),
            (MOD.parse_attempt_line, "send attempt: amount=x msat max_fee=1 msat"),
        ):
            with self.subTest(line=line):
                with self.assertRaisesRegex(MOD.ProtocolError, "send "):
                    parser(line)

    def test_fee_cap_keypad_and_screen_points(self):
        self.assertEqual(MOD.default_max_fee_msat(500_000), 55_000)
        self.assertEqual(MOD.default_max_fee_msat(300_099), 53_000)
        self.assertEqual(MOD.amount_points(300), [(261, 216), (160, 384), (160, 384)])
        for point in (MOD.SEND, MOD.LEFT, MOD.RIGHT):
            self.assertEqual(point[1], 444)
            self.assertTrue(0 <= point[0] < 320)

    def test_invoice_command_and_response(self):
        self.assertEqual(
            MOD.bolt11_receive_args(500), ["bolt11-receive", "500sat", "-d", "tender regtest send"]
        )
        self.assertEqual(
            MOD.bolt11_receive_args(None), ["bolt11-receive", "-d", "tender regtest send"]
        )
        self.assertEqual(
            MOD.parse_invoice_response({"invoice": "lnbcrt1x", "payment_hash": HASH}),
            MOD.Invoice("lnbcrt1x", HASH),
        )
        for data, pattern in (
            ({}, "missing"),
            ({"invoice": "lntbs1x", "payment_hash": HASH}, "no regtest invoice"),
            ({"invoice": "lnbcrt1x", "payment_hash": "ab"}, "invalid payment_hash"),
        ):
            with self.subTest(data=data):
                with self.assertRaisesRegex(MOD.ProtocolError, pattern):
                    MOD.parse_invoice_response(data)

    def test_parse_args_takes_send(self):
        args = MOD.parse_args(["send", "--env-file", "stack.env"])
        self.assertEqual(args.command, "send")


class FakeSendBoard:
    """Logs what a board does for each step of `run_send`, as far as the script reads it."""

    def __init__(
        self,
        spendable_msat=51_000_000,
        fee_msat=0,
        duplicate="AlreadyPaid",
        estimate="Est. fee 0 sat",
    ):
        self.estimate = estimate
        self.lines = []
        self.steps = []
        self.sent = 0
        self.spendable_msat = spendable_msat
        self.fee_msat = fee_msat
        self.duplicate = duplicate
        self.invoices = {}
        self.paid = set()
        # The invoice on the amount or confirm screen.
        self.shown = None
        self.amount = None
        self.typed = ""

    def status(self):
        self.lines.append(
            f"node {'03' + 'ab' * 32}: running true, lsp_connected true, graph, "
            f"spendable {self.spendable_msat} msat pending 0 msat held 0 sat uncounted false, "
            "balance synced at Some(1)"
        )

    def done(self, line):
        self.steps.append(line)
        at = self.sent = len(self.lines)
        if line == "reset":
            self.lines.append("rst:0x1 (POWERON)")
            self.status()
        elif line.startswith("scan "):
            self.scan(line.removeprefix("scan "))
        return MOD.Report(True, at, "")

    def scan(self, text):
        if text in self.paid:
            self.shown = None
            self.lines.append(f"send parse refused: {self.duplicate}")
        elif (self.invoices.get(text) or 0) > self.spendable_msat:
            self.shown = None
            self.lines.append("send parse refused: AmountOverLimit")
        elif text in self.invoices:
            self.shown, self.amount, self.typed = text, self.invoices[text], ""
            said = "none" if self.amount is None else self.amount
            self.lines.append(f"send parse ok: amount={said} msat")
            if self.amount is not None:
                self.estimated()
        else:
            variant = "ZeroAmount" if text.endswith("?amount=0") else "Malformed"
            self.lines.append(f"send parse refused: {variant}")

    def tap(self, point):
        self.steps.append(f"tap {point[0]} {point[1]}")
        at = self.sent = len(self.lines)
        if self.shown is None:
            return at
        if self.amount is None:
            digits = {MOD.key(digit): digit for digit in "0123456789"}
            if point in digits:
                self.typed += digits[point]
            elif point == MOD.RIGHT:
                self.amount = int(self.typed) * 1000
                self.estimated()
        elif point == MOD.RIGHT:
            self.pay(self.amount)
        return at

    def estimated(self):
        self.lines.append(f"{self.estimate} for ticket 2")

    def shot(self, name):
        self.steps.append(f"shot {name}")
        return MOD.Codes((), "")

    def pay(self, amount):
        max_fee = MOD.default_max_fee_msat(amount)
        self.lines.append(f"send attempt: amount={amount} msat max_fee={max_fee} msat")
        self.paid.add(self.shown)
        self.spendable_msat -= amount + self.fee_msat
        self.lines.append(f"send succeeded: amount={amount} msat fee={self.fee_msat} msat")
        self.status()
        self.shown = None

    def find(self, _seconds, since, needle):
        for index in range(self.sent if since == "-" else since, len(self.lines)):
            if needle in self.lines[index]:
                return self.lines[index], index + 1
        return None

    def wait(self, seconds, since, needle):
        found = self.find(seconds, since, needle)
        if found is None:
            raise MOD.CaseFailed(f"no line holding {needle!r}")
        return found[0]


class FakeSendClients:
    def __init__(self, board, received_off_msat=0):
        self.board = board
        self.received_off_msat = received_off_msat
        self.made = {}

    def new_address(self):
        return "bcrt1qexample"

    def lsp_invoice(self, sats):
        payment_hash = f"{len(self.made):064x}"
        invoice = MOD.Invoice(f"lnbcrt{len(self.made)}x", payment_hash)
        amount = None if sats is None else sats * 1000
        self.board.invoices[invoice.bolt11] = amount
        self.made[payment_hash] = amount or MOD.AMOUNTLESS_SEND_SATS * 1000
        return invoice

    def lsp_payment(self, payment_id):
        return "SUCCEEDED", self.made[payment_id] + self.received_off_msat


class TestRunSend(unittest.TestCase):
    def run_send(self, board, clients=None):
        sleeps = []
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            MOD.run_send(
                MOD.BoardSession(board), clients or FakeSendClients(board), sleep=sleeps.append
            )
        return sleeps, out.getvalue()

    def test_the_whole_run_passes(self):
        board = FakeSendBoard(fee_msat=7)
        sleeps, out = self.run_send(board)
        self.assertEqual(board.spendable_msat, 51_000_000 - 800_000 - 14)
        self.assertEqual(sleeps, [MOD.GUARD_S] * 2)
        self.assertEqual(
            [step for step in board.steps if step.startswith("shot ")],
            ["shot send-confirm-fixed", "shot send-confirm-amountless"],
        )
        self.assertEqual(
            out,
            "PASS send: fixed=500000 msat fee=7 msat amountless=300000 msat fee=7 msat "
            "spendable=50199986 msat\n",
        )
        scans = [step for step in board.steps if step.startswith("scan ")]
        self.assertEqual(
            scans,
            [
                f"scan {MOD.GARBAGE_QR}",
                "scan bitcoin:bcrt1qexample?amount=0",
                "scan lnbcrt0x",
                "scan lnbcrt0x",
                "scan lnbcrt1x",
                "scan lnbcrt2x",
            ],
        )
        taps = " ".join(
            "scan" if step.startswith("scan ") else step.removeprefix("tap ").replace(" ", ",")
            for step in board.steps
            if not step.startswith("shot ")
        )
        send, left, right, back = "237,444", "83,444", "237,444", "160,444"
        wake = "160,20"
        self.assertEqual(
            taps,
            " ".join(
                [
                    "reset",
                    wake, send, "scan", right, "scan", left,
                    send, "scan", right, wake, back,
                    send, "scan", left,
                    send, "scan", "261,216 160,384 160,384", right, right, wake, back,
                    send, "scan", left,
                    "reset",
                ]
            ),
        )

    def test_an_unfunded_board_is_refused_before_any_tap(self):
        board = FakeSendBoard(spendable_msat=999_999)
        with self.assertRaisesRegex(MOD.CaseFailed, "fund the board first"):
            self.run_send(board)
        self.assertEqual(board.steps, ["reset"])

    def test_another_refusal_of_the_duplicate_fails(self):
        with self.assertRaisesRegex(MOD.CaseFailed, "expected parse refusal AlreadyPaid"):
            self.run_send(FakeSendBoard(duplicate="AlreadyPending"))

    def test_an_unavailable_estimate_fails_before_pay(self):
        board = FakeSendBoard(estimate="Est. fee unavailable")
        with self.assertRaisesRegex(MOD.CaseFailed, "fee estimate is unavailable"):
            self.run_send(board)
        self.assertEqual(board.paid, set())

    def test_estimate_lines_are_parsed(self):
        for wording in ("0 sat", "<1 sat", "1,234 sat", "unavailable"):
            with self.subTest(wording=wording):
                self.assertEqual(
                    MOD.parse_estimate_line(f"I (1) node: Est. fee {wording} for ticket 7"),
                    wording,
                )
        with self.assertRaisesRegex(MOD.ProtocolError, "no fee estimate"):
            MOD.parse_estimate_line("Est. fee checking... for ticket 7")

    def test_a_wrong_received_amount_fails(self):
        board = FakeSendBoard()
        with self.assertRaisesRegex(MOD.CaseFailed, "the LSP received 500001 msat"):
            self.run_send(board, FakeSendClients(board, received_off_msat=1))

    def test_find_bolt11_inbound_matches_hash_and_direction(self):
        h = "a" * 64
        data = {
            "list": [
                {"direction": "OUTBOUND", "kind": {"kind": {"bolt11": {"hash": h}}}, "status": "SUCCEEDED", "amount_msat": 500_000},
                {"direction": "INBOUND", "kind": {"kind": {"onchain": {"txid": h}}}, "status": "SUCCEEDED", "amount_msat": 500_000},
                {"direction": "INBOUND", "kind": None, "status": "SUCCEEDED", "amount_msat": 500_000},
                {"direction": "INBOUND", "kind": {"kind": {"bolt11": {"hash": h}}}, "status": "SUCCEEDED", "amount_msat": 500_000},
            ]
        }
        self.assertEqual(MOD.find_bolt11_inbound(data, h), ("SUCCEEDED", 500_000))
        self.assertIsNone(MOD.find_bolt11_inbound(data, "b" * 64))

        pending = {
            "list": [
                {"direction": "INBOUND", "kind": {"kind": {"bolt11": {"hash": h}}}, "status": "PENDING", "amount_msat": None},
            ]
        }
        self.assertEqual(MOD.find_bolt11_inbound(pending, h), ("PENDING", None))

        with self.assertRaises(MOD.Stop):
            MOD.find_bolt11_inbound({}, h)
        with self.assertRaises(MOD.Stop):
            MOD.find_bolt11_inbound({"list": "bad"}, h)
        with self.assertRaises(MOD.Stop):
            MOD.find_bolt11_inbound(
                {"list": [{"direction": "INBOUND", "kind": {"kind": {"bolt11": {"hash": h}}}, "status": 123, "amount_msat": 1}]},
                h,
            )
        with self.assertRaises(MOD.Stop):
            MOD.find_bolt11_inbound(
                {"list": [{"direction": "INBOUND", "kind": {"kind": {"bolt11": {"hash": h}}}, "status": "SUCCEEDED", "amount_msat": None}]},
                h,
            )

    def test_paid_polls_through_none_and_pending_and_fails_on_failed(self):
        board = FakeSendBoard(fee_msat=0)
        clients = FakeSendClients(board)
        seq = iter([None, ("PENDING", None), ("SUCCEEDED", 500_000)])
        clients.lsp_payment = lambda _h: next(seq)
        inv = MOD.Invoice("lnbcrt1x", "c" * 64)
        board.spendable_msat = 50_500_000
        board.status()
        fee, expected, _ = MOD._paid(
            MOD.BoardSession(board), clients, 0, 51_000_000, inv, 500_000, MOD.Succeeded(500_000, 0)
        )
        self.assertEqual((fee, expected), (0, 50_500_000))

        clients.lsp_payment = lambda _h: ("FAILED", None)
        with self.assertRaisesRegex(MOD.CaseFailed, "failed"):
            MOD._paid(
                MOD.BoardSession(board), clients, 0, 51_000_000, inv, 500_000, MOD.Succeeded(500_000, 0)
            )


TXID = "cd" * 32


class FakeOnchainBoard:
    """Logs what a board does for each step of `run_onchain_send`."""

    def __init__(
        self,
        spendable_msat=200_000_000,
        fee_sats=300,
        spent_msat=None,
        outcome=None,
        cancel_pays=False,
    ):
        self.spendable_msat = spendable_msat
        self.fee_sats = fee_sats
        # The reserve released by the smaller channel.
        self.spent_msat = (50_000 + fee_sats) * 1000 - 500_000 if spent_msat is None else spent_msat
        self.outcome = outcome
        self.cancel_pays = cancel_pays
        self.lines = []
        self.steps = []
        self.sent = 0
        self.screen = "status"

    def status(self):
        self.lines.append(
            f"node {'03' + 'ab' * 32}: running true, lsp_connected true, graph, "
            f"spendable {self.spendable_msat} msat pending 0 msat held 0 sat uncounted false, "
            "balance synced at Some(1)"
        )

    def done(self, line):
        self.steps.append(line)
        at = self.sent = len(self.lines)
        if line == "reset":
            self.lines.append("rst:0x1 (POWERON)")
            self.status()
        elif line.startswith("scan ") and self.screen == "camera":
            asked = "50000" if "?amount=" in line else "none"
            self.screen = "amount" if asked == "none" else "confirm"
            self.lines.append(f"onchain parse ok: asked={asked} sat")
            if asked != "none":
                self.lines.append("onchain preflight ok: normal=1 sat/vB for ticket 1")
        return MOD.Report(True, at, "")

    def tap(self, point):
        self.steps.append(f"tap {point[0]} {point[1]}")
        at = self.sent = len(self.lines)
        if self.screen == "status" and point == MOD.SEND:
            self.screen = "camera"
        elif self.screen == "amount" and point == MOD.ONCHAIN_NEXT:
            self.screen = "cancel"
            self.lines.append("onchain preflight ok: normal=1 sat/vB for ticket 1")
        elif self.screen == "cancel" and point == MOD.LEFT:
            self.screen = "status"
            if self.cancel_pays:
                self.lines.append(
                    "onchain send attempt: amount=1000 sat rate=1 sat/vB "
                    "below_estimate=false dup=refuse"
                )
        elif self.screen == "confirm" and point == MOD.RIGHT:
            self.pay()
        elif self.screen == "sent" and point == MOD.BACK:
            self.screen = "status"
        return at

    def pay(self):
        self.screen = "sent"
        self.lines.append(
            "onchain send attempt: amount=50000 sat rate=1 sat/vB below_estimate=false dup=refuse"
        )
        self.lines.append("onchain send negotiating")
        self.lines.append(
            self.outcome
            or f"onchain send confirming: amount=50000 sat fee={self.fee_sats} sat txid={TXID}"
        )
        self.spendable_msat -= self.spent_msat
        self.status()

    def shot(self, name):
        self.steps.append(f"shot {name}")
        return MOD.Codes((), "")

    def find(self, _seconds, since, needle):
        for index in range(self.sent if since == "-" else since, len(self.lines)):
            if needle in self.lines[index]:
                return self.lines[index], index + 1
        return None

    def wait(self, seconds, since, needle):
        found = self.find(seconds, since, needle)
        if found is None:
            raise MOD.CaseFailed(f"no line holding {needle!r}")
        return found[0]


class FakeOnchainClients:
    def __init__(self, received=50_000):
        self.received = received
        self.addresses = 0
        self.mined = []

    def new_address(self):
        self.addresses += 1
        return f"bcrt1qexample{self.addresses}"

    def get_raw_mempool(self):
        return [TXID]

    def mine(self, blocks):
        self.mined.append(blocks)
        return ["bb" * 32] * blocks

    def lsp_list_channels(self):
        funding = TXID if self.mined else "00" * 32
        return [sample_channel(counterparty_node_id="03" + "ab" * 32, funding_txid=funding)]

    def received_sats(self, _txid, _block_hash, _address):
        return self.received


class TestRunOnchainSend(unittest.TestCase):
    def run_onchain(self, board, clients=None):
        clients = clients or FakeOnchainClients()
        sleeps = []
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            MOD.run_onchain_send(MOD.BoardSession(board), clients, sleep=sleeps.append)
        return clients, sleeps, out.getvalue()

    def test_a_cancel_and_a_paid_send_pass(self):
        board = FakeOnchainBoard()
        clients, sleeps, out = self.run_onchain(board)
        self.assertEqual(
            board.steps,
            [
                "reset",
                "tap 160 20",
                "tap 237 444",
                "scan bcrt1qexample1",
                "shot onchain-amount",
                "tap 59 216",
                "tap 160 384",
                "tap 160 384",
                "tap 160 384",
                "tap 263 444",
                "shot onchain-confirm-cancel",
                "tap 83 444",
                "tap 237 444",
                "scan bitcoin:bcrt1qexample2?amount=0.0005",
                "shot onchain-confirm",
                "tap 237 444",
                "shot onchain-sent",
                "tap 160 444",
            ],
        )
        self.assertEqual(clients.mined, [1])
        self.assertEqual(sleeps, [MOD.SETTLE_S, MOD.GUARD_S, MOD.GUARD_S, MOD.SETTLE_S])
        self.assertEqual(
            out,
            f"PASS onchain-send: amount=50000 sat fee=300 sat txid={TXID} "
            "spendable=150200000 msat\n",
        )

    def test_an_unfunded_board_is_refused_before_any_tap(self):
        board = FakeOnchainBoard(spendable_msat=64_999_999)
        with self.assertRaisesRegex(MOD.CaseFailed, "fund the board first"):
            self.run_onchain(board)
        self.assertEqual(board.steps, ["reset"])

    def test_each_broken_end_fails(self):
        for board, clients, pattern in (
            (FakeOnchainBoard(cancel_pays=True), None, "`Cancel` started a send"),
            (
                FakeOnchainBoard(outcome="onchain send refused: Busy retryable=true"),
                None,
                "Refused\\(variant='Busy'",
            ),
            (
                FakeOnchainBoard(outcome="onchain send failed: reason=PeerDisconnected"),
                None,
                "Failed\\(reason='PeerDisconnected'",
            ),
            (FakeOnchainBoard(fee_sats=10_001), None, "fee of at most 10000 sat"),
            (FakeOnchainBoard(), FakeOnchainClients(received=49_999), "received 49999 sat"),
        ):
            with self.subTest(pattern=pattern):
                with self.assertRaisesRegex(MOD.CaseFailed, pattern):
                    self.run_onchain(board, clients)

    def test_a_balance_that_did_not_fall_fails(self):
        with self.assertRaisesRegex(MOD.CaseFailed, "spendable down by 50000 sat"):
            self.run_onchain(FakeOnchainBoard(spent_msat=0))

    def test_splice_out_balance_bounds(self):
        for spent in (49_000_000, 50_301_000):
            self.assertEqual(
                MOD.check_splice_out_balance(100_000_000, 100_000_000 - spent, 50_000, 300), spent
            )
        for spent in (48_999_999, 50_301_001):
            with self.subTest(spent=spent):
                with self.assertRaisesRegex(MOD.BalanceError, f"fell by {spent} msat"):
                    MOD.check_splice_out_balance(100_000_000, 100_000_000 - spent, 50_000, 300)

    def test_onchain_lines_are_parsed(self):
        prefix = "I (1) tender_fw_esp32p4::node: "
        self.assertIsNone(
            MOD.parse_onchain_parse_ok_line(prefix + "onchain parse ok: asked=none sat\r")
        )
        self.assertEqual(
            MOD.parse_onchain_outcome_line(
                prefix + f"onchain send confirming: amount=unknown sat fee=unknown sat txid={TXID}"
            ),
            MOD.Confirming(None, None, TXID),
        )
        self.assertIsNone(MOD.parse_onchain_outcome_line(prefix + "onchain send negotiating"))
        with self.assertRaisesRegex(MOD.ProtocolError, "no parsed address"):
            MOD.parse_onchain_parse_ok_line(prefix + "send parse refused: Malformed")
        with self.assertRaisesRegex(MOD.ProtocolError, "no first on-chain attempt"):
            MOD.parse_onchain_attempt_line(
                prefix + "onchain send attempt: amount=all rate=1 sat/vB below_estimate=false dup=refuse"
            )

    def test_the_channels_funding_txid_is_read(self):
        raw = {"user_channel_id": "01", "counterparty_node_id": "02", "channel_id": "03"}
        self.assertEqual(
            MOD.parse_channel({**raw, "funding_txo": {"txid": TXID, "vout": 0}}).funding_txid, TXID
        )
        self.assertIsNone(MOD.parse_channel(raw).funding_txid)
        with self.assertRaisesRegex(MOD.ChannelError, "funding_txo has no txid"):
            MOD.parse_channel({**raw, "funding_txo": {"vout": 0}})

    def test_received_sats_reads_btc_without_floats(self):
        clients = MOD.RegtestClients.__new__(MOD.RegtestClients)
        clients._btc = lambda *_args, **_kw: (
            '{"confirmations": 1, "vout": [{"value": 0.00050000, "scriptPubKey": {"address": "a"}},'
            ' {"value": 0.00000029, "scriptPubKey": {"address": "a"}}]}'
        )
        self.assertEqual(clients.received_sats(TXID, "bb" * 32, "a"), 50_029)
        clients._btc = lambda *_args, **_kw: '{"confirmations": 0, "vout": [{"value": 0.00050000, "scriptPubKey": {"address": "a"}}]}'
        self.assertEqual(clients.received_sats(TXID, "bb" * 32, "a"), 0)
        clients._btc = lambda *_args, **_kw: "[]"
        with self.assertRaisesRegex(MOD.Stop, "no transaction"):
            clients.received_sats(TXID, "bb" * 32, "a")

    def test_the_amounts_agree_and_parse_args_takes_onchain_send(self):
        self.assertEqual(
            MOD.ONCHAIN_SEND_BTC,
            f"{Decimal(MOD.ONCHAIN_SEND_SATS) / Decimal(100_000_000):.4f}",
        )
        self.assertEqual(
            MOD.SPLICE_DEPOSIT_BTC,
            f"{Decimal(MOD.SPLICE_DEPOSIT_SATS) / Decimal(100_000_000):.3f}",
        )
        args = MOD.parse_args(["onchain-send", "--env-file", "e"])
        self.assertEqual(args.command, "onchain-send")


class FakeActivityBoard:
    """Draws the screen a tap leads to, as a PNG file holding the screen's name."""

    def __init__(self, shots, entries=4, dead=()):
        self.shots = shots
        self.entries = entries
        # Taps that do nothing.
        self.dead = dead
        self.screen = "status"
        self.lines = []
        self.taps = []

    def done(self, line):
        at = len(self.lines)
        if line == "reset":
            self.screen = "status"
            self.lines.append("rst:0x1 (POWERON)")
            self.lines.append(
                f"node {'03' + 'ab' * 32}: running true, lsp_connected true, graph, "
                "spendable 1 msat pending 0 msat held 0 sat uncounted false, "
                "balance synced at Some(1)"
            )
        return MOD.Report(True, at, "")

    def tap(self, point):
        at = len(self.lines)
        self.taps.append(point)
        if point in self.dead:
            return at
        back = MOD.BACK if self.entries <= MOD.ACTIVITY_ROWS else MOD.ACTIVITY_BACK_PAGED
        moves = {
            ("status", MOD.MENU): "menu",
            ("menu", MOD.ACTIVITY): "list",
            ("menu", MOD.BACK): "status",
            ("list", MOD.ACTIVITY_TOGGLE): "dates",
            ("dates", MOD.ACTIVITY_ROW_0): "detail",
            ("detail", MOD.BACK): "dates",
            ("dates", back): "menu",
        }
        self.screen = moves.get((self.screen, point), self.screen)
        if point == MOD.ACTIVITY and self.screen == "list":
            self.lines.append(f"activity page of {self.entries} entries for ticket 1")
        return at

    def shot(self, name):
        with open(f"{self.shots}/{name}.png", "wb") as handle:
            handle.write(self.screen.encode())
        return MOD.Codes((), "")

    def find(self, _seconds, since, needle):
        for index in range(0 if since == "-" else since, len(self.lines)):
            if needle in self.lines[index]:
                return self.lines[index], index + 1
        return None

    def wait(self, seconds, since, needle):
        found = self.find(seconds, since, needle)
        if found is None:
            raise MOD.CaseFailed(f"no line holding {needle!r}")
        return found[0]


class TestRunActivity(unittest.TestCase):
    def run_activity(self, **options):
        with tempfile.TemporaryDirectory() as shots:
            board = FakeActivityBoard(shots, **options)
            sleeps = []
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                MOD.run_activity(MOD.BoardSession(board), None, sleep=sleeps.append)
            names = sorted(path.stem for path in pathlib.Path(shots).iterdir())
        return board, sleeps, out.getvalue(), names

    def test_a_list_of_one_screen_and_of_several_pass(self):
        for entries, back in ((5, MOD.BACK), (6, MOD.ACTIVITY_BACK_PAGED)):
            with self.subTest(entries=entries):
                board, sleeps, out, names = self.run_activity(entries=entries)
                self.assertEqual(
                    board.taps,
                    [
                        MOD.WAKE,
                        MOD.MENU,
                        MOD.ACTIVITY,
                        MOD.ACTIVITY_TOGGLE,
                        MOD.ACTIVITY_ROW_0,
                        MOD.BACK,
                        back,
                        MOD.BACK,
                    ],
                )
                self.assertEqual(board.screen, "status")
                self.assertEqual(sleeps, [MOD.SETTLE_S])
                self.assertIn(f"PASS activity: entries={entries} ", out)
                self.assertEqual(
                    names,
                    [
                        "activity-detail",
                        "activity-list",
                        "activity-list-utc",
                        "activity-menu",
                        "activity-status",
                        "menu",
                    ],
                )

    def test_each_broken_step_fails(self):
        for options, pattern in (
            ({"entries": 2}, "2 activity entries, under 3"),
            ({"dead": (MOD.ACTIVITY_TOGGLE,)}, "time toggle left the activity list unchanged"),
            ({"dead": (MOD.ACTIVITY_ROW_0,)}, "first row opened no detail"),
            ({"entries": 6, "dead": (MOD.ACTIVITY_BACK_PAGED,)}, "did not reach the menu"),
        ):
            with self.subTest(pattern=pattern):
                with self.assertRaisesRegex(MOD.CaseFailed, pattern):
                    self.run_activity(**options)


class FakeSleepBoard:
    """A board whose screen has slept by the time the script waits for it."""

    def __init__(
        self, shots, sleeps=True, shot_wakes=False, swallows=True, second_tap=True
    ):
        self.shots = shots
        self.sleeps = sleeps
        self.shot_wakes = shot_wakes
        self.swallows = swallows
        self.second_tap = second_tap
        self.asleep = False
        self.screen = "status"
        self.lines = []
        self.taps = []

    def done(self, line):
        at = len(self.lines)
        if line == "reset":
            self.lines.append("rst:0x1 (POWERON)")
            self.lines.append(
                f"node {'03' + 'ab' * 32}: running true, lsp_connected true, graph, "
                "spendable 1 msat pending 0 msat held 0 sat uncounted false, "
                "balance synced at Some(1)"
            )
        return MOD.Report(True, at, "")

    def wake(self):
        self.asleep = False
        self.lines.append("screen awake")

    def tap(self, point):
        at = len(self.lines)
        self.taps.append(point)
        if self.asleep:
            self.wake()
            if self.swallows:
                return at
        if point == MOD.RECEIVE and self.second_tap:
            self.screen = "amount"
        return at

    def shot(self, name):
        if self.asleep and self.shot_wakes:
            self.wake()
        with open(f"{self.shots}/{name}.png", "wb") as handle:
            handle.write(self.screen.encode())
        return MOD.Codes((), "")

    def find(self, _seconds, since, needle):
        if needle == "screen asleep" and self.sleeps:
            self.asleep = True
            self.lines.append(needle)
        for index in range(0 if since == "-" else since, len(self.lines)):
            if needle in self.lines[index]:
                return self.lines[index], index + 1
        return None

    def wait(self, seconds, since, needle):
        found = self.find(seconds, since, needle)
        if found is None:
            raise MOD.CaseFailed(f"no line holding {needle!r}")
        return found[0]


class TestRunSleep(unittest.TestCase):
    def run_sleep(self, **options):
        with tempfile.TemporaryDirectory() as shots:
            board = FakeSleepBoard(shots, **options)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                MOD.run_sleep(MOD.BoardSession(board))
        return board, out.getvalue()

    def test_a_swallowed_wake_tap_and_a_live_second_tap_pass(self):
        board, out = self.run_sleep()
        self.assertEqual(board.taps, [MOD.WAKE, MOD.RECEIVE, MOD.RECEIVE])
        self.assertEqual(board.screen, "amount")
        self.assertIn("PASS sleep: ", out)

    def test_each_broken_step_fails(self):
        for options, pattern in (
            ({"sleeps": False}, "did not sleep"),
            ({"shot_wakes": True}, "a shot woke the screen"),
            ({"swallows": False}, "was not swallowed"),
            ({"second_tap": False}, "opened no amount screen"),
        ):
            with self.subTest(pattern=pattern):
                with self.assertRaisesRegex(MOD.CaseFailed, pattern):
                    self.run_sleep(**options)

    def test_parse_args_takes_sleep(self):
        self.assertEqual(MOD.parse_args(["sleep", "--env-file", "e"]).command, "sleep")


class FakePinBoard:
    """Logs what a board does for each step of `run_pin`: its screens, its PIN and its count of
    wrong attempts, which outlive a reset."""

    def __init__(self, pin=None, state=None, cooldown_s=30, gated=True, dead=(), drop=None):
        self.pin = pin
        # What the boot read says instead of the PIN's presence.
        self.state = state
        self.cooldown_s = cooldown_s
        self.gated = gated
        # Taps that do nothing before the first reset after the stage's own.
        self.dead = dead
        # A line the board never logs.
        self.drop = drop
        self.attempts = 0
        self.resets = 0
        self.screen = "status"
        self.typed = ""
        self.first = None
        self.lines = []
        self.steps = []
        self.sent = 0
        self.shots = "out"

    def log(self, line):
        if self.drop is None or not line.startswith(self.drop):
            self.lines.append(line)

    def done(self, line):
        self.steps.append(line)
        at = self.sent = len(self.lines)
        if line == "reset":
            self.resets += 1
            self.screen, self.typed = "status", ""
            self.log("rst:0x1 (POWERON)")
            self.log(f"owner PIN: {self.state or ('unset' if self.pin is None else 'set')}")
            self.log(
                f"node {'03' + 'ab' * 32}: running true, lsp_connected true, graph, "
                "spendable 1 msat pending 0 msat held 0 sat uncounted false, "
                "balance synced at Some(1)"
            )
        elif line.startswith("scan "):
            if self.screen != "camera":
                raise MOD.CaseFailed(f"scan on the {self.screen} screen")
            self.screen = "refused"
            self.log("send parse refused: Malformed")
            self.log("camera thread exiting: stack high-water mark 1 B free of 2 B")
        return MOD.Report(True, at, "")

    def tap(self, point):
        self.steps.append(f"tap {point[0]} {point[1]}")
        at = self.sent = len(self.lines)
        if self.resets == 1 and point in self.dead:
            return at
        digits = {MOD.key(digit): digit for digit in "0123456789"}
        if self.screen in ("new", "repeat", "send-pin", "menu-pin") and point in digits:
            self.typed += digits[point]
            if len(self.typed) == 6:
                self.entered()
            return at
        move = {
            ("status", MOD.RECEIVE): "amount",
            ("status", MOD.SEND): "send-pin" if self.pin and self.gated else "camera",
            ("status", MOD.MENU): "menu",
            ("address", MOD.BACK): "status",
            ("menu", MOD.ACTIVITY): "activity",
            ("menu", MOD.MENU_PIN): "menu-pin" if self.pin else "new",
            ("menu", MOD.BACK): "status",
            ("activity", MOD.BACK): "menu",
            ("done", MOD.BACK): "menu",
            ("refused", MOD.LEFT): "status",
            ("manage", MOD.REMOVE_PIN): "remove",
        }
        if self.screen == "amount" and point == MOD.ADDRESS:
            self.screen = "address"
            self.log("new on-chain address bcrt1qexample")
        elif self.screen == "remove" and point == MOD.RIGHT:
            self.pin, self.screen = None, "done"
            self.log("pin removed")
        else:
            self.screen = move.get((self.screen, point), self.screen)
            if point == MOD.ACTIVITY and self.screen == "activity":
                self.log("activity page of 1 entries for ticket 1")
        return at

    def entered(self):
        typed, self.typed = self.typed, ""
        if self.screen == "new":
            self.first, self.screen = typed, "repeat"
        elif self.screen == "repeat":
            self.pin, self.screen = typed, "done"
            self.log("pin stored (401 ms)")
        elif typed == self.pin:
            self.attempts = 0
            self.screen = "camera" if self.screen == "send-pin" else "manage"
            self.log("pin verified (402 ms)")
        else:
            self.attempts += 1
            cooldown_s = self.cooldown_s if self.attempts == 4 else 0
            self.log(
                f"pin wrong: attempts={self.attempts}, cooldown={cooldown_s}s (403 ms)"
            )

    def shot(self, name):
        self.steps.append(f"shot {name}")
        return MOD.Codes((), "")

    def find(self, _seconds, since, needle):
        for index in range(self.sent if since == "-" else since, len(self.lines)):
            if needle in self.lines[index]:
                return self.lines[index], index + 1
        return None

    def wait(self, seconds, since, needle):
        found = self.find(seconds, since, needle)
        if found is None:
            raise MOD.CaseFailed(f"no line holding {needle!r}")
        return found[0]


class TestRunPin(unittest.TestCase):
    def run_pin(self, board):
        sleeps = []
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            MOD.run_pin(MOD.BoardSession(board), sleep=sleeps.append)
        return sleeps, out.getvalue(), err.getvalue()

    def test_the_whole_run_passes(self):
        board = FakePinBoard()
        sleeps, out, err = self.run_pin(board)
        self.assertEqual(out, "PASS pin: set_ms=401 verify_ms=402 wrong_ms=403 shots=out\n")
        self.assertEqual(err, "")
        self.assertIsNone(board.pin)
        self.assertEqual((board.screen, board.resets), ("status", 1))
        self.assertEqual(sleeps.count(30), 1)
        self.assertEqual(
            [step for step in board.steps if step.startswith(("shot ", "scan "))],
            [
                "shot pin-enter",
                "shot pin-locked",
                f"scan {MOD.GARBAGE_QR}",
                "shot pin-manage",
            ],
        )

    def test_a_fourth_wrong_pin_without_its_lockout_fails_and_is_cleaned_up(self):
        board = FakePinBoard(cooldown_s=0)
        with self.assertRaisesRegex(
            MOD.CaseFailed, r"expected \(attempts, cooldown\) \(4, 30\), got \(4, 0\)"
        ):
            self.run_pin(board)
        self.assertIsNone(board.pin)
        self.assertEqual(board.resets, 2)

    def test_a_failure_with_the_pin_set_removes_it(self):
        for options, pattern in (
            ({"drop": "new on-chain address"}, "new on-chain address"),
            ({"gated": False}, "pin wrong"),
            ({"drop": "camera thread"}, "camera thread exiting"),
            ({"drop": "pin stored"}, "pin stored"),
        ):
            with self.subTest(pattern=pattern):
                board = FakePinBoard(**options)
                with self.assertRaisesRegex(MOD.CaseFailed, pattern):
                    self.run_pin(board)
                self.assertIsNone(board.pin)
                self.assertEqual(board.resets, 2)

    def test_a_failed_cleanup_is_reported_and_keeps_the_first_error(self):
        board = FakePinBoard(drop="pin verified")
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            with self.assertRaisesRegex(MOD.CaseFailed, "no line holding 'pin verified'"):
                MOD.run_pin(MOD.BoardSession(board), sleep=lambda _s: None)
        self.assertIn("pin cleanup failed, the board may still hold the PIN 123456", err.getvalue())

    def test_a_failure_before_the_pin_is_set_removes_nothing(self):
        board = FakePinBoard(dead=(MOD.MENU_PIN,))
        with self.assertRaisesRegex(MOD.CaseFailed, "pin stored"):
            self.run_pin(board)
        self.assertEqual(board.resets, 2)
        self.assertNotIn(f"tap {MOD.REMOVE_PIN[0]} {MOD.REMOVE_PIN[1]}", board.steps)

    def test_a_board_not_unset_is_refused_before_any_tap(self):
        for board, state in (
            (FakePinBoard(pin="000000"), "set"),
            (FakePinBoard(state="damaged"), "damaged"),
        ):
            with self.subTest(state=state):
                with self.assertRaisesRegex(MOD.CaseFailed, f"the PIN is {state}, not unset"):
                    self.run_pin(board)
                self.assertEqual(board.steps, ["reset"])

    def test_pin_lines_are_parsed(self):
        prefix = "I (1) tender_fw_esp32p4::pin: "
        self.assertEqual(MOD.parse_pin_state_line(prefix + "owner PIN: unset\r"), "unset")
        self.assertEqual(MOD.parse_pin_stored_line(prefix + "pin stored (412 ms)\r"), 412)
        self.assertEqual(MOD.parse_pin_verified_line(prefix + "pin verified (398 ms)"), 398)
        self.assertEqual(
            MOD.parse_pin_wrong_line(prefix + "pin wrong: attempts=4, cooldown=30s (399 ms)"),
            (4, 30, 399),
        )
        MOD.parse_pin_removed_line(prefix + "pin removed\r")
        for parse, pattern in (
            (MOD.parse_pin_state_line, "no PIN state"),
            (MOD.parse_pin_stored_line, "no stored PIN"),
            (MOD.parse_pin_verified_line, "no verified PIN"),
            (MOD.parse_pin_wrong_line, "no wrong PIN"),
            (MOD.parse_pin_removed_line, "no removed PIN"),
        ):
            with self.subTest(pattern=pattern):
                with self.assertRaisesRegex(MOD.ProtocolError, pattern):
                    parse(prefix + "owner PIN: writing NVS key")

    def test_parse_args_takes_pin(self):
        self.assertEqual(MOD.parse_args(["pin", "--env-file", "e"]).command, "pin")

    def test_bump_lines_and_rate_points_and_args(self):
        prefix = "I (500) tender_fw_runtime::node: "
        self.assertEqual(
            MOD.parse_bump_outcome_line(prefix + f"onchain-bumped txid={TXID} fee_msat=350000\r"),
            MOD.Bumped(350_000, TXID),
        )
        self.assertEqual(
            MOD.parse_bump_outcome_line(prefix + f"onchain-bumped txid={TXID} fee_msat=unknown"),
            MOD.Bumped(None, TXID),
        )
        self.assertEqual(
            MOD.parse_bump_outcome_line(prefix + f"onchain-bump-confirmed txid={TXID}"),
            MOD.BumpConfirmed(TXID),
        )
        self.assertEqual(
            MOD.parse_bump_outcome_line(
                prefix + "bump refused: RateTooLow (FeeRateBelowMinimum) retryable=true"
            ),
            MOD.BumpRefused(True, "RateTooLow"),
        )
        self.assertEqual(
            MOD.parse_bump_outcome_line(
                prefix + "bump refused: SpliceFailed reason=FeeRateTooLow retryable=true"
            ),
            MOD.BumpRefused(True, "SpliceFailed"),
        )
        self.assertIsNone(MOD.parse_bump_outcome_line(prefix + "onchain bump negotiating"))
        self.assertEqual(
            MOD.rate_points("0.5"),
            [MOD.RATE_KEYS["0"], MOD.RATE_KEYS["."], MOD.RATE_KEYS["5"]],
        )
        self.assertEqual(MOD.parse_args(["onchain-rbf", "--env-file", "e"]).command, "onchain-rbf")

    def test_bump_outcome_polls_single_needle_for_refusal_and_bumped(self):
        class StubBoard:
            def __init__(self, lines):
                self.lines = lines
                self.needles = []

            def find(self, _timeout, cursor, needle):
                self.needles.append(needle)
                for index in range(cursor, len(self.lines)):
                    if needle in self.lines[index]:
                        return self.lines[index], index + 1
                return None

        refused_board = StubBoard(
            [
                "bump-onchain rate=2.5 sat/vB",
                "bump refused: RateTooLow (FeeRateBelowMinimum) retryable=true",
            ]
        )
        self.assertEqual(MOD._bump_outcome(refused_board, 0), MOD.BumpRefused(True, "RateTooLow"))
        self.assertEqual(set(refused_board.needles), {"bump"})

        bumped_board = StubBoard(
            [
                "bump-onchain rate=2.5 sat/vB",
                "onchain bump negotiating",
                f"onchain-bumped txid={TXID} fee_msat=350000",
            ]
        )
        self.assertEqual(MOD._bump_outcome(bumped_board, 0), MOD.Bumped(350_000, TXID))
        self.assertEqual(set(bumped_board.needles), {"bump"})


class TestRunSuite(unittest.TestCase):
    STAGES = (
        "run_smoke",
        "run_send",
        "run_onchain_send",
        "run_onchain_rbf",
        "run_activity",
        "run_pin",
        "run_force_close",
    )

    def run_suite(self, failing=None):
        ran = []

        def stage(name):
            def run(*_args, **_options):
                ran.append(name)
                if name == failing:
                    raise MOD.BalanceError("short")

            return run

        with mock.patch.multiple(MOD, **{name: stage(name) for name in self.STAGES}):
            MOD.run_suite(None, None)
        return ran

    def test_the_stages_run_in_order(self):
        self.assertEqual(self.run_suite(), list(self.STAGES))

    def test_a_failed_stage_is_named_and_ends_the_run(self):
        with self.assertRaisesRegex(MOD.BalanceError, "suite stage send: short"):
            self.run_suite(failing="run_send")

    def test_parse_args_takes_activity_suite_and_shots_dir(self):
        for command in ("activity", "suite"):
            args = MOD.parse_args([command, "--env-file", "e", "--shots-dir", "out"])
            self.assertEqual((args.command, args.shots), (command, "out"))


class FakeOnboardingBoard:
    """A blank board through a shop till's first boot: each screen's taps, the lines it logs, and
    a shot of each screen that differs from every other."""

    def __init__(
        self, shots, seed=False, pin="unset", drop=None, dead=(), join_fails=False, starting=2,
        keeps_backup=False,
    ):
        self.shots = shots
        self.seed = seed
        self.pin_state = pin
        self.drop = drop
        self.dead = dead
        self.join_fails = join_fails
        # Shots the starting screen withholds before onboarding's.
        self.starting = starting
        self.keeps_backup = keeps_backup
        self.withheld = 0
        self.screen = "welcome"
        self.pin = None
        self.first = None
        self.typed = ""
        self.owed = True
        self.scanned = None
        self.lines = []
        self.steps = []
        self.sent = 0

    def log(self, line):
        if self.drop is None or not line.startswith(self.drop):
            self.lines.append(line)

    def boot(self):
        self.log("rst:0x1 (POWERON)")
        self.log(f"owner PIN: {self.pin_state if self.pin is None else 'set'}")
        if self.screen == "joining":
            self.log("seed: none in NVS, opening seed setup")
            self.log("joining the stored network")
            self.withheld = self.starting
            self.screen = "currency"
            if self.join_fails:
                self.log("timed out; credentials that never joined, so opening setup")
                self.screen = "networks"
        elif self.screen == "till":
            self.screen = "status"
            self.log(
                f"node {'03' + 'ab' * 32}: running true, lsp_connected true, graph, "
                "spendable 0 msat pending 0 msat held 0 sat uncounted false, "
                "balance synced at Some(1)"
            )
        elif not self.seed:
            self.log("seed: none in NVS, opening seed setup")

    def step(self, line):
        self.steps.append(line)
        at = self.sent = len(self.lines)
        if line.startswith("shot "):
            if self.withheld:
                self.withheld -= 1
                return MOD.Report(False, at, "withheld")
            screen = self.screen
            if screen in ("menu", "more"):
                screen += "-owed" if self.owed else ""
            pathlib.Path(line.removeprefix("shot ")).write_text(screen)
        return MOD.Report(True, at, "")

    def done(self, line):
        report = self.step(line)
        if line == "reset":
            self.boot()
        return report

    def scan_secret(self, text):
        self.steps.append("scan")
        at = self.sent = len(self.lines)
        if self.screen == "camera":
            self.scanned, self.screen = text, "password"
        return at

    def tap(self, point):
        self.steps.append(f"tap {point[0]} {point[1]}")
        at = self.sent = len(self.lines)
        if (self.screen, point) in self.dead:
            return at
        digits = {MOD.key(digit): digit for digit in "0123456789"}
        if self.screen in ("new", "repeat", "unlock") and point in digits:
            self.typed += digits[point]
            if len(self.typed) == 6:
                self.entered()
            return at
        move = {
            ("welcome", MOD.SHOP_TILL): "networks",
            ("networks", MOD.SCAN_QR): "camera",
            ("currency", MOD.CURRENCY_USD): "pin-prompt",
            ("pin-prompt", MOD.SET_PIN): "new",
            ("wallet", MOD.CREATE_WALLET): "ready",
            ("status", MOD.MENU): "menu",
            ("menu", MOD.MENU_MORE): "more",
            ("menu", MOD.BACK): "status",
            ("more", MOD.BACK): "menu",
        }
        before = self.screen
        if before == "more" and point == MOD.BACK_UP_SEED and self.owed:
            self.screen = "unlock"
        elif before == "words" and point == MOD.WRITTEN_DOWN:
            self.owed, self.screen = self.keeps_backup, "more"
            self.log("storing the seed's backup as acknowledged")
        else:
            self.screen = move.get((before, point), before)
        if before == "networks" and self.screen == "camera":
            return at
        if before == "welcome" and self.screen == "networks":
            self.log("scan found 3 access points, kept 3")
        elif before == "password" and point == MOD.RIGHT:
            self.log("storing the credentials entered, then restarting")
            self.screen = "joining"
            self.boot()
        elif before == "wallet" and self.screen == "ready":
            self.log("storing a new seed of 12 words, backup shown")
        elif before == "ready" and point == MOD.BACK_UP_LATER:
            self.log("seed backup put off; restarting")
            self.screen = "till"
            self.boot()
        return at

    def entered(self):
        typed, self.typed = self.typed, ""
        if self.screen == "new":
            self.first, self.screen = typed, "repeat"
        elif self.screen == "repeat" and typed == self.first:
            self.pin, self.screen = typed, "wallet"
            self.log("pin stored (401 ms)")
        elif self.screen == "unlock" and typed == self.pin:
            self.screen = "words"
            self.log("pin verified (402 ms)")

    def shot(self, name):
        report = self.step(f"shot {pathlib.Path(self.shots) / name}.png")
        if not report.ok:
            raise MOD.CaseFailed(report.rest)
        return MOD.Codes((), "")

    def find(self, _seconds, since, needle):
        for index in range(self.sent if since == "-" else since, len(self.lines)):
            if needle in self.lines[index]:
                return self.lines[index], index + 1
        return None

    def wait(self, seconds, since, needle):
        found = self.find(seconds, since, needle)
        if found is None:
            raise MOD.CaseFailed(f"no line holding {needle!r}")
        return found[0]


class TestRunOnboarding(unittest.TestCase):
    QR = "WIFI:S:regtest;T:WPA;P:hunter2hunter2;;"

    def run_onboarding(self, wifi_qr=QR, **options):
        out = io.StringIO()
        with tempfile.TemporaryDirectory() as shots:
            board = FakeOnboardingBoard(shots, **options)
            with contextlib.redirect_stdout(out):
                MOD.run_onboarding(MOD.BoardSession(board), wifi_qr, sleep=lambda _s: None)
        return board, out.getvalue()

    def test_the_whole_run_passes(self):
        board, out = self.run_onboarding()
        self.assertTrue(out.startswith(f"PASS onboarding: node={'03' + 'ab' * 32} "), out)
        self.assertEqual(board.scanned, self.QR)
        self.assertEqual((board.screen, board.pin, board.owed), ("status", MOD.TEST_PIN, False))
        self.assertEqual(board.steps.count("reset"), 1)
        names = [
            pathlib.Path(step.removeprefix("shot ")).stem
            for step in board.steps
            if step.startswith("shot ")
        ]
        self.assertEqual(
            list(dict.fromkeys(names)),
            [
                "onboarding-welcome",
                "onboarding-currency",
                "onboarding-pin-prompt",
                "onboarding-wallet",
                "onboarding-wallet-ready",
                "onboarding-menu",
                "onboarding-more",
                "onboarding-seed-words",
                "onboarding-more-backed-up",
                "onboarding-more-retapped",
                "onboarding-menu-backed-up",
            ],
        )

    def test_a_board_not_blank_is_refused_before_any_tap(self):
        for options, pattern in (
            ({"seed": True}, "seed: none in NVS"),
            ({"pin": "set"}, "the PIN is set, not unset"),
        ):
            with self.subTest(pattern=pattern):
                board = FakeOnboardingBoard("unused", **options)
                with self.assertRaisesRegex(MOD.CaseFailed, pattern):
                    MOD.run_onboarding(MOD.BoardSession(board), self.QR, sleep=lambda _s: None)
                self.assertEqual(board.steps, ["reset"])

    def test_each_broken_step_fails(self):
        for options, pattern in (
            ({"dead": (("welcome", MOD.SHOP_TILL),)}, "scan found"),
            ({"dead": (("password", MOD.RIGHT),)}, "storing the credentials entered"),
            ({"drop": "joining the stored"}, "joining the stored network"),
            ({"starting": MOD.JOIN_S}, "still fails after 60 tries: withheld"),
            ({"join_fails": True}, "did not join"),
            ({"dead": (("currency", MOD.CURRENCY_USD),)}, "`USD` left the currency screen"),
            ({"drop": "pin stored"}, "pin stored"),
            ({"drop": "storing a new seed"}, "storing a new seed"),
            ({"drop": "seed backup put off"}, "seed backup put off"),
            ({"drop": "pin verified"}, "pin verified"),
            ({"drop": "storing the seed's backup"}, "backup as acknowledged"),
            ({"keeps_backup": True}, "More is unchanged"),
        ):
            with self.subTest(pattern=pattern):
                with self.assertRaisesRegex(MOD.CaseFailed, pattern):
                    self.run_onboarding(**options)

    def test_an_unusable_wifi_code_is_refused_unquoted_before_the_board_is_touched(self):
        for wifi_qr, pattern in (
            (None, "not set"),
            ("hunter2", "does not start with WIFI:"),
            ("WIFI:S:a b;P:hunter2;;", "space or a non-ASCII"),
            ("WIFI:S:caf\u00e9;P:hunter2;;", "space or a non-ASCII"),
            ("WIFI:P:hunter2" + "a" * MOD.SCAN_TEXT_MAX, "over 2048 bytes"),
        ):
            with self.subTest(pattern=pattern):
                board = FakeOnboardingBoard("unused")
                with self.assertRaisesRegex(MOD.EnvError, pattern) as raised:
                    MOD.run_onboarding(MOD.BoardSession(board), wifi_qr)
                self.assertNotIn("hunter2", str(raised.exception))
                self.assertEqual(board.steps, [])

    def test_the_wifi_code_is_read_from_the_env_file_and_kept_out_of_repr(self):
        env = MOD.parse_env_text(valid_env_text(REGTEST_WIFI_QR=f"'{self.QR}'"))
        self.assertEqual(env.wifi_qr, self.QR)
        self.assertNotIn("hunter2", repr(env))
        self.assertIsNone(MOD.parse_env_text(valid_env_text()).wifi_qr)

    def test_a_secret_scan_keeps_its_text_out_of_every_error(self):
        for answer, error in (
            ("failed scan at=1 ms=2: withheld\n", MOD.CaseFailed),
            ("garbage\n", MOD.Stop),
        ):
            with self.subTest(answer=answer):
                board = MOD.Board.__new__(MOD.Board)
                board.process = mock.Mock()
                board.process.stdout.readline.return_value = answer
                with self.assertRaisesRegex(error, "<redacted>") as raised:
                    board.scan_secret(self.QR)
                self.assertNotIn("hunter2", str(raised.exception))
                board.process.stdin.write.assert_called_once_with(f"scan {self.QR}\n")
        board.process.stdin.write.side_effect = OSError("broken pipe")
        with self.assertRaisesRegex(MOD.Stop, "<redacted>.*broken pipe") as raised:
            board.scan_secret(self.QR)
        self.assertNotIn("hunter2", str(raised.exception))

    def test_parse_args_takes_onboarding_and_its_remote_command(self):
        args = MOD.parse_args(["onboarding", "--env-file", "e", "--port", "p", "--log", "l"])
        self.assertEqual(args.command, "onboarding")
        self.assertEqual(args.remote, ["just", "remote", "p", "l"])
        args = MOD.parse_args(["onboarding", "--env-file", "e", "--", "host", "x"])
        self.assertEqual(args.remote, ["host", "x"])


class TestSweepStage(unittest.TestCase):
    def test_sweep_log_parsers_and_args(self):
        prefix = "I (1000) tender: "
        self.assertEqual(
            MOD.parse_sweep_resolve_refused_line(
                prefix + "auto-sweep: resolve refused (InvoiceWrongNetwork)"
            ),
            "InvoiceWrongNetwork",
        )
        self.assertEqual(
            MOD.parse_sweep_handed_over_line(prefix + "auto-sweep: handed over (25000000 msat)"),
            25_000_000,
        )
        self.assertEqual(
            MOD.parse_sweep_succeeded_line(prefix + "auto-sweep: succeeded (25000000 msat)"),
            25_000_000,
        )
        self.assertEqual(MOD.parse_args(["sweep", "--env-file", "e"]).command, "sweep")

    def test_loopback_lnurl_server_routes_and_validation(self):
        import json as _json
        import urllib.error
        import urllib.request

        minted = []

        def fake_invoice(sats):
            inv = MOD.Invoice(make_bolt11("bcrt", f"{sats * 10}n"), f"{len(minted):064x}")
            minted.append((sats, inv.payment_hash))
            return inv

        with MOD.LoopbackLnurlServer(fake_invoice, clamped_max_msat=25_000_000) as srv:
            base = f"http://127.0.0.1:{srv.port}"
            self.assertEqual(srv.address("till"), f"till@127.0.0.1:{srv.port}")

            with urllib.request.urlopen(f"{base}/.well-known/lnurlp/clamped") as resp:
                data = _json.loads(resp.read())
            self.assertEqual(data["tag"], "payRequest")
            self.assertEqual(data["maxSendable"], 25_000_000)
            self.assertEqual(data["callback"], f"{base}/callback/clamped")

            with urllib.request.urlopen(f"{base}/callback/clamped?amount=25000000") as resp:
                cb = _json.loads(resp.read())
            self.assertTrue(cb["pr"].startswith("lnbcrt"))
            self.assertEqual(len(srv.issued("clamped")), 1)
            self.assertEqual(srv.issued("clamped")[0][1], 25_000_000)

            with urllib.request.urlopen(f"{base}/callback/wrongnet?amount=1000000") as resp:
                wn = _json.loads(resp.read())
            self.assertTrue(wn["pr"].startswith("lnbc"))

            with self.assertRaises(urllib.error.HTTPError) as over:
                urllib.request.urlopen(f"{base}/callback/clamped?amount=26000000")
            self.assertEqual(over.exception.code, 400)

            with self.assertRaises(urllib.error.HTTPError) as sub_sat:
                urllib.request.urlopen(f"{base}/callback/till?amount=1500")
            self.assertEqual(sub_sat.exception.code, 400)

    def test_receive_on_till_returns_offset_before_payment_and_sweep(self):
        bolt11 = make_bolt11("bcrt", "200000n")
        payment_hash = MOD.decode_bolt11(bolt11).payment_hash

        class FakeBoard:
            def __init__(self):
                self.lines = []
                self.taps = []

            def tap(self, point):
                self.taps.append(point)
                offset = len(self.lines)
                if point == MOD.RIGHT:
                    self.lines.append(f"invoice {payment_hash} recorded: 20000000 msat")
                    self.lines.append(f"invoice created: {bolt11}")
                elif point == MOD.BACK:
                    self.lines.append("returned to status")
                return offset

            def wait(self, _seconds, since, needle):
                for line in self.lines[since:]:
                    if needle in line:
                        return line
                raise MOD.CaseFailed(f"missing {needle!r} after offset {since}")

            def shot(self, _name):
                return MOD.Codes((), "")

        board = FakeBoard()

        class FakeClients:
            def payer_bolt11_send(self, _invoice):
                board.lines.append(f"PaymentReceived {payment_hash}")
                board.lines.append(f"invoice {payment_hash} paid: 20000000 msat")
                board.lines.append("auto-sweep: succeeded (19950000 msat)")
                return "pid-1"

            def payer_payment_status(self, _pid):
                return "SUCCEEDED"

        session = type("Session", (), {"board": board})()
        since = MOD._receive_on_till(
            session, FakeClients(), 20_000, "test-sweep", sleep=lambda _: None
        )
        line = board.wait(MOD.PAYMENT_S, since, "auto-sweep: succeeded")
        self.assertEqual(MOD.parse_sweep_succeeded_line(line), 19_950_000)

    def test_switch_mode_unlocks_pin_when_requested(self):
        class PinBoard:
            def __init__(self):
                self.taps = []
                self.lines = []

            def tap(self, point):
                self.taps.append(point)
                offset = len(self.lines)
                if point == MOD.key(MOD.TEST_PIN[-1]):
                    self.lines.append("pin verified (12 ms)")
                return offset

            def wait(self, _seconds, since, needle):
                for line in self.lines[since:]:
                    if needle in line:
                        return line
                raise MOD.CaseFailed(f"missing {needle!r}")

        board = PinBoard()
        MOD._switch_mode(board, MOD.MODE_PERSONAL, pin_code=MOD.TEST_PIN, sleep=lambda _: None)
        pin_taps = [MOD.key(digit) for digit in MOD.TEST_PIN]
        first_pin_idx = board.taps.index(pin_taps[0])
        self.assertEqual(board.taps[first_pin_idx : first_pin_idx + len(pin_taps)], pin_taps)
        self.assertLessEqual(first_pin_idx + len(pin_taps), board.taps.index(MOD.MODE_PERSONAL))


def decode_lnurl_for_test(encoded):
    hrp, sep, data = encoded.rpartition("1")
    assert sep and hrp == "lnurl"
    words = [MOD.CHARSET.index(ch) for ch in data]
    assert MOD.polymod(MOD.hrp_expand(hrp) + words) == MOD.BECH32_CONST
    return MOD.convert_bits(words[:-6], 5, 8, pad=False).decode("ascii")


def replay_keyboard_points(points):
    """Replays tap points against the exact `crates/ui/src/keyboard.rs` key geometry."""
    layer = "lower"
    out = []
    shift_next = {"lower": "upper", "upper": "lower", "digits": "symbols", "symbols": "digits"}
    layer_next = {"lower": "digits", "upper": "digits", "digits": "lower", "symbols": "lower"}
    by_layer = {}
    for name, (r0, r1, r2) in MOD._KB_LAYERS.items():
        keys = {}
        for row_idx, (from_half, chars) in enumerate(((0, r0), (1, r1), (3, r2))):
            for idx, ch in enumerate(chars):
                keys[MOD._kb_center(row_idx, from_half + 2 * idx, 2)] = ch
        by_layer[name] = keys
    for point in points:
        if point == MOD._KB_SHIFT:
            layer = shift_next[layer]
        elif point == MOD._KB_LAYER:
            layer = layer_next[layer]
        elif point == MOD._KB_SPACE:
            out.append(" ")
        else:
            out.append(by_layer[layer][point])
    return "".join(out)


class FakeLnurlSendBoard:
    """Drives real HTTP requests against `LoopbackLnurlServer` to exercise `run_lnurl_send`."""

    def __init__(
        self,
        spendable_msat=20_000_000,
        pin_state="unset",
        force_unclamped=False,
        fail_bolt11_prepare=False,
    ):
        self.spendable_msat = spendable_msat
        self.pin_state = pin_state
        self.force_unclamped = force_unclamped
        self.fail_bolt11_prepare = fail_bolt11_prepare
        self.pin = None
        self.first_pin = None
        self.mode = "personal"
        self.screen = "status"
        self.typed_pin = ""
        self.typed_amount = ""
        self.typed_points = []
        self.invoices = {}
        self.parsed_lnurl = None
        self.parsed_bolt11 = None
        self.prepared_amount = None
        self.prepared_route_amount = None
        self.slow_thread = None
        self.slow_ticket = None
        self.ticket = 0
        self.resets = 0
        self.lines = []
        self.steps = []
        self.sent = 0
        self.shots = "out"
        self._lock = MOD.threading.Lock()

    def _log(self, line):
        with self._lock:
            self.lines.append(line)

    def _next_ticket(self):
        self.ticket += 1
        return self.ticket

    def _status(self):
        self._log(
            f"node {'03' + 'ab' * 32}: running true, lsp_connected true, graph, "
            f"spendable {self.spendable_msat} msat pending 0 msat held 0 sat uncounted false, "
            "balance synced at Some(1)"
        )

    def _lnurl_busy(self):
        return self.slow_thread is not None and self.slow_thread.is_alive()

    def _resolve_url(self, raw):
        if raw.startswith("lnurl1"):
            return decode_lnurl_for_test(raw)
        if "@" in raw:
            user, host = raw.split("@", 1)
            return f"http://{host}/.well-known/lnurlp/{user}"
        return None

    def _handle_lnurl_parse(self, raw):
        import json as _json
        import urllib.request

        if self._lnurl_busy():
            self.screen = "camera-failed"
            self._log("send parse refused: LnurlBusy")
            return
        url = self._resolve_url(raw)
        if url.endswith("/slow"):
            ticket = self._next_ticket()
            self.slow_ticket = ticket
            self.screen = "parsing"

            def worker():
                with urllib.request.urlopen(url) as resp:
                    resp.read()
                self._log(f"send lnurl resolve for superseded ticket {ticket} discarded")

            self.slow_thread = MOD.threading.Thread(target=worker, daemon=True)
            self.slow_thread.start()
            return
        with urllib.request.urlopen(url) as resp:
            params = _json.loads(resp.read())
        min_msat = params["minSendable"]
        max_msat = params["maxSendable"]
        self.parsed_lnurl = (params["callback"], min_msat, max_msat)
        self.parsed_bolt11 = None
        self.typed_amount = ""
        self._log(f"send parse ok: lnurl min={min_msat} max={max_msat} msat")
        if min_msat == max_msat:
            self._prepare_lnurl(min_msat, False)
        else:
            self.screen = "send-amount"

    def _prepare_lnurl(self, amount_msat, clamped):
        import json as _json
        import urllib.request

        callback, _min_msat, _max_msat = self.parsed_lnurl
        with urllib.request.urlopen(f"{callback}?amount={amount_msat}") as resp:
            _json.loads(resp.read())
        ticket = self._next_ticket()
        max_fee = MOD.default_max_fee_msat(amount_msat)
        reported_clamped = False if self.force_unclamped else clamped
        self.prepared_amount = amount_msat
        self.screen = "confirm"
        self._log(
            f"send lnurl prepare ok: amount={amount_msat} msat max_fee={max_fee} msat "
            f"clamped={'true' if reported_clamped else 'false'}"
        )
        self._log(f"Est. fee 0 sat for ticket {ticket}")

    def done(self, line):
        self.steps.append(line)
        with self._lock:
            at = self.sent = len(self.lines)
        if line == "reset":
            self.resets += 1
            self.screen = "status"
            self.typed_pin = ""
            self.typed_amount = ""
            self.typed_points = []
            self._log("rst:0x1 (POWERON)")
            state = self.pin_state if self.pin is None else "set"
            self._log(f"owner PIN: {state}")
            self._status()
        elif line.startswith("scan "):
            raw = line.removeprefix("scan ")
            if raw in self.invoices:
                self.parsed_bolt11 = raw
                self.parsed_lnurl = None
                self.typed_amount = ""
                self.screen = "send-amount"
                self._log("send parse ok: amount=none msat")
            else:
                self._handle_lnurl_parse(raw)
        return MOD.Report(True, at, "")

    def _handle_pin_digit(self, digit):
        self.typed_pin += digit
        if len(self.typed_pin) < 6:
            return
        typed, self.typed_pin = self.typed_pin, ""
        if self.screen == "pin-new":
            self.first_pin = typed
            self.screen = "pin-repeat"
        elif self.screen == "pin-repeat" and typed == self.first_pin:
            self.pin = typed
            self.screen = "pin-done"
            self._log("pin stored (12 ms)")
        elif typed == self.pin:
            self._log("pin verified (11 ms)")
            if self.screen == "pin-send":
                self.screen = "camera"
            elif self.screen == "pin-mode":
                self.screen = "mode"
            elif self.screen == "pin-manage":
                self.screen = "manage"

    def tap(self, point):
        self.steps.append(f"tap {point[0]} {point[1]}")
        with self._lock:
            at = self.sent = len(self.lines)
        digits = {MOD.key(digit): digit for digit in "0123456789"}
        if self.screen in ("pin-new", "pin-repeat", "pin-send", "pin-mode", "pin-manage") and point in digits:
            self._handle_pin_digit(digits[point])
            return at
        if self.screen == "type-address":
            if point == MOD.RIGHT:
                text = replay_keyboard_points(self.typed_points)
                self.typed_points = []
                self._handle_lnurl_parse(text)
            elif point == MOD.LEFT:
                self.typed_points = []
                self.screen = "camera"
            else:
                self.typed_points.append(point)
            return at
        if self.screen == "send-amount":
            if point in digits:
                self.typed_amount += digits[point]
            elif point == MOD.LEFT:
                self.screen = "status"
            elif point == MOD.RIGHT and self.parsed_lnurl is not None:
                self._prepare_lnurl(int(self.typed_amount) * 1000, False)
            elif point == MOD.SEND_ALL and self.parsed_lnurl is not None:
                _cb, min_msat, max_msat = self.parsed_lnurl
                avail = (self.spendable_msat - 50_000) * 100 // 101
                whole = avail - avail % 1000
                if whole < min_msat:
                    ticket = self._next_ticket()
                    self._log(f"send lnurl prepare refused (BelowMinimum) for ticket {ticket}")
                else:
                    clamped = whole > max_msat
                    self._prepare_lnurl(min(whole, max_msat), clamped)
            elif point == MOD.SEND_ALL and self.parsed_bolt11 is not None:
                ticket = self._next_ticket()
                if self.fail_bolt11_prepare:
                    self._log(f"bolt11 send-all refused: NoChannel for ticket {ticket}")
                    return at
                avail = (self.spendable_msat - 50_000) * 100 // 101
                amount = avail - avail % 1000
                max_fee = MOD.default_max_fee_msat(amount)
                self.prepared_amount = amount
                self.screen = "confirm"
                self._log(f"bolt11 send-all ok: amount={amount} msat max_fee={max_fee} msat for ticket {ticket}")
                self._log(f"Est. fee 0 sat for ticket {ticket}")
            return at
        if self.screen == "confirm" and point == MOD.RIGHT:
            amount = self.prepared_amount
            max_fee = MOD.default_max_fee_msat(amount)
            self._log(f"send attempt: amount={amount} msat max_fee={max_fee} msat")
            self.spendable_msat -= amount
            self._log(f"send succeeded: amount={amount} msat fee=0 msat")
            self._status()
            self.screen = "sent"
            return at
        if self.screen == "remove-pin" and point == MOD.RIGHT:
            self.pin = None
            self.screen = "pin-done"
            self._log("pin removed")
            return at
        transitions = {
            ("status", MOD.SEND): "camera",
            ("status", MOD.MENU): "menu",
            ("camera", MOD.RIGHT): "type-address",
            ("camera", MOD.LEFT): "status",
            ("camera-failed", MOD.RIGHT): "camera",
            ("camera-failed", MOD.LEFT): "status",
            ("parsing", MOD.BACK): "status",
            ("sent", MOD.BACK): "status",
            ("menu", MOD.MENU_MORE): "more",
            ("menu", MOD.MENU_PIN): "pin-manage" if self.pin else "pin-new",
            ("menu", MOD.SEND_MERCHANT): "pin-send" if self.pin else "camera",
            ("menu", MOD.BACK): "status",
            ("more", MOD.MORE_MODE): "pin-mode" if self.pin else "mode",
            ("more", MOD.BACK): "menu",
            ("mode", MOD.MODE_SHOP_TILL): "more",
            ("mode", MOD.MODE_PERSONAL): "more",
            ("pin-done", MOD.BACK): "menu",
            ("manage", MOD.REMOVE_PIN): "remove-pin",
        }
        if self.screen == "mode" and point == MOD.MODE_SHOP_TILL:
            self.mode = "merchant"
        elif self.screen == "mode" and point == MOD.MODE_PERSONAL:
            self.mode = "personal"
        self.screen = transitions.get((self.screen, point), self.screen)
        return at

    def shot(self, name):
        self.steps.append(f"shot {name}")
        return MOD.Codes((), "")

    def find(self, _seconds, since, needle):
        deadline = MOD.time.monotonic() + 2.0
        while True:
            with self._lock:
                start = self.sent if since == "-" else since
                for index in range(start, len(self.lines)):
                    if needle in self.lines[index]:
                        return self.lines[index], index + 1
            if self._lnurl_busy() and MOD.time.monotonic() < deadline:
                MOD.time.sleep(0.01)
                continue
            return None

    def wait(self, seconds, since, needle):
        found = self.find(seconds, since, needle)
        if found is None:
            raise MOD.CaseFailed(f"no line holding {needle!r}")
        return found[0]


class FakeLnurlSendClients:
    def __init__(self, board):
        self.board = board
        self.made = {}

    def lsp_invoice(self, sats):
        idx = len(self.made)
        payment_hash = f"{idx:064x}"
        invoice = MOD.Invoice(f"lnbcrt{idx}x", payment_hash)
        if sats is None:
            self.board.invoices[invoice.bolt11] = None
            self.made[payment_hash] = None
        else:
            self.made[payment_hash] = sats * 1000
        return invoice

    def lsp_payment(self, payment_hash):
        amount = self.made[payment_hash]
        if amount is None:
            amount = self.board.prepared_amount
        return "SUCCEEDED", amount


class TestLnurlSendStage(unittest.TestCase):
    def test_encode_lnurl_round_trip_and_errors(self):
        url = "http://127.0.0.1:41234/.well-known/lnurlp/fixed"
        encoded = MOD.encode_lnurl(url)
        self.assertTrue(encoded.startswith("lnurl1"))
        self.assertEqual(decode_lnurl_for_test(encoded), url)
        with self.assertRaisesRegex(MOD.ProtocolError, "empty"):
            MOD.encode_lnurl("")
        with self.assertRaisesRegex(MOD.ProtocolError, "ASCII"):
            MOD.encode_lnurl("https://caf\u00e9.example")

    def test_keyboard_points_replays_all_printable_ascii(self):
        all_printable = "".join(chr(code) for code in range(0x20, 0x7F))
        self.assertEqual(replay_keyboard_points(MOD.keyboard_points(all_printable)), all_printable)
        address = "Till_01@127.0.0.1:41234"
        self.assertEqual(replay_keyboard_points(MOD.keyboard_points(address)), address)
        with self.assertRaisesRegex(MOD.ProtocolError, "cannot be typed"):
            MOD.keyboard_points("a\nb")

    def test_lnurl_and_bolt11_send_all_log_parsers_and_args(self):
        prefix = "I (500) tender_fw_runtime::node: "
        self.assertEqual(
            MOD.parse_lnurl_parse_ok_line(prefix + "send parse ok: lnurl min=1000 max=2000000 msat"),
            (1_000, 2_000_000),
        )
        self.assertEqual(
            MOD.parse_lnurl_prepare_ok_line(
                prefix + "send lnurl prepare ok: amount=2000000 msat max_fee=70000 msat clamped=true"
            ),
            (2_000_000, 70_000, True),
        )
        self.assertEqual(
            MOD.parse_lnurl_prepare_refused_line(
                prefix + "send lnurl prepare refused (BelowMinimum) for ticket 7"
            ),
            "BelowMinimum",
        )
        self.assertEqual(
            MOD.parse_send_prepare_refused_line(
                prefix + "send prepare refused: Busy for ticket 8"
            ),
            "Busy",
        )
        self.assertEqual(
            MOD.parse_bolt11_send_all_ok_line(
                prefix + "bolt11 send-all ok: amount=5000000 msat max_fee=100000 msat for ticket 9"
            ),
            (5_000_000, 100_000),
        )
        self.assertEqual(
            MOD.parse_bolt11_send_all_refused_line(
                prefix + "bolt11 send-all refused: NoChannel for ticket 10"
            ),
            "NoChannel",
        )
        with self.assertRaisesRegex(MOD.ProtocolError, "no parsed lnurl"):
            MOD.parse_lnurl_parse_ok_line(prefix + "send parse ok: amount=5000 msat")
        self.assertEqual(MOD.parse_args(["lnurl-send", "--env-file", "e"]).command, "lnurl-send")

    def test_loopback_lnurl_server_fixed_highmin_and_slow_routes(self):
        import json as _json
        import urllib.error
        import urllib.request

        minted = []

        def fake_invoice(sats):
            inv = MOD.Invoice(make_bolt11("bcrt", f"{sats * 10}n"), f"{len(minted):064x}")
            minted.append(sats)
            return inv

        with MOD.LoopbackLnurlServer(
            fake_invoice, fixed_msat=1_000_000, highmin_msat=500_000_000, slow_delay_s=2.0
        ) as srv:
            base = f"http://127.0.0.1:{srv.port}"
            self.assertEqual(decode_lnurl_for_test(srv.lnurl("fixed")), f"{base}/.well-known/lnurlp/fixed")

            with urllib.request.urlopen(f"{base}/.well-known/lnurlp/fixed") as resp:
                fixed = _json.loads(resp.read())
            self.assertEqual((fixed["minSendable"], fixed["maxSendable"]), (1_000_000, 1_000_000))
            with urllib.request.urlopen(f"{base}/callback/fixed?amount=1000000") as resp:
                self.assertTrue(_json.loads(resp.read())["pr"].startswith("lnbcrt"))
            with self.assertRaises(urllib.error.HTTPError) as wrong_fixed:
                urllib.request.urlopen(f"{base}/callback/fixed?amount=2000000")
            self.assertEqual(wrong_fixed.exception.code, 400)

            with urllib.request.urlopen(f"{base}/.well-known/lnurlp/highmin") as resp:
                highmin = _json.loads(resp.read())
            self.assertEqual(highmin["minSendable"], 500_000_000)

            slow_result = []

            def fetch_slow():
                with urllib.request.urlopen(f"{base}/.well-known/lnurlp/slow") as resp:
                    slow_result.append(_json.loads(resp.read())["tag"])

            thread = MOD.threading.Thread(target=fetch_slow, daemon=True)
            thread.start()
            srv.wait_slow_started(2.0)
            srv.release_slow()
            thread.join(timeout=2.0)
            self.assertEqual(slow_result, ["payRequest"])

    def test_run_lnurl_send_full_flow_passes(self):
        board = FakeLnurlSendBoard(spendable_msat=20_000_000)
        clients = FakeLnurlSendClients(board)
        sleeps = []
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            MOD.run_lnurl_send(MOD.BoardSession(board), clients, sleep=sleeps.append)
        self.assertIn("PASS lnurl-send: exact=500000 msat fee=0 msat fixed=1000000 msat", out.getvalue())
        self.assertIn("clamped=2000000 msat fee=0 msat bolt11_all=", out.getvalue())
        self.assertIsNone(board.pin)
        self.assertEqual(board.mode, "personal")
        self.assertEqual(
            [step for step in board.steps if step.startswith("shot ")],
            [
                "shot lnurl-type-address",
                "shot lnurl-send-amount",
                "shot lnurl-confirm-exact",
                "shot lnurl-confirm-fixed",
                "shot lnurl-confirm-clamped",
                "shot lnurl-below-minimum",
                "shot lnurl-merchant-send-pin",
                "shot lnurl-confirm-bolt11-all",
            ],
        )

    def test_run_lnurl_send_preconditions_and_failures(self):
        with self.assertRaisesRegex(MOD.CaseFailed, "owner PIN unset"):
            MOD.run_lnurl_send(
                MOD.BoardSession(FakeLnurlSendBoard(pin_state="set")),
                FakeLnurlSendClients(FakeLnurlSendBoard()),
                sleep=lambda _: None,
            )
        with self.assertRaisesRegex(MOD.CaseFailed, "fund the board first"):
            MOD.run_lnurl_send(
                MOD.BoardSession(FakeLnurlSendBoard(spendable_msat=5_000_000)),
                FakeLnurlSendClients(FakeLnurlSendBoard()),
                sleep=lambda _: None,
            )
        unclamped_board = FakeLnurlSendBoard(force_unclamped=True)
        with self.assertRaisesRegex(MOD.CaseFailed, "expected LNURL prepare"):
            MOD.run_lnurl_send(
                MOD.BoardSession(unclamped_board),
                FakeLnurlSendClients(unclamped_board),
                sleep=lambda _: None,
            )
        cleanup_board = FakeLnurlSendBoard(fail_bolt11_prepare=True)
        with self.assertRaisesRegex(MOD.CaseFailed, "bolt11 send-all ok"):
            MOD.run_lnurl_send(
                MOD.BoardSession(cleanup_board),
                FakeLnurlSendClients(cleanup_board),
                sleep=lambda _: None,
            )
        self.assertIsNone(cleanup_board.pin)
        self.assertEqual(cleanup_board.resets, 2)


if __name__ == "__main__":
    unittest.main()
