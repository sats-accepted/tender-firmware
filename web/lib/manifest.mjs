// Spec 04, The release bundle: checks a bundle's files and orders the writes that flash them.
import { PARTITION_OFFSET, PARTITION_SIZE, fingerprint16x4 } from "./config.mjs";

export const NODE_ID = "tender-fw-node";
export const NVS_OFFSET = 0x9000;
export const NVS_SIZE = 0x6000;

// manifest.json is unsigned, so offsets and limits are pinned here (platforms/esp32p4/partitions.csv):
// taking them from the manifest would let it write over nvs.
export const IMAGES = Object.freeze([
  { id: "bootloader", offset: 0x2000, limit: 0x6000 },
  { id: "partition-table", offset: 0x8000, limit: 0x1000 },
  { id: "otadata-node", offset: 0xefe000, limit: 0x2000 },
  { id: "tender-fw-updater", offset: 0xf00000, limit: 0x100000 },
  { id: NODE_ID, offset: 0x10000, limit: 0xe00000 },
]);

const APP_MAGIC = 0xe9;
// Spec 05, Image
const REMOTE_MARK = new TextEncoder().encode("TENDER-FW-REMOTE");

export class ManifestError extends Error {
  constructor(code, subject, details = {}) {
    const extra = Object.entries(details).map(([key, value]) => ` ${key}=${JSON.stringify(value)}`);
    super(`${code}: ${subject}${extra.join("")}`);
    this.name = "ManifestError";
    Object.assign(this, { code, subject, details });
  }
}

const expect = (subject, actual, expected) => {
  if (actual !== expected) throw new ManifestError("BadManifest", subject, { actual, expected });
};

const hex = (number) => `0x${number.toString(16).toUpperCase()}`;

export function validateManifest(manifest) {
  expect("schema_version", manifest?.schema_version, 1);
  expect("chip", manifest.chip, "esp32p4");
  expect("config_partition.offset", manifest.config_partition?.offset, hex(PARTITION_OFFSET));
  expect("config_partition.size", manifest.config_partition.size, PARTITION_SIZE);
  expect("config_partition.format_version", manifest.config_partition.format_version, 1);
  expect("images.length", manifest.images?.length, IMAGES.length);
  IMAGES.forEach(({ id, offset, limit }, i) => {
    const entry = manifest.images[i];
    expect(`images[${i}].id`, entry?.id, id);
    expect(`${id}.file`, entry.file, `${id}.bin`);
    expect(`${id}.offset`, entry.offset, hex(offset));
    if (!Number.isInteger(entry.size) || entry.size < 1 || entry.size > limit) {
      throw new ManifestError("BadManifest", `${id}.size`, { actual: entry.size, limit });
    }
    if (typeof entry.sha256 !== "string" || !/^[0-9a-f]{64}$/.test(entry.sha256)) {
      throw new ManifestError("BadManifest", `${id}.sha256`, { actual: entry.sha256 });
    }
    expect(`${id}.fingerprint`, entry.fingerprint, fingerprint16x4(entry.sha256));
  });
  return manifest;
}

export async function sha256Hex(bytes) {
  const digest = await globalThis.crypto.subtle.digest("SHA-256", bytes);
  return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

const contains = (bytes, mark) => {
  for (let at = bytes.indexOf(mark[0]); at >= 0; at = bytes.indexOf(mark[0], at + 1)) {
    if (mark.every((byte, i) => bytes[at + i] === byte)) return true;
  }
  return false;
};

/** The checks an image passes with or without a manifest. */
export function checkImage(id, bytes) {
  const image = IMAGES.find((candidate) => candidate.id === id);
  if (!image) throw new ManifestError("UnknownImage", id);
  if (bytes.length < 1 || bytes.length > image.limit) {
    throw new ManifestError("Size", id, { actual: bytes.length, limit: image.limit });
  }
  if ((id === NODE_ID || id === "bootloader") && bytes[0] !== APP_MAGIC) {
    throw new ManifestError("Magic", id, { actual: bytes[0], expected: APP_MAGIC });
  }
  if (id === NODE_ID && contains(bytes, REMOTE_MARK)) throw new ManifestError("RemoteMark", id);
}

/** Checks a file against its manifest entry and returns its SHA-256. */
export async function verifyImageBytes(bytes, entry) {
  if (bytes.length !== entry.size) {
    throw new ManifestError("Size", entry.id, { actual: bytes.length, expected: entry.size });
  }
  const sha256 = await sha256Hex(bytes);
  if (sha256 !== entry.sha256) {
    throw new ManifestError("Sha256", entry.id, { actual: sha256, expected: entry.sha256 });
  }
  if (entry.fingerprint !== fingerprint16x4(sha256)) throw new ManifestError("Fingerprint", entry.id);
  checkImage(entry.id, bytes);
  return sha256;
}

/**
 * The writes, in order. `images` maps image id to bytes: all five, or the node alone.
 * nvs is written only when `eraseNvs` is `true`, and last, so a failed flash has not yet lost the seed.
 */
export function buildFlashPlan({ images, configBytes, eraseNvs = false }) {
  const given = Object.keys(images);
  const nodeOnly = given.length === 1 && given[0] === NODE_ID;
  const complete = given.length === IMAGES.length && IMAGES.every(({ id }) => Object.hasOwn(images, id));
  if (!nodeOnly && !complete) throw new ManifestError("ImageSet", "images", { given });
  if (configBytes.length !== PARTITION_SIZE) {
    throw new ManifestError("Size", "config", { actual: configBytes.length, expected: PARTITION_SIZE });
  }
  const writes = IMAGES.filter(({ id }) => Object.hasOwn(images, id)).map(({ id, offset }) => {
    checkImage(id, images[id]);
    return { name: id, address: offset, data: images[id] };
  });
  return [
    ...writes,
    { name: "config", address: PARTITION_OFFSET, data: configBytes },
    ...(eraseNvs === true ? [{ name: "nvs (erase)", address: NVS_OFFSET, data: new Uint8Array(NVS_SIZE).fill(0xff) }] : []),
  ];
}
