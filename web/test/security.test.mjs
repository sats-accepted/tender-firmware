// Spec 04, Fused factory provisioning and USB refusal gates: WebSerial security info checks.
import assert from "node:assert/strict";
import { test } from "node:test";

import {
  FUSED_DEVICE_MESSAGE,
  UNREADABLE_SECURITY_INFO_MESSAGE,
  assertUnfusedSecurityInfo,
} from "../lib/security.mjs";

const unfusedInfo = () => ({
  flags: 0,
  flashCryptCnt: 0,
  keyPurposes: [0, 0, 0, 0, 0, 0, 0],
  chipId: 18,
  apiVersion: 3,
  parsedFlags: {
    SECURE_BOOT_EN: false,
    SECURE_BOOT_AGGRESSIVE_REVOKE: false,
    SECURE_DOWNLOAD_ENABLE: false,
    SECURE_BOOT_KEY_REVOKE0: false,
    SECURE_BOOT_KEY_REVOKE1: false,
    SECURE_BOOT_KEY_REVOKE2: false,
    SOFT_DIS_JTAG: false,
    HARD_DIS_JTAG: false,
    DIS_USB: false,
    DIS_DOWNLOAD_DCACHE: false,
    DIS_DOWNLOAD_ICACHE: false,
  },
});

test("assertUnfusedSecurityInfo accepts an unfused ESP32-P4", () => {
  const info = unfusedInfo();
  assert.equal(assertUnfusedSecurityInfo(info), info);
});

test("assertUnfusedSecurityInfo fails closed on null or malformed payloads", () => {
  const malformedCases = [
    null,
    undefined,
    "0x0",
    42,
    [],
    {},
    { ...unfusedInfo(), flags: "0" },
    { ...unfusedInfo(), flags: -1 },
    { ...unfusedInfo(), flags: 1.5 },
    { ...unfusedInfo(), flags: 0x1_0000_0000 },
    { ...unfusedInfo(), flashCryptCnt: undefined },
    { ...unfusedInfo(), flashCryptCnt: -1 },
    { ...unfusedInfo(), flashCryptCnt: 256 },
    { ...unfusedInfo(), parsedFlags: null },
    { ...unfusedInfo(), parsedFlags: undefined },
    { ...unfusedInfo(), parsedFlags: [] },
    { ...unfusedInfo(), parsedFlags: { SECURE_BOOT_EN: "false" } },
    { ...unfusedInfo(), parsedFlags: { SECURE_DOWNLOAD_ENABLE: 0 } },
  ];
  for (const payload of malformedCases) {
    assert.throws(
      () => assertUnfusedSecurityInfo(payload),
      {
        name: "SecurityInfoError",
        code: "MalformedSecurityInfo",
        message: UNREADABLE_SECURITY_INFO_MESSAGE,
      },
      `expected MalformedSecurityInfo for ${JSON.stringify(payload)}`,
    );
  }
});

test("assertUnfusedSecurityInfo refuses Secure Boot, Security Download Mode, and Flash Encryption", () => {
  const fusedCases = [
    ["parsedFlags.SECURE_BOOT_EN", (info) => { info.parsedFlags.SECURE_BOOT_EN = true; }],
    ["parsedFlags.SECURE_DOWNLOAD_ENABLE", (info) => { info.parsedFlags.SECURE_DOWNLOAD_ENABLE = true; }],
    ["flags SECURE_BOOT_EN bit (1)", (info) => { info.flags = 1; }],
    ["flags SECURE_DOWNLOAD_ENABLE bit (4)", (info) => { info.flags = 4; }],
    ["flashCryptCnt = 1 (active)", (info) => { info.flashCryptCnt = 1; }],
    ["flashCryptCnt = 3 (partially burned, even popcount)", (info) => { info.flashCryptCnt = 3; }],
    ["flashCryptCnt = 7 (Release saturated)", (info) => { info.flashCryptCnt = 7; }],
    [
      "combined Release + Security Download Mode",
      (info) => {
        info.flags = 0x05;
        info.flashCryptCnt = 7;
        info.parsedFlags.SECURE_BOOT_EN = true;
        info.parsedFlags.SECURE_DOWNLOAD_ENABLE = true;
      },
    ],
  ];
  for (const [label, mutate] of fusedCases) {
    const info = unfusedInfo();
    mutate(info);
    assert.throws(
      () => assertUnfusedSecurityInfo(info),
      {
        name: "SecurityInfoError",
        code: "FusedDevice",
        message: FUSED_DEVICE_MESSAGE,
      },
      label,
    );
  }
});
