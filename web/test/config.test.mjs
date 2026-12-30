// Spec 00, Config partition: the vectors of crates/config, and its bytes against the Rust encoder.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";

import {
  ConfigError, DecodeError, FIELD_NAMES, HEADER_LEN, LSP_ADDRESS_MAX, MAGIC, MAX_PAYLOAD, PARTITION_OFFSET,
  PARTITION_SIZE, URL_MAX, VERSION, crc32, decodeConfig, encodeConfig, fieldError, fingerprint16x4,
  parseEnvEndpoints, validateConfig,
} from "../lib/config.mjs";

const NODE = `02${"a".repeat(64)}`;
const GOOD = Object.freeze({
  network: "regtest", vss_url: "http://v", esplora_url: "http://e", rgs_url: "http://r",
  lsp_node_id: NODE, lsp_address: "l:1",
});
const urlOfLen = (len) => `http://${"h".repeat(len - "http://".length)}`;
const URL_FIELDS = ["vss_url", "esplora_url", "rgs_url"];

const ACCEPTED = {
  url: ["http://h", "https://h", "http://h:1", "http://h:65535", "http://h:0080", "https://h.example/api",
    "http://10.0.0.1:3000/a/b", "http://h/[x]", urlOfLen(URL_MAX)],
  lsp_node_id: [NODE, NODE.replace("02", "03"), NODE.toUpperCase()],
  lsp_address: ["h:1", "lsp.example:9735", "10.0.0.1:65535", "a_b-c.d:9735", "[::1]:9735", "[2001:db8::1]:9735",
    `${"h".repeat(LSP_ADDRESS_MAX - 2)}:1`, `${"a2".repeat(28)}.onion:9735`],
};

const REJECTED_URLS = [
  ["", "Empty"], [urlOfLen(URL_MAX + 1), "TooLong", { len: URL_MAX + 1, max: URL_MAX }],
  ["http://h h", "NotPrintable", { at: 8, byte: 0x20 }], ["http://h\x7f", "NotPrintable", { at: 8, byte: 0x7f }],
  ["http://é", "NotPrintable", { at: 7, byte: 0xc3 }], ["h.example", "Scheme"], ["ftp://h", "Scheme"],
  ["HTTP://h", "Scheme"], ["http://", "EmptyHost"], ["http:///path", "EmptyHost"], ["http://:80", "EmptyHost"],
  ["http://user:pass@h", "Userinfo"], ["http://h/a@b", "Userinfo"], ["http://h?q", "Query"],
  ["http://h/p#f", "Fragment"], ["http://[::1]", "IpLiteral"], ["http://[::1]:80", "IpLiteral"],
  ["http://[h]", "IpLiteral"], ["http://h:", "Port"], ["http://h:0", "Port"], ["http://h:65536", "Port"],
  ["http://h:+80", "Port"], ["http://h:8a", "Port"], ["http://h:1:2", "Port"],
];

const REJECTED_NODE_IDS = [
  ["", "Empty"], [NODE.slice(0, 65), "Length", { len: 65 }], [`${NODE}a`, "Length", { len: 67 }],
  [`${NODE.slice(0, 65)}g`, "NotHex", { at: 65 }], [NODE.replace("02", "04"), "Prefix"],
];

const REJECTED_ADDRESSES = [
  ["", "Empty"],
  [`${"h".repeat(LSP_ADDRESS_MAX - 1)}:1`, "TooLong", { len: LSP_ADDRESS_MAX + 1, max: LSP_ADDRESS_MAX }],
  ["h", "NoPort"], ["h:", "Port"], ["h:0", "Port"], ["h:65536", "Port"], ["h:+1", "Port"], [":9735", "EmptyHost"],
  ["::1:9735", "HostByte", { at: 0, byte: 0x3a }], ["a/b:1", "HostByte", { at: 1, byte: 0x2f }],
  ["u@h:1", "HostByte", { at: 1, byte: 0x40 }], ["[::1:9735", "Ipv6"], ["[h]:9735", "Ipv6"],
  ["[fe80::1%1]:9735", "Ipv6"], ["short.onion:9735", "Onion"],
];

const assertFault = (name, value, reason, details = {}) => {
  const error = fieldError(name, value);
  assert.deepEqual([error?.field, error?.reason, error?.details], [name, reason, details], JSON.stringify(value));
};

test("constants match wire.rs", () => {
  assert.deepEqual([PARTITION_OFFSET, PARTITION_SIZE, HEADER_LEN, MAX_PAYLOAD, MAGIC, VERSION],
    [0xefc000, 8192, 20, 8172, "TENDERCF", 1]);
});

