// Spec 00, Config partition: the JavaScript twin of crates/config/src/{config,wire}.rs.

export const PARTITION_OFFSET = 0x00efc000;
export const PARTITION_SIZE = 8192;
export const HEADER_LEN = 20;
export const MAX_PAYLOAD = 8172;
export const MAGIC = "TENDERCF";
export const VERSION = 1;
export const URL_MAX = 512;
export const LSP_NODE_ID_LEN = 66;
export const LSP_ADDRESS_MAX = 256;

const ERASED = 0xff;
const NETWORK_CODES = Object.freeze({ mutinynet: 1, regtest: 2 });

// No property holds the value: a rejected URL may carry a password, and errors reach the log.
export class ConfigError extends Error {
  constructor(field, reason, details = {}) {
    const extra = Object.entries(details).map(([key, value]) => `${key} ${value}`);
    super(`invalid ${field}: ${[reason, ...extra].join(", ")}`);
    this.name = "ConfigError";
    Object.assign(this, { field, reason, details });
  }
}

export class DecodeError extends Error {
  constructor(code, details = {}, options) {
    const extra = Object.entries(details).map(([key, value]) => ` ${key}=${value}`);
    super(`cannot decode the config partition: ${code}${extra.join("")}`, options);
    this.name = "DecodeError";
    Object.assign(this, { code, ...details });
  }
}

const utf8 = new TextEncoder();
const isDigits = (text) => /^[0-9]+$/.test(text);
const isPort = (text) => isDigits(text) && Number(text) >= 1 && Number(text) <= 65535;
const fault = (reason, details) => ({ reason, details });

function textFault(text, max) {
  if (typeof text !== "string" || text.length === 0) return fault("Empty");
  const bytes = utf8.encode(text);
  if (bytes.length > max) return fault("TooLong", { len: bytes.length, max });
  const at = bytes.findIndex((byte) => byte < 0x21 || byte > 0x7e);
  return at < 0 ? null : fault("NotPrintable", { at, byte: bytes[at] });
}

function urlFault(url, trailingSlashRefused) {
  const text = textFault(url, URL_MAX);
  if (text) return text;
  const scheme = ["http://", "https://"].find((prefix) => url.startsWith(prefix));
  if (!scheme) return fault("Scheme");
  const rest = url.slice(scheme.length);
  if (rest.includes("@")) return fault("Userinfo");
  if (rest.includes("?")) return fault("Query");
  if (rest.includes("#")) return fault("Fragment");
  const authority = rest.split("/", 1)[0];
  if (/[[\]]/.test(authority)) return fault("IpLiteral");
  const colon = authority.indexOf(":");
  const host = colon < 0 ? authority : authority.slice(0, colon);
  if (host === "") return fault("EmptyHost");
  if (colon >= 0 && !isPort(authority.slice(colon + 1))) return fault("Port");
  return trailingSlashRefused && rest.endsWith("/") ? fault("TrailingSlash") : null;
}

function nodeIdFault(nodeId) {
  const text = textFault(nodeId, Number.MAX_SAFE_INTEGER);
  if (text) return text;
  if (nodeId.length !== LSP_NODE_ID_LEN) return fault("Length", { len: nodeId.length });
  const at = nodeId.search(/[^0-9A-Fa-f]/);
  if (at >= 0) return fault("NotHex", { at });
  return /^0[23]/.test(nodeId) ? null : fault("Prefix");
}

// Matches Rust's Ipv4Addr::from_str: no leading zeros.
const isIpv4 = (text) => {
  const octets = text.split(".");
  return octets.length === 4 && octets.every((o) => /^(0|[1-9][0-9]{0,2})$/.test(o) && Number(o) <= 255);
};

