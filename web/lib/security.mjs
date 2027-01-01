// Spec 04, Fused factory provisioning and USB refusal gates: refuses factory-locked boards before flashing.

export const FUSED_DEVICE_MESSAGE =
  "This device is factory-locked and cannot be reflashed over USB. Use a microSD update instead.";

export const UNREADABLE_SECURITY_INFO_MESSAGE =
  "Could not verify whether this device is factory-locked; nothing was written. If this is a factory-locked till, use a microSD update instead.";

// Matches esptool-js SECURITY_INFO_FLAG_MAP (web/vendor/esptool-js/bundle.js).
export const SECURE_BOOT_EN_BIT = 1;
export const SECURE_DOWNLOAD_ENABLE_BIT = 4;

export class SecurityInfoError extends Error {
  constructor(code, message, details = {}, options = {}) {
    super(message, options);
    this.name = "SecurityInfoError";
    Object.assign(this, { code, details });
  }
}

/**
 * Verifies an esptool-js `loader.getSecurityInfo()` payload belongs to an unfused board.
 * Fails closed on null/malformed payloads or any Secure Boot, Flash Encryption, or
 * Security Download Mode indicator so nothing is written to a factory-locked till.
 */
export function assertUnfusedSecurityInfo(info) {
  if (info === null || typeof info !== "object" || Array.isArray(info)) {
    throw new SecurityInfoError("MalformedSecurityInfo", UNREADABLE_SECURITY_INFO_MESSAGE, { info });
  }
  const { flags, flashCryptCnt, parsedFlags } = info;
  if (!Number.isInteger(flags) || flags < 0 || flags > 0xffffffff) {
    throw new SecurityInfoError("MalformedSecurityInfo", UNREADABLE_SECURITY_INFO_MESSAGE, { flags });
  }
  if (!Number.isInteger(flashCryptCnt) || flashCryptCnt < 0 || flashCryptCnt > 0xff) {
    throw new SecurityInfoError("MalformedSecurityInfo", UNREADABLE_SECURITY_INFO_MESSAGE, { flashCryptCnt });
  }
  if (parsedFlags === null || typeof parsedFlags !== "object" || Array.isArray(parsedFlags)) {
    throw new SecurityInfoError("MalformedSecurityInfo", UNREADABLE_SECURITY_INFO_MESSAGE, { parsedFlags });
  }
  for (const key of ["SECURE_BOOT_EN", "SECURE_DOWNLOAD_ENABLE"]) {
    if (parsedFlags[key] !== undefined && typeof parsedFlags[key] !== "boolean") {
      throw new SecurityInfoError("MalformedSecurityInfo", UNREADABLE_SECURITY_INFO_MESSAGE, {
        [key]: parsedFlags[key],
      });
    }
  }

  const secureBoot = parsedFlags.SECURE_BOOT_EN === true || (flags & SECURE_BOOT_EN_BIT) !== 0;
  const secureDownload =
    parsedFlags.SECURE_DOWNLOAD_ENABLE === true || (flags & SECURE_DOWNLOAD_ENABLE_BIT) !== 0;
  const flashEncrypted = flashCryptCnt !== 0;

  if (secureBoot || secureDownload || flashEncrypted) {
    throw new SecurityInfoError("FusedDevice", FUSED_DEVICE_MESSAGE, {
      flags,
      flashCryptCnt,
      secureBoot,
      secureDownload,
    });
  }
  return info;
}