test("accept vectors", () => {
  for (const name of URL_FIELDS) {
    for (const url of ACCEPTED.url) assert.equal(fieldError(name, url), null, url);
  }
  for (const name of ["lsp_node_id", "lsp_address"]) {
    for (const value of ACCEPTED[name]) assert.equal(fieldError(name, value), null, value);
  }
});

test("reject vectors", () => {
  for (const name of URL_FIELDS) {
    for (const [url, reason, details] of REJECTED_URLS) assertFault(name, url, reason, details);
  }
  for (const [id, reason, details] of REJECTED_NODE_IDS) assertFault("lsp_node_id", id, reason, details);
  for (const [address, reason, details] of REJECTED_ADDRESSES) assertFault("lsp_address", address, reason, details);
});

test("only the VSS URL may end with a slash", () => {
  for (const url of ["http://h/", "https://h/api/"]) {
    assert.equal(fieldError("vss_url", url), null);
    assertFault("esplora_url", url, "TrailingSlash");
    assertFault("rgs_url", url, "TrailingSlash");
  }
});

test("validateConfig names the field and refuses other networks", () => {
  assert.deepEqual(validateConfig(GOOD), GOOD);
  for (const field of FIELD_NAMES) {
    assert.throws(() => validateConfig({ ...GOOD, [field]: "" }), { name: "ConfigError", field, reason: "Empty" });
  }
  for (const network of ["bitcoin", "signet", "toString", undefined]) {
    assert.throws(() => validateConfig({ ...GOOD, network }), { field: "network", reason: "Unknown" });
  }
});

test("errors do not echo the value", () => {
  assert.doesNotMatch(fieldError("vss_url", "http://user:hunter2@h").message, /hunter2/);
});

test("pasted env lines fill the fields", () => {
  const text = "# c\nTENDER_FW_VSS_URL='https://v/$x'\nexport TENDER_FW_LSP_ADDRESS=\"l:1\"\nOTHER=1\nTENDER_FW_RGS_URL=http://r\r";
  assert.deepEqual(parseEnvEndpoints(text), { vss_url: "https://v/$x", lsp_address: "l:1", rgs_url: "http://r" });
});

test("crc32 is IEEE 802.3", () => {
  assert.equal(crc32(new TextEncoder().encode("123456789")), 0xcbf43926);
});

test("fingerprint16x4", () => {
  const sha = "0123456789abcdef".repeat(4);
  assert.equal(fingerprint16x4(sha), Array(4).fill("0123 4567 89ab cdef").join("\n"));
  for (const bad of [sha.slice(1), sha.toUpperCase(), `${sha}0`]) assert.throws(() => fingerprint16x4(bad), TypeError);
});

const records = (...fields) => fields.flatMap((field) => {
  const bytes = typeof field === "string" ? [...new TextEncoder().encode(field)] : field;
  return [bytes.length & 0xff, bytes.length >> 8, ...bytes];
});
const FIELDS = FIELD_NAMES.map((name) => GOOD[name]);
/** A partition with a correct CRC over whatever it is given. */
const image = ({ payload = records(...FIELDS), network = 2, version = 1, reserved = [0, 0] } = {}) => {
  const bytes = new Uint8Array(PARTITION_SIZE).fill(0xff);
  bytes.set([...new TextEncoder().encode("TENDERCF"), version, network, ...reserved]);
  const view = new DataView(bytes.buffer);
  view.setUint32(12, payload.length, true);
  view.setUint32(16, crc32(Uint8Array.from([...bytes.subarray(0, 16), ...payload])), true);
  bytes.set(payload, HEADER_LEN);
  return bytes;
};
const patched = (bytes, at, value) => Uint8Array.from(bytes, (byte, i) => (i === at ? value : byte));

test("decode round trips", () => {
  for (const network of ["mutinynet", "regtest"]) {
    const config = { ...GOOD, network };
    assert.deepEqual(decodeConfig(encodeConfig(config)), config);
  }
  assert.deepEqual(decodeConfig(image()), GOOD);
});