// Matches Rust's Ipv6Addr::from_str: no zone id, `::` stands for at least one group.
function isIpv6(text) {
  const halves = text.split("::");
  if (halves.length > 2) return false;
  const groups = halves.map((half) => (half === "" ? [] : half.split(":")));
  const tail = groups[groups.length - 1];
  const embedded = tail.length > 0 && isIpv4(tail[tail.length - 1]);
  const hex = groups.flatMap((half, i) => (embedded && i === groups.length - 1 ? half.slice(0, -1) : half));
  if (!hex.every((group) => /^[0-9A-Fa-f]{1,4}$/.test(group))) return false;
  const count = hex.length + (embedded ? 2 : 0);
  return halves.length === 2 ? count <= 7 : count === 8;
}

function addressFault(address) {
  const text = textFault(address, LSP_ADDRESS_MAX);
  if (text) return text;
  const colon = address.lastIndexOf(":");
  if (colon < 0) return fault("NoPort");
  if (!isPort(address.slice(colon + 1))) return fault("Port");
  const host = address.slice(0, colon);
  if (host.startsWith("[")) {
    return host.endsWith("]") && isIpv6(host.slice(1, -1)) ? null : fault("Ipv6");
  }
  if (host === "") return fault("EmptyHost");
  const at = host.search(/[^A-Za-z0-9._-]/);
  if (at >= 0) return fault("HostByte", { at, byte: host.charCodeAt(at) });
  // LDK reads any `.onion` host as onion v3: 56 RFC 4648 base32 characters.
  if (host.endsWith(".onion") && !/^[A-Za-z2-7]{56}$/.test(host.slice(0, -".onion".length))) {
    return fault("Onion");
  }
  return null;
}

// In payload order, which is also the order config.rs checks them.
const FIELDS = Object.freeze([
  ["vss_url", (value) => urlFault(value, false)],
  ["esplora_url", (value) => urlFault(value, true)],
  ["rgs_url", (value) => urlFault(value, true)],
  ["lsp_node_id", nodeIdFault],
  ["lsp_address", addressFault],
]);

export const FIELD_NAMES = Object.freeze(FIELDS.map(([name]) => name));

/** The ConfigError of one endpoint field, or null. */
export function fieldError(name, value) {
  const found = FIELDS.find(([field]) => field === name)[1](value);
  return found && new ConfigError(name, found.reason, found.details);
}

/** A frozen copy of a valid configuration; throws the first ConfigError. */
export function validateConfig(config) {
  const { network } = config;
  if (!Object.hasOwn(NETWORK_CODES, network)) throw new ConfigError("network", "Unknown");
  const error = FIELD_NAMES.reduce((first, name) => first ?? fieldError(name, config[name]), null);
  if (error) throw error;
  return Object.freeze(Object.fromEntries(["network", ...FIELD_NAMES].map((name) => [name, config[name]])));
}

/** The TENDER_FW_* assignments of pasted .env text, keyed by field name. */
export function parseEnvEndpoints(text) {
  return Object.fromEntries(
    text.split("\n").flatMap((line) => {
      const match = /^\s*(?:export\s+)?TENDER_FW_([A-Z_]+)\s*=\s*(?:'([^']*)'|"([^"]*)"|(\S*))\s*$/.exec(line);
      const name = match?.[1].toLowerCase();
      return FIELD_NAMES.includes(name) ? [[name, match[2] ?? match[3] ?? match[4]]] : [];
    }),
  );
}

const CRC_TABLE = Uint32Array.from({ length: 256 }, (_, n) =>
  Array.from({ length: 8 }).reduce((c) => (c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1), n),
);

/** IEEE 802.3 CRC-32. */
export function crc32(bytes) {
  return (bytes.reduce((c, byte) => CRC_TABLE[(c ^ byte) & 0xff] ^ (c >>> 8), 0xffffffff) ^ 0xffffffff) >>> 0;
}

const concat = (parts) => Uint8Array.from(parts.flatMap((part) => Array.from(part)));

