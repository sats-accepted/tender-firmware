// Spec 04, The release bundle: what the flasher accepts and where it writes.
import assert from "node:assert/strict";
import { test } from "node:test";

import { fingerprint16x4 } from "../lib/config.mjs";
import {
  IMAGES, NODE_ID, buildFlashPlan, checkImage, sha256Hex, validateManifest, verifyImageBytes,
} from "../lib/manifest.mjs";

const text = (value) => new TextEncoder().encode(value);
const NODE = Uint8Array.from([0xe9, ...text("node")]);
const SHA = "ab".repeat(32);
const manifest = () => ({
  schema_version: 1,
  chip: "esp32p4",
  config_partition: { offset: "0xEFC000", size: 8192, format_version: 1 },
  images: [["bootloader", "0x2000"], ["partition-table", "0x8000"], ["otadata-node", "0xEFE000"],
    ["tender-fw-updater", "0xF00000"], ["tender-fw-node", "0x10000"]].map(([id, offset]) => ({
    id, file: `${id}.bin`, offset, size: 4, sha256: SHA, fingerprint: fingerprint16x4(SHA),
  })),
});
const entryFor = async (id, bytes) => {
  const sha256 = await sha256Hex(bytes);
  return { id, size: bytes.length, sha256, fingerprint: fingerprint16x4(sha256) };
};
const allImages = () => Object.fromEntries(IMAGES.map(({ id }) => [id, Uint8Array.from([0xe9, 1])]));
const configBytes = new Uint8Array(8192);

test("validateManifest accepts schema 1", () => {
  const good = manifest();
  assert.equal(validateManifest(good), good);
});

test("validateManifest refusals name what is wrong", () => {
  const cases = [
    [(m) => { m.schema_version = 2; }, "schema_version"],
    [(m) => { m.chip = "esp32s3"; }, "chip"],
    [(m) => { m.config_partition.offset = "0x9000"; }, "config_partition.offset"],
    [(m) => { m.config_partition.size = 4096; }, "config_partition.size"],
    [(m) => { m.config_partition.format_version = 2; }, "config_partition.format_version"],
    [(m) => { m.images.pop(); }, "images.length"],
    [(m) => { m.images.reverse(); }, "images[0].id"],
    [(m) => { m.images[4].file = "../x.bin"; }, "tender-fw-node.file"],
    [(m) => { m.images[4].offset = "0x9000"; }, "tender-fw-node.offset"],
    [(m) => { m.images[1].size = 0x1001; }, "partition-table.size"],
    [(m) => { m.images[0].sha256 = "00"; }, "bootloader.sha256"],
    [(m) => { m.images[0].fingerprint = "0000"; }, "bootloader.fingerprint"],
  ];
  for (const [mutate, subject] of cases) {
    const bad = manifest();
    mutate(bad);
    assert.throws(() => validateManifest(bad), { name: "ManifestError", code: "BadManifest", subject }, subject);
  }
  assert.throws(() => validateManifest(null), { code: "BadManifest", subject: "schema_version" });
});

test("sha256Hex", async () => {
  assert.equal(await sha256Hex(text("abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
});

test("verifyImageBytes passes and returns the digest", async () => {
  const entry = await entryFor(NODE_ID, NODE);
  assert.equal(await verifyImageBytes(NODE, entry), entry.sha256);
});

test("verifyImageBytes refusals", async () => {
  const entry = await entryFor(NODE_ID, NODE);
  await assert.rejects(verifyImageBytes(NODE, { ...entry, size: 6 }), { code: "Size" });
  await assert.rejects(verifyImageBytes(NODE, { ...entry, sha256: SHA }), { code: "Sha256" });
  await assert.rejects(verifyImageBytes(NODE, { ...entry, fingerprint: fingerprint16x4(SHA) }), { code: "Fingerprint" });
  for (const id of [NODE_ID, "bootloader"]) {
    const raw = text("raw");
    await assert.rejects(verifyImageBytes(raw, await entryFor(id, raw)), { code: "Magic", subject: id });
  }
  const remote = Uint8Array.from([0xe9, ...text("TENDER-FW-TENDER-FW-REMOTE!")]);
  await assert.rejects(verifyImageBytes(remote, await entryFor(NODE_ID, remote)), { code: "RemoteMark" });
});

test("without eraseNvs nothing touches nvs", () => {
  for (const eraseNvs of [undefined, false, "true", 1]) {
    const plan = buildFlashPlan({ images: allImages(), configBytes, eraseNvs });
    assert.deepEqual(plan.map(({ address }) => address), [0x2000, 0x8000, 0xefe000, 0xf00000, 0x10000, 0xefc000]);
    assert.ok(plan.every(({ address, data }) => address + data.length <= 0x9000 || address >= 0xf000));
  }
});

test("eraseNvs writes 24 KiB of 0xFF at 0x9000, last", () => {
  const plan = buildFlashPlan({ images: { [NODE_ID]: NODE }, configBytes, eraseNvs: true });
  assert.deepEqual(plan.map(({ address }) => address), [0x10000, 0xefc000, 0x9000]);
  assert.deepEqual(plan.at(-1).data, new Uint8Array(0x6000).fill(0xff));
});

test("buildFlashPlan refusals", () => {
  const oversized = { ...allImages(), "partition-table": new Uint8Array(0x1001) };
  assert.throws(() => buildFlashPlan({ images: oversized, configBytes }), { code: "Size", subject: "partition-table" });
  for (const images of [{}, { bootloader: NODE }, { ...allImages(), extra: NODE }]) {
    assert.throws(() => buildFlashPlan({ images, configBytes }), { code: "ImageSet" });
  }
  assert.throws(() => buildFlashPlan({ images: allImages(), configBytes: new Uint8Array(1) }), { code: "Size" });
  assert.throws(() => checkImage("nvs", NODE), { code: "UnknownImage" });
});