test("decode error cases", () => {
  const good = image();
  const length = new Uint8Array(good);
  new DataView(length.buffer).setUint32(12, MAX_PAYLOAD + 1, true);
  const end = HEADER_LEN + records(...FIELDS).length;
  const cases = [
    [new Uint8Array(PARTITION_SIZE).fill(0xff), { code: "Empty" }],
    [new Uint8Array(0), { code: "Empty" }],
    [good.subarray(0, 19), { code: "Truncated", len: 19 }],
    [patched(good, 0, 0), { code: "BadMagic" }],
    [image({ version: 2 }), { code: "UnsupportedVersion", version: 2 }],
    [length, { code: "PayloadTooLarge", len: MAX_PAYLOAD + 1 }],
    [good.subarray(0, end - 1), { code: "Truncated", len: end - 1 }],
    [patched(good, HEADER_LEN + 2, 0x41), { code: "ChecksumMismatch" }],
    [image({ reserved: [0, 1], network: 9 }), { code: "NonZeroReserved" }],
    [image({ network: 9, payload: [] }), { code: "UnsupportedNetwork", network: 9 }],
    [image({ payload: records(...FIELDS.slice(0, 4)) }), { code: "PayloadTruncated", field: "lsp_address" }],
    [image({ payload: [...records(...FIELDS), 0] }), { code: "TrailingPayload", extra: 1 }],
    [image({ payload: records([0xc3], ...FIELDS.slice(1)) }), { code: "NotUtf8", field: "vss_url" }],
    [image({ payload: records("\ufeffhttp://v", ...FIELDS.slice(1)) }), { code: "InvalidConfig" }],
    [patched(good, end + 3, 0), { code: "TrailingGarbage", at: end + 3 }],
  ];
  for (const [bytes, expected] of cases) {
    assert.throws(() => decodeConfig(bytes), { name: "DecodeError", ...expected }, expected.code);
  }
  assert.throws(() => decodeConfig(image({ payload: records("x", ...FIELDS.slice(1)) })),
    (error) => error instanceof DecodeError && error.cause instanceof ConfigError && error.cause.reason === "Scheme");
});

const root = fileURLToPath(new URL("../..", import.meta.url));
const noCargo = spawnSync("cargo", ["--version"]).error ? "cargo is not on PATH: run inside nix develop" : false;
const scratch = mkdtempSync(join(tmpdir(), "flasher-"));
after(() => rmSync(scratch, { recursive: true, force: true }));
const cargo = (args) => execFileSync("cargo", args, { cwd: root, stdio: "pipe" });
const flags = (config, out) => [
  "--network", config.network, "--out", out,
  ...FIELD_NAMES.flatMap((name) => [`--${name.replaceAll("_", "-")}`, config[name]]),
];

test("cross-check with tender-fw-config-host", { skip: noCargo }, async (t) => {
  cargo(["build", "-q", "-p", "tender-fw-config-host"]);
  const { target_directory: target } = JSON.parse(cargo(["metadata", "--format-version", "1", "--no-deps"]));
  const encoder = join(target, "debug", "tender-fw-config-host");
  const out = join(scratch, "config.bin");

  await t.test("bytes are identical", () => {
    const longest = {
      network: "mutinynet", vss_url: `${urlOfLen(URL_MAX - 1)}/`, esplora_url: urlOfLen(URL_MAX),
      rgs_url: urlOfLen(URL_MAX), lsp_node_id: NODE.toUpperCase(),
      lsp_address: `${"h".repeat(LSP_ADDRESS_MAX - 2)}:1`,
    };
    for (const config of [GOOD, longest]) {
      execFileSync(encoder, flags(config, out));
      assert.deepEqual(encodeConfig(config), new Uint8Array(readFileSync(out)));
    }
  });

  await t.test("both accept the same values", () => {
    const hosts = ["::", "::1", "1::", "1::2", "1:2:3:4:5:6:7:8", "1:2:3:4:5:6:7::", "::2:3:4:5:6:7:8",
      "1:2:3:4:5:6:7:8::", "1::2::3", ":1::", "1:::2", "12345::", "::0001", "::g", "1:2:3:4:5:6:7",
      "::ffff:1.2.3.4", "1:2:3:4:5:6:1.2.3.4", "1:2:3:4:5:6:7:1.2.3.4", "1.2.3.4::", "::1.2.3.4:1",
      "::01.2.3.4", "::256.0.0.1", "::1.2.3", "1.2.3.4", "", "::1]x[", "1:2:3:4:5::1.2.3.4",
      "1:2:3:4:5:6::1.2.3.4"];
    const addresses = [...hosts.map((host) => `[${host}]:1`), ...ACCEPTED.lsp_address,
      ...REJECTED_ADDRESSES.map(([value]) => value), "h:00001", "h:0000000000000000001", "h.ONION:1", "[::1]]:1"];
    const cases = [
      ...addresses.map((value) => ["lsp_address", value]),
      ...[...ACCEPTED.url, ...REJECTED_URLS.map(([url]) => url), "http://h/", "http://h:1/"].flatMap((value) =>
        URL_FIELDS.map((name) => [name, value])),
      ...[...ACCEPTED.lsp_node_id, ...REJECTED_NODE_IDS.map(([id]) => id)].map((value) => ["lsp_node_id", value]),
    ];
    for (const [name, value] of cases) {
      const { status } = spawnSync(encoder, flags({ ...GOOD, [name]: value }, out));
      assert.equal(fieldError(name, value) === null, status === 0, `${name} ${JSON.stringify(value)}`);
    }
  });
});