export function encodeConfig(config) {
  const valid = validateConfig(config);
  const payload = concat(
    FIELD_NAMES.map((name) => {
      const bytes = utf8.encode(valid[name]);
      return concat([[bytes.length & 0xff, bytes.length >>> 8], bytes]);
    }),
  );
  const image = new Uint8Array(PARTITION_SIZE).fill(ERASED);
  const view = new DataView(image.buffer);
  image.set(utf8.encode(MAGIC));
  image.set([VERSION, NETWORK_CODES[valid.network], 0, 0], 8);
  view.setUint32(12, payload.length, true);
  view.setUint32(16, crc32(concat([image.subarray(0, 16), payload])), true);
  image.set(payload, HEADER_LEN);
  return image;
}

// ignoreBOM keeps a leading BOM, which Rust's from_utf8 does.
const strictUtf8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

function decodeText(bytes, field) {
  try {
    return strictUtf8.decode(bytes);
  } catch (cause) {
    throw new DecodeError("NotUtf8", { field }, { cause });
  }
}

/** Reads an image; the checks run in the order of wire.rs, so each error implies the ones before it passed. */
export function decodeConfig(bytes) {
  if (bytes.every((byte) => byte === ERASED)) throw new DecodeError("Empty");
  if (bytes.length < HEADER_LEN) throw new DecodeError("Truncated", { len: bytes.length });
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if ([...utf8.encode(MAGIC)].some((byte, i) => bytes[i] !== byte)) throw new DecodeError("BadMagic");
  const [version, code, r0, r1] = bytes.subarray(8, 12);
  if (version !== VERSION) throw new DecodeError("UnsupportedVersion", { version });
  const len = view.getUint32(12, true);
  if (len > MAX_PAYLOAD) throw new DecodeError("PayloadTooLarge", { len });
  if (bytes.length < HEADER_LEN + len) throw new DecodeError("Truncated", { len: bytes.length });
  const payload = bytes.subarray(HEADER_LEN, HEADER_LEN + len);
  const expected = view.getUint32(16, true);
  const actual = crc32(concat([bytes.subarray(0, 16), payload]));
  if (actual !== expected) throw new DecodeError("ChecksumMismatch", { expected, actual });
  if (r0 !== 0 || r1 !== 0) throw new DecodeError("NonZeroReserved");
  const network = Object.keys(NETWORK_CODES).find((name) => NETWORK_CODES[name] === code);
  if (!network) throw new DecodeError("UnsupportedNetwork", { network: code });

  const { records, tail } = FIELD_NAMES.reduce(
    ({ records, tail }, field) => {
      const end = tail.length < 2 ? Infinity : 2 + (tail[0] | (tail[1] << 8));
      if (end > tail.length) throw new DecodeError("PayloadTruncated", { field });
      return { records: [...records, [field, tail.subarray(2, end)]], tail: tail.subarray(end) };
    },
    { records: [], tail: payload },
  );
  if (tail.length > 0) throw new DecodeError("TrailingPayload", { extra: tail.length });
  const fields = Object.fromEntries(records.map(([field, raw]) => [field, decodeText(raw, field)]));
  let config;
  try {
    config = validateConfig({ network, ...fields });
  } catch (cause) {
    throw new DecodeError("InvalidConfig", {}, { cause });
  }
  const garbage = bytes.subarray(HEADER_LEN + len).findIndex((byte) => byte !== ERASED);
  if (garbage >= 0) throw new DecodeError("TrailingGarbage", { at: HEADER_LEN + len + garbage });
  return config;
}

/** A SHA-256 in lowercase hex as the confirm screen's four lines of four groups. */
export function fingerprint16x4(sha256Hex) {
  if (!/^[0-9a-f]{64}$/.test(sha256Hex)) throw new TypeError("not a SHA-256 in lowercase hex");
  const groups = sha256Hex.match(/.{4}/g);
  return [0, 4, 8, 12].map((at) => groups.slice(at, at + 4).join(" ")).join("\n");
}
