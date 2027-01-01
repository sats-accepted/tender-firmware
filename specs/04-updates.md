# Spec 04: Updates

## Motivation

Without an update mechanism, a new node image reaches the board only over USB,
with `just flash` and a computer. A board that holds funds must be able to take
a fix without one. A reset can come at any instruction of that update. The
board must then come up on a node whose image verified, or on no node. It must
never come up on a half-written one.

ESP-IDF's answer is two app slots, `ota_0` and `ota_1`, with rollback: the
running image writes the other slot and the bootloader switches to it. The
node's image does not fit twice. In 16 MiB of flash each slot is about 8.32 MB,
which is roughly 0.8 MB smaller than the node's 9.1 MB image even when built
for size without panic messages and with secp256k1's small tables.

Tender firmware instead has a small updater app in the `factory` slot and the node in one
large `ota_0` slot. The node hands over by erasing the bootloader's selection
and restarting. The updater checks a signed image on the microSD card. It
rewrites the node's slot only after the image has passed every check. It
selects the node again only after the slot holds exactly the bytes that were
signed. A bootloader built with ESP-IDF v5.5.3 or later falls back to the
factory slot from an OTA slot that does not verify. So whatever a reset leaves
in the node's slot, the board comes up in a verified node or in the updater.

**Rejected: two OTA slots and rollback.** It does not fit (above). Shrinking
the image until it fits is not ruled out, and this layout does not prevent it:
two node slots would replace the single node slot and the updater.

**Rejected: the updater downloading the image.** The updater would need Wi-Fi
through ESP-Hosted, lwIP, DNS, TLS, and the stored credentials. Each would add
to its size, and together they would be a second network path to keep correct.
The node already has them all. When downloads arrive, the node will do them:
it writes the image to the card, and the updater reads it from there
(Behaviour, Where an image comes from).

**Rejected: the image in the spare flash.** Under 1 MB of flash is left
unallocated, and the image is 9.1 MB. The card is the only other place that
can hold one.

**Rejected: the node rewriting its own slot.** ESP-IDF refuses to write the
running partition, and a reset during the write would leave no image that
boots. The updater is what runs while the node's slot is incomplete
(External evidence).

**Rejected: the updater in C.** Without a screen, a C updater measured
363,120 B with the card, SHA-256, and mbedTLS ECDSA. The Rust updater measured
617,942 B with SLH-DSA, a screen, touch, and the slot's write. Both fit the
updater's 1 MiB slot. In Rust the updater shares one host-tested core with the
node: the image parser, the version order, and the signature check. In C that
core would be written and tested twice.

**Rejected: the updater as another image of the node's package.** That
package's components pull ESP-Hosted into every image. There, ESP-Hosted's
constructor brings up the link to the C6 and shares the SD card's SDMMC host
with it (External evidence). The updater is the board's recovery, so it must
come up even with a C6 that never answers.

**Rejected: Ed25519, or any other elliptic curve, for the signature.** On a
large enough quantum computer, Shor's algorithm breaks every curve, so
switching to another curve gains nothing. Unverified papers of late 2026 also
claim classical subexponential algorithms for the discrete logarithm on curves
over prime fields generally. One puts its gain far beyond the size of any
deployed curve, so these claims are a reason for caution and not yet an attack
(External evidence). An updater's key is the one thing an update cannot
replace.

**Rejected: LMS or XMSS.** They are hash-based with smaller signatures, but
stateful. If a signer loses count and signs twice with one leaf, others can
forge signatures. SLH-DSA's signer keeps no state, and an update has room for
its signature.

**Rejected: SHRINCS.** SHRINCS is the hash-based scheme proposed for Bitcoin
(`bitcoin/bips#2407`). It is SLH-DSA with a parameter set of its own, plus a
stateful path whose signatures are small. An update has no use for a small
signature, and the stateful path brings back the signer's state. Its authors
have yet to publish an optimised implementation (External evidence).

**Dual profiles: Unfused DIY and Fused Release.** Sovereign DIY builders keep
unfused builds with zero eFuse writes so boards stay freely reflashable over
USB. Pre-flashed merchant hardware uses a separate `--features fused` release
profile under ESP32-P4 Secure Boot v2, Release-mode Flash Encryption, and
encrypted NVS (`nvs_keys`), layered beneath the updater's own SLH-DSA-SHA2-128s
signature check. Only the maintainer ever burns eFuses; default builds, dev
recipes, and agent tooling never enable eFuse-burning options.

**Rejected: the anti-rollback eFuse for versions.** ESP-IDF's anti-rollback
burns `secure_version` into eFuses as it rises, at most 16 times by default.
It also expects `ota_0` and `ota_1` without a factory slot (External evidence).
Tender firmware keeps the version floor in NVS instead (Behaviour, Versions).

**Rejected: the updater updating itself.** The updater is the recovery for
every failed write of the node's slot. A failed write of its own slot would
leave only USB. The updater changes only by `just flash-updater`.

## Behaviour

### The partition table

- Flash holds, by offset:

  | Name        | Type | Subtype   | Offset     | Size       |
  |-------------|------|-----------|------------|------------|
  | bootloader  |      |           | `0x2000`   | `0x6000`   |
  | table       |      |           | `0x8000`   | `0x1000`   |
  | `nvs`       | data | nvs       | `0x9000`   | `0x6000`   |
  | `node`      | app  | ota_0     | `0x10000`  | `0xE00000` |
  | spare       |      |           | `0xE10000` | `0xCC000`  |
  | `freshness` | data | nvs       | `0xEDC000` | `0x20000`  |
  | `config`    | data | undefined | `0xEFC000` | `0x2000`   |
  | `otadata`   | data | ota       | `0xEFE000` | `0x2000`   |
  | `updater`   | app  | factory   | `0xF00000` | `0x100000` |

  The bootloader and the table sit where ESP-IDF puts them on the P4. NVS
  keeps the offset and size it had, so the seed (spec 03) and the Wi-Fi
  credentials (spec 02) survive the change of table. `config` holds the network
  and service endpoints (spec 00, Config partition). `freshness` is a second NVS
  partition (spec 00, Freshness partition), taken from what was spare flash.
- The updater never writes the partition table. A board whose table has no
  `config` must be flashed over USB with `just flash`, which writes the table
  and the configuration, before it takes a card update built for this table;
  updated by card first, it halts on the missing configuration.
- The node's slot starts where the factory slot did, so an image already on a
  board stays where it is. Neither `otadata` nor the updater's slot overlaps
  it. The node's slot is 14 MiB (14,680,064 B) and can grow into the spare by
  changing only its size, to at most `0xECC000`.
- The updater's slot is 1 MiB at the top of flash.
- The bootloader boots the node when `otadata` selects `ota_0` and the node's
  image verifies. It boots the updater when `otadata` is erased or invalid,
  when the node's image fails a check, or when the node never marked itself
  valid (Rollback). If the updater's slot holds no image, the bootloader tries
  the node's slot next (External evidence).
- The fused Release profile (`--features fused`) uses a separate partition table
  (`platforms/esp32p4/partitions-secure.csv`) because Secure Boot v2 plus Flash
  Encryption enlarges the bootloader and appends a 4 KiB signature sector past
  the unfused `0x6000` (24 KiB) ceiling:

  | Name        | Type | Subtype   | Offset     | Size       | Flags       |
  |-------------|------|-----------|------------|------------|-------------|
  | bootloader  |      |           | `0x2000`   | `0xE000`   |             |
  | table       |      |           | `0x10000`  | `0x1000`   | MD5         |
  | `nvs_keys`  | data | nvs_keys  | `0x11000`  | `0x1000`   | `encrypted` |
  | `nvs`       | data | nvs       | `0x12000`  | `0x6000`   |             |
  | `node`      | app  | ota_0     | `0x20000`  | `0xDE0000` |             |
  | spare       |      |           | `0xE00000` | `0xDC000`  |             |
  | `freshness` | data | nvs       | `0xEDC000` | `0x20000`  |             |
  | `config`    | data | undefined | `0xEFC000` | `0x2000`   | `encrypted` |
  | `otadata`   | data | ota       | `0xEFE000` | `0x2000`   |             |
  | `updater`   | app  | factory   | `0xF00000` | `0x100000` |             |

  The bootloader gets 56 KiB (`0xE000`) including its 4 KiB signature sector,
  the partition table shifts to `0x10000` with mandatory MD5, `node` is
  13.875 MiB (`0xDE0000`, 64 KiB MMU-aligned), and `config` carries the
  `encrypted` flag. `nvs` and `freshness` intentionally omit `encrypted` because
  NVS uses its own XTS-AES layer backed by `nvs_keys` rather than hardware SPI
  flash encryption. Unfused NVS recovery offsets (`0x9000`) sit inside the fused
  bootloader region (`0x2000..0x10000`) and must never be used on fused units.
- `just flash` writes the node into the slot named `node`. `just flash-updater`
  writes the updater into `updater`. Without that, `espflash` would write the
  updater over the node, the first app in the table. Remote and regtest flash
  recipes (spec 05) write `node` as `just flash` does. All of these recipes pin
  the table at `0x8000`, and none erases `nvs` or `otadata` (External
  evidence). The node, remote and regtest flash recipes also write `config`;
  `just flash-config` writes it alone.
- `just flash-prebuilt <dir>` flashes a node that the Nix build made (The Nix
  build). From `<dir>` it writes `bootloader.bin`, `partition-table.bin`,
  `otadata-node.bin` and `tender-fw-node.bin`, and it writes `config.bin`,
  encoded from `.env.local`. Unlike the recipes above, it writes `otadata`, to
  select `ota_0` (The release bundle). It does not touch `nvs` or `updater`.

### Images

- An image is the ESP-IDF app image that `espflash` builds from the ELF. It has
  a 24-byte header, up to 16 segments, a checksum, and a SHA-256 digest of all
  that precedes the digest. The app's 256-byte description is at the start of
  the first segment (External evidence).
- Every image names itself in its description, each with the workspace's
  version:
  - the unfused node is `tender-fw-node`,
  - the fused node is `tender-fw-node-fused`,
  - the UI-only image is `tender-fw-ui`,
  - the unfused updater is `tender-fw-updater`,
  - the fused updater is `tender-fw-updater-fused`,
  - the mutinynet image built for remote control is `tender-fw-remote`,
  - the regtest image built for remote control is `tender-fw-regtest-remote`
    (spec 05).
  An unfused updater accepts only `tender-fw-node`; a fused updater accepts
  only `tender-fw-node-fused`, preventing cross-profile installs.
- An update file is a 7,872-byte header followed by the image. The header is
  the ASCII magic `TENDERUP`, a format byte of 1, seven zero bytes, and a
  7,856-byte SLH-DSA-SHA2-128s signature (FIPS 205, the pure variant with an
  empty context). The signed message is the 16 ASCII bytes `tender update v1`
  followed by the SHA-256 of the whole image, its appended digest included.
  The image is the rest of the file. The signature's security rests on SHA-256
  alone, and the image's integrity already rests on it.
- A key made for releases and nothing else signs updates. Its private half
  never enters the repo, a log, or an agent's build environment. Its public
  half is committed as DER and compiled into the updater. `just sign-update`
  signs an image with a key file that the maintainer names, either from a given
  app image file or by building the node with cargo, and refuses any image
  built for remote control (spec 05). Cargo-built images are for tests,
  samples, and board checks, signed with a test key and installed by an updater
  built with that key's `TENDER_FW_UPDATE_KEY`.
- The release key signs only images that the project's Nix build makes with
  crane, and only those images are published as updates. The goal is that
  anyone can rebuild the commit that the release is tagged at, with the build
  inputs that the release publishes, and compare the image's SHA-256 with the
  one on the confirm screen (Open questions, Reproducible builds).
- An unfused updater built with `TENDER_FW_UPDATE_KEY` (one DER file) or
  `TENDER_FW_UPDATE_KEYS` (1 to 3 comma-separated DER files) trusts any key in
  that set; a fused updater (`--features fused`) requires
  `TENDER_FW_UPDATE_KEYS` with 2 to 3 distinct SLH-DSA-SHA2-128s DER public
  keys (primary plus cold backup, never falling back to `release-key.der`),
  allowing key rotation without reflashing the immutable `factory` updater. The
  build fails at compile time on duplicate, invalid, > 3 keys, or fewer than 2
  keys under `--features fused`.
- The updater accepts an update file only if these checks pass, in order,
  before anything on flash changes:
  1. the image's length: at least the image header, one segment header, and
     the description, at most the node's slot, and a multiple of 16 bytes
     (the AES-XTS flash encryption block size);
  2. the header's magic, format, and zero bytes;
  3. the image's header: magic `0xE9`, chip id `0x0012` (ESP32-P4), a
     revision range that includes the board's v1.3, at most 16 segments, and
     an appended digest, without which the bootloader checks no SHA-256;
  4. the description: magic `0xABCD5432`, the matching profile project
     (`tender-fw-node` on unfused or `tender-fw-node-fused` on fused), and a
     version that parses;
  5. the version (Versions);
  6. the signature, over the SHA-256 of the image as read from the card,
     verifying under any trusted SLH-DSA-SHA2-128s key.

  A failed check names itself and the values it read, and changes nothing.
- The updater makes a slot bootable only with bytes whose SHA-256 it has
  checked against the signature. An image whose bytes changed between the
  card's reads never becomes bootable (The update).

### The Nix build

- The flake's `tender-fw-node` and `tender-fw-updater` packages build the two
  device images with crane, with no network access during the build.
  `lib.<system>.mkReleaseBundle` takes the update key and builds an unsigned
  release bundle (The release bundle), with an updater that holds that key. A
  `tender-fw-updater` package built without a key refuses every update.
- The network is used only to fetch pinned inputs. Cargo's dependencies come
  from the workspace's `Cargo.lock` and, for `-Zbuild-std`, from `rust-src`'s.
  The node's ESP-IDF components come from a fixed-output derivation of
  `components_esp32p4.lock`, and the build fails if the component manager
  re-solves that file.
- `CONFIG_APP_REPRODUCIBLE_BUILD` is on, and Rust and C path prefix maps
  replace the source, vendor and toolchain directories.
- The build fails if the ELF, the app image or the bootloader holds
  `/nix/store` or a path under `$NIX_BUILD_TOP`. The ELF is checked as well as
  the image because the image carries the SHA-256 of the whole ELF, debug info
  included (External evidence): a path in debug info alone changes the image's
  bytes.
- The node's build also fails if its ELF or image holds the remote-control
  mark (spec 05).
- Opt-in fused Release derivations are exposed only under
  `lib.<system>.mkFusedNode` (taking 1 to 3 Ed25519 SPKI DER config public keys
  and an optional `supportEmail`, defaulting to `null` and exported as
  `TENDER_FW_SUPPORT_EMAIL`; `tender-fw-node.override` accepts the same
  optional `supportEmail`) and `lib.<system>.mkFusedUpdater` (taking 2 to 3
  distinct SLH-DSA-SHA2-128s DER update public keys); default `packages` remain
  strictly unfused with no support email. Both load
  `platforms/esp32p4/sdkconfig.fused` through `ESP_IDF_SDKCONFIG_DEFAULTS`
  (setting `CONFIG_PARTITION_TABLE_OFFSET=0x10000`, `CONFIG_PARTITION_TABLE_MD5=y`,
  `CONFIG_SECURE_BOOT=y`, `CONFIG_SECURE_BOOT_V2_ENABLED=y`,
  `CONFIG_SECURE_SIGNED_APPS_RSA_SCHEME=y`,
  `CONFIG_SECURE_BOOT_BUILD_SIGNED_BINARIES=n`,
  `CONFIG_SECURE_BOOT_ENABLE_AGGRESSIVE_KEY_REVOKE=n`,
  `CONFIG_SECURE_FLASH_ENC_ENABLED=y`,
  `CONFIG_SECURE_FLASH_ENCRYPTION_MODE_RELEASE=y`,
  `CONFIG_SECURE_FLASH_ENCRYPTION_AES256=y`,
  `CONFIG_SECURE_FLASH_CHECK_ENC_EN_IN_APP=y`,
  `CONFIG_SECURE_FLASH_ENCRYPT_ONLY_IMAGE_LEN_IN_APP_PART=y`,
  `CONFIG_SECURE_DISABLE_ROM_DL_MODE=y`, `CONFIG_NVS_ENCRYPTION=y`,
  `CONFIG_NVS_SEC_KEY_PROTECT_USING_FLASH_ENC=y`, and
  `CONFIG_BOOTLOADER_APP_ANTI_ROLLBACK=n`), reject any insecure or development
  security flags, convert app ELFs with IDF-equivalent `esptool.py elf2image
  --secure-pad-v2` (64 KiB MMU-page padding), generate the secure partition
  table at `0x10000` via `gen_esp32part.py --secure v2`, and verify alignment,
  4 KiB signature-sector headroom, zero remote-control mark on the node, and
  zero `/nix/store` or `$NIX_BUILD_TOP` leaks. Signing stays offline outside Nix.

### Where an image comes from

- An update is the file `TENDER/UPDATE.BIN` on the card's FAT16 or FAT32
  volume. File names are 8.3 (External evidence). The updater reads the file
  and writes nothing to the card.
- Once the node can download images, it writes a download to that file.

### Versions

- A version is `MAJOR.MINOR.PATCH`, three decimal numbers of at most five
  digits each. Versions are ordered by the first number that differs. Each
  image distributed as an update has a version above every earlier one. Images
  built between releases share the last release's version.
- NVS namespace `tender` holds `ver_floor`, the highest version that has run
  on this board.
  - The node raises it to its own version, on main, as soon as NVS is
    initialised and before it reads the seed, so the floor rises before seed
    setup or anything else writes.
  - With no `ver_floor` stored, the floor is `0.0.0`.
  - A node below the floor halts, names both versions, and writes no state.
    From that halt a person can still ask for an update, which erases only
    `otadata`.
  - A node halts with the reason, as it does for the seed (spec 03), if it
    cannot read the floor for any reason other than its absence, or cannot
    raise it.
  - Neither halt has a Wi-Fi button, because setup would restart into the
    same halt.

  These rules apply to an image flashed over USB as much as to one installed
  from the card: no node runs older code against state that a newer node
  wrote.
- The updater reads the floor and writes no NVS value. If it cannot read the
  floor, it installs nothing and says why. It installs an image at or above
  the floor when the node's slot holds no `tender-fw-node` image that verifies, or
  holds one of a lower version. An image with the same version as the
  installed node is not installed again. Anything else that verifies in the
  slot counts as no node, such as the UI-only image or an image flashed over
  USB without a description of its own.
- Nothing on the board lowers the floor. If a node below the floor must run,
  for example when a release turns out to be broken, the maintainer lowers
  `ver_floor` by hand over USB and accepts that the older node reads what the
  newer one wrote.

### The update

- On the node, a person taps Update on the menu screen or the halted screen
  (spec 01). With an owner PIN set, the menu's button asks for it first; the
  halted screen's does not, because an update is how a board that cannot start
  is repaired, and only a signed image at or above the floor is installed
  (spec 07). Main then does these steps in order:
  1. clears the count of boot restarts, as Join does (spec 00);
  2. erases `otadata`;
  3. stops the node if it runs: it drains what is in flight, as a halt does,
     and then calls Tender's `Wallet::stop` (spec 00);
  4. restarts.

  The bootloader then boots the updater. Every step that can fail comes before
  the stop, so the screen answers a failure and a running node keeps running.
  Nothing after the stop relies on the result of `stop` (Failure modes). The
  running node reads nothing from `otadata`.
- After main signals the running node to stop and wakes its loop:
  - Main refuses further UI requests without forwarding them, and ignores a
    duplicate Update.
  - Main checks a 100 s stop cap between loop steps. If the node has not
    exited within 100 s (for example, an in-flight `new_address` or
    `Wallet::stop` stalled on VSS), main logs a warning and restarts directly
    into the updater without joining (Failure modes).
  - On an update stop, the node's thread forgets its tokio runtime. The board
    resets immediately afterwards, and background wallet shutdown may still
    be running on that runtime.

  The 100 s cap, a worst-case 20 s Wi-Fi scan queued before Update, a 5 s
  `keep_up` rejoin, and 5 s of margin together match spec 01's 130 s wait. A
  second rejoin right at 100 s can still push the restart briefly past 130 s.
- The updater, on every boot:
  1. reads the floor, and reads whether the node's slot holds an image that
     verifies and that image's project and version;
  2. mounts the card and checks the update file (Images), reading the image's
     header and description from the same pass that hashes the image;
  3. if there is no file, the file fails a check, or the updater need not
     install it: says why, on the screen for 30 s if it has a screen, then
     goes back to the node. To go back, it selects the slot and restarts if
     the slot's image verifies, whatever it holds, and was not given up on
     (Rollback). Otherwise it keeps showing why and waits (Recovery);
  4. otherwise shows the installed node's version, the file's version, and
     the SHA-256 of the file's image, and waits for a tap. Install continues
     the update. Cancel goes back to the node, as step 3 does after its 30 s.
     - When the node's slot holds a `tender-fw-node` image that verifies and was
       not given up on, no tap within 300 s of the screen coming up counts as
       Cancel. The screen shows the time left.
     - With no such node, it waits with no time limit.
     - Without a screen or a touch controller, or once every touch read has
       failed for 1 s, it says why, on the screen for 30 s if it has a screen,
       and goes back as if cancelled;
  5. erases `otadata`, unless every physical byte reads `0xFF` via
     `esp_partition_read_raw` (raw read avoids decrypting erased flash under
     Flash Encryption);
  6. erases the node's slot as far as the image reaches;
  7. writes every sector after the first 4 KiB sector (which holds the image's
     header) in 8 KiB sub-chunks with a 1 ms FreeRTOS scheduler yield between
     sub-chunks (keeping encrypted writes below the idle task watchdog) from
     the copy buffered in PSRAM during step 2, keeping that first sector in
     RAM; if RAM could not hold the image, reads it from the card again;
  8. hashes the kept sector followed by the rest of the image read back from
     flash, up to the image's length. It compares that hash with the signed
     SHA-256, and runs checks 3 to 5 again on the kept sector, which holds
     the header and the description. On any failure it stops, and the slot is
     still without its first sector;
  9. writes the kept sector;
  10. selects `ota_0`, which runs ESP-IDF's image verification first, and
      restarts.
- The wait in step 4 has a limit because the node's Update erases `otadata`.
  Every boot after that starts in the updater until something selects the
  node's slot. Without a limit, any reset after Update, a power cut included,
  would leave an unattended board on the confirm screen for good, offline and
  not watching its channels. Once the 1440-block delay on a revoked
  commitment's output runs out, the peer can spend that output first (spec 00).
  - With the limit, such a boot reaches its node at most 300 s later than it
    would have.
  - The 300 s gives time to read 64 hex digits, shown as 16 groups of four,
    and compare them with a copy kept at hand.
  - A person who runs out of time taps Update on the node again.
  - A touch does not restart the limit, so a panel that reports touches by
    itself cannot hold the board there.
  - With no node to go back to, a limit would save nothing.
- The screen labels the hash as the image's hash. It covers the bytes after
  the file's 7,872-byte header, so `sha256sum UPDATE.BIN` gives a different
  value. It is the hash that the signature covers and that step 8 checks the
  slot against, so the installed image is the image whose hash was shown.
  `just sign-update` prints it in the screen's groups. A matching hash ties
  the image to source only for someone who rebuilt those bytes; to anyone else
  it shows that this is the image that was signed. An image that
  `espflash save-image` writes from an ELF carries values in its header from
  the bootloader and from `save-image`'s flags, so a rebuild matches only with
  the bootloader and flags that the release was built with (External evidence,
  Open questions).
- The screen shows the current step, how far the write has gone, and, if the
  update stopped, why.
- No step writes an NVS value, the card, or the updater's slot.

### Rollback

- ESP-IDF's rollback is on. It burns no eFuse. An image that the updater
  selects, whether newly installed or gone back to, gets one boot to mark
  itself valid. If the board resets before the image does so, the bootloader
  gives up on it and boots the updater, on that boot and every boot after. The
  updater does not select the image again. It says the node did not start, and
  waits for a newer image or for USB.
- The node marks itself valid, on main, after it has passed the floor check
  and its UI has sent the panel its first frame, before Wi-Fi or a setup
  screen. After an update is installed the old node is gone, so giving up on a
  good new node strands the board until a newer image comes. Waiting for Wi-Fi
  would strand the board on a network outage during the first boot, because
  boot restarts (spec 00) count as resets. A mark at the first frame needs
  nothing but the board.
- A node that marked itself valid and then fails halts, and the halted
  screen's Update button installs a fixed image. A panic is the exception: it
  resets the board without counting as one of the boot's restarts (spec 00),
  so a node that panics on every boot never reaches that screen (Open
  questions).
- A node whose screen does not come up runs without one (spec 01) and stays
  unmarked, so the bootloader gives up on it at its next reset. Rollback
  cannot tell a broken panel from an image that breaks the panel.
- An image that is already valid, or that the bootloader booted without a
  selection, has nothing to mark. An image that cannot mark itself logs why
  and continues. The UI-only image also marks itself at its first frame. An
  image built before images marked themselves would get its one boot and no
  more, so a board moves to this partition table by flashing a node that marks
  itself.

### The release bundle

- `just release-bundle <update_key> [out] [sign_key]` builds the node and an
  updater that trusts `update_key` (a DER public key, which must exist), and
  writes what a blank board is flashed with into `out`
  (default `target/release-bundle`):

  | File                    | Offset                     |
  |-------------------------|----------------------------|
  | `bootloader.bin`        | `0x2000`                   |
  | `partition-table.bin`   | `0x8000`                   |
  | `otadata-node.bin`      | `otadata`                  |
  | `tender-fw-updater.bin` | `updater`                  |
  | `tender-fw-node.bin`    | `node`                     |
  | `manifest.json`         | not flashed                |
  | `UPDATE.BIN`            | not flashed; for the card |

  Partition offsets come from `platforms/esp32p4/partitions.csv`. The bundle
  holds no configuration and nothing for `nvs`. `config` is encoded and written
  per board (spec 00, Config partition).
- `otadata-node.bin` is 8,192 bytes that select `ota_0`, so that a board
  flashed with the bundle boots the node and not the updater in `factory`. Its
  first 32 bytes are ESP-IDF's `esp_ota_select_entry_t`, little-endian:
  `ota_seq` = 1 (bytes 0–3), `seq_label` all `0xFF` (4–23), `ota_state` =
  `0xFFFFFFFF`, undefined (24–27), and the CRC-32 of `ota_seq` (28–31). Every
  other byte is `0xFF`. An undefined state boots with no rollback: a node
  flashed this way is not given up on if it never marks itself valid.
- `UPDATE.BIN` (Images) is written only when `sign_key` is given, and its
  signature is checked against `update_key`. The release key is not used here:
  the recipe builds with cargo (Images).
- `manifest.json`, schema version 1, is one object:
  - `schema_version` (1), `project` (`tender-firmware`), `version` (the
    workspace's), `git_rev` (the 40 hex digits of `HEAD`, which does not record
    uncommitted changes);
  - `chip`, `flash_mode`, `flash_freq`, `flash_size`;
  - `config_partition`: `offset`, `size`, `format_version`;
  - `images`, the five flashed files in the table's order: `id`, `file`,
    `offset` (a `0x` string), `size`, `sha256`, and `fingerprint`, the SHA-256
    in the confirm screen's four lines of four groups;
  - `update_bin`: `null`, or `file`, `size`, `sha256`, `node_sha256` and
    `node_fingerprint`.
- `scripts/release-bundle.py verify --dir <out> [--update-key <der>]` checks
  every listed file's size, SHA-256 and fingerprint, the `otadata` entry, that
  the node is an app image without the remote-control mark (spec 05), that
  `UPDATE.BIN` carries that node, and, with a key, its signature. The manifest
  is not signed: matching it shows only that the files are intact. The
  signature in `UPDATE.BIN` covers the node alone.
- `scripts/release-bundle.py assemble --fused` and `verify --fused` operate on
  offline-signed fused Release artifacts: `manifest.json` records
  `"profile": "fused"`, `"partition_table_offset": "0x10000"`, and
  `config_partition.format_version` 2, omits `otadata-node.bin` (and fails if a
  stale one is present), enforces 4 KiB alignment and partition bounds, verifies
  each of the 3 distinct RSA-3072 public keys separately via `espsecure.py
  verify_signature --version 2` on `bootloader.bin` and
  `tender-fw-updater-fused.bin` (and the active RSA key on
  `tender-fw-node-fused.bin`), and accepts 1 to 3 distinct SLH-DSA public keys
  when verifying `UPDATE.BIN`.
- `scripts/release-bundle.py strip-verify` checks a fused `UPDATE.BIN` against
  an unsigned reproducible Nix `tender-fw-node-fused.bin`: it verifies both the
  SLH-DSA signature (against 1 to 3 distinct update public keys) and the
  RSA-3072 Secure Boot v2 signature, strips the 7,872-byte `TENDERUP` header
  and trailing 4,096-byte Secure Boot v2 signature sector, and fails unless the
  stripped body matches the unsigned Nix binary bit-for-bit.

### Fused factory provisioning and USB refusal gates

- Maintainer-only factory provisioning lives in the opt-in local CLI
  `scripts/provision-fused.py` (never wired into `just` flash recipes and
  containing zero `espefuse` write commands):
  - `init-keys` creates offline RSA-3072 (3 keys matching `DIGEST0..2`),
    SLH-DSA-SHA2-128s (primary plus 1 or 2 backups), and Ed25519 config keys
    with `0600` permissions in a `0700` directory, refusing to overwrite
    existing files.
  - `build-batch` refuses `regtest` (allowing only `mutinynet` or `bitcoin`),
    accepts an optional `--support-email` (validated against spec 00's 64-byte
    ASCII email rules, rejected alongside `--node-dir`, and passed as
    `supportEmail` to `mkFusedNode`), builds or ingests unsigned fused Nix
    outputs (requiring identical bootloaders from node and updater builds),
    signs `bootloader.bin` and
    `tender-fw-updater-fused.bin` with all 3 RSA-3072 keys and
    `tender-fw-node-fused.bin` with the primary key, verifies each RSA key
    separately, encodes signed v2 `config.bin`, runs `release-bundle.py
    assemble --fused` and `strip-verify`, and writes `batch.json`.
  - `flash-unit` requires `--i-understand-efuses-are-permanent`, verifies
    `batch.json` SHA-256 parity, runs a read-only pre-burn chip gate
    (`espefuse.py summary --format json` + `esptool.py --no-stub
    get_security_info`: exact wafer revision v1.3, `SECURE_BOOT_EN=0`,
    `DIS_DOWNLOAD_MODE=0`, `ENABLE_SECURITY_DOWNLOAD=0`,
    `SPI_BOOT_CRYPT_CNT=0`, `Flags=0x0`, and all six key blocks `BLOCK_KEY0..5`
    unused/zero/readable/writeable), flashes plaintext signed regions with
    `--flash_mode keep --flash_freq keep --flash_size keep --after no_reset`,
    erases `nvs_keys`, `nvs`, `freshness`, and `otadata` under `--before
    no_reset --after no_reset`, and reads back every written and erased region
    with `read_flash` (verifying exact SHA-256 parity and `0xFF` erasure)
    BEFORE issuing `hard_reset`.
  - After `hard_reset`, `flash-unit` monitors UART through Boots 1 to 3:
    1. Boot 1 (factory `updater`, selected because `otadata` is erased):
       confirms `Secure boot permanently enabled` and `Flash encryption
       completed`.
    2. Boot 2 (`updater` in Release mode): confirms `Flash encryption mode is
       RELEASE`, `tender-fw updater`, and `not installed: reading the card`,
       proving the encrypted updater verifies and selects `ota_0`.
    3. Boot 3 (`node` in Release mode): confirms `Flash encryption mode is
       RELEASE` and `marked this image valid`, proving `pass_trial` committed
       `otadata`.
    4. Boot 4 (manual maintainer step): power-cycle the unit once and confirm
       the Welcome screen appears directly without falling back to `updater`.
- To prevent accidental USB writes or NVS erasures against a factory-locked
  till (especially if any board exposes Security Download Mode), every unfused
  USB flash path refuses fused boards before writing a single byte:
  - The WebSerial flasher (`web/lib/security.mjs`, invoked by `web/app.mjs`
    after the chip-name check and before `writeFlash`) calls
    `loader.getSecurityInfo()`, fails closed on errors or null/malformed
    payloads, and refuses any board with `SECURE_BOOT_EN`,
    `SECURE_DOWNLOAD_ENABLE`, `(flags & 1) !== 0`, `(flags & 4) !== 0`, or
    `flashCryptCnt !== 0` with plain-English guidance to use a microSD update
    instead. `web/index.html` states the flasher is for DIY boards only.
  - `scripts/check-unfused-board.py` (invoked by `just` recipes `flash-config`,
    `flash-prebuilt`, `_flash-regtest`, `flash-updater`, `erase-partition`, and
    `flash-ui`, covering `flash`, `flash-fast`, `flash-remote`, `flash-regtest`,
    `flash-regtest-fast`, `run`, `run-updater`, `run-ui`, and `dump`) probes
    `esptool.py --chip esp32p4 --port <port> --no-stub --after no_reset
    get_security_info` and fails closed on missing/malformed fields, Secure
    Boot, Flash Encryption, non-zero `SPI_BOOT_CRYPT_CNT`, or non-zero `Flags`.
- `scripts/guard.sh` bans eFuse write commands and API calls everywhere,
  restricts declarative eFuse Kconfig options to
  `platforms/esp32p4/sdkconfig.fused`, rejects insecure/development flags in
  that overlay, and verifies default/dev configs and `justfile` never reference
  the fused profile.

### Recovery

- An updater that has no image that verifies and no file it can install shows
  why, names the file it looks for, and waits. It reads the card again at its
  next boot: a person inserts a card and resets or powers the board.
- The maintainer recovers any board over USB. `just flash` writes a node at
  or above the floor, and the configuration, and leaves NVS as it is.
  `just flash-updater` writes the updater. Neither clears `otadata`, so after
  the bootloader has given up on a node, the maintainer erases that partition
  too. `just flash-prebuilt` overwrites `otadata` with an entry that selects the
  node, so it needs no erase. A board whose updater slot is lost still boots a
  node that verifies.

## Failure modes

The board always comes up in an image that verified, or in the updater, given
a bootloader built with ESP-IDF v5.5.3 or later (below). This table covers
each point where a reset can come:

| Reset during | `otadata` | Node's slot | The board comes up in |
|---|---|---|---|
| the node's erase of `otadata` | erased, or one copy left | old node | the updater, or the old node |
| the node's `stop` | erased | old node | the updater |
| the updater's checks, or its wait for a tap | erased, given up on, or selecting a slot that fails to verify | old node, or an image that fails | the updater, which checks again |
| the updater's erase of `otadata` | erased, or one copy left | old node, or an image that fails | the updater, which checks again |
| the slot's erase | erased | partly erased | the updater, which asks again |
| the write, the read-back | erased | first sector erased: no image | the updater, which asks again |
| the first sector's write | erased | no image, or the new one | the updater, which asks again or selects it |
| `otadata`'s write | written or not | new image | the new node, or the updater, which selects it |
| after the restart, before the bootloader starts the node | selects `ota_0`, or erased | new image | the new node, or the updater, which selects it |
| the node's start, before it marks itself valid | given up on | new image, or the old node gone back to | the updater, which does not select it (Open questions) |
| the mark's write | valid, or erased | new image | the new node, or the updater, which selects it |
| after the mark | valid | new image | the new node |

- **Bootloader validation:** the bootloader boots an app slot only after it
  checks the image's chip, revision, segments, checksum, and appended SHA-256,
  on every boot, and falls back to the factory slot from an OTA slot that
  fails. An attached JTAG debugger makes it skip the SHA-256 (External
  evidence); the board has no JTAG debugger on its USB port.
- **Pre-v5.5.3 bootloader cache bug:** a bootloader built with ESP-IDF before
  v5.5.3 can read a slot's bytes from a cache line holding another flash
  page's bytes, making fallback from a failing slot unreliable (External
  evidence). An update never writes the bootloader: a board keeps the one its
  last USB flash wrote. On such a board, the update's own writes still come up
  in the updater or the new node because `otadata` is erased while the node's
  slot is incomplete, but rows where `otadata` selects a failing slot may boot
  nothing until USB.
- **Card modified between reads (or RAM corruption before write):** fails
  step 8. The slot is left without its first sector, as a reset during the
  write leaves it.
- **Card removed during an update:** before step 2 finishes, or at any point
  before step 7 finishes on the unbuffered fallback, leaves the slot as a reset
  would at that point and shows the read error. Once step 2 has buffered the
  image in PSRAM, `Install::run` does not reopen the card and completes without
  it.
- **Read, erase, or write failure:** stops the update where it is. The updater
  shows the error and waits; its next boot starts again at step 1.
- **Reset between step 5 and step 6:** step 5 forgets that a node was given up
  on. If a reset comes before step 6 and the card is then removed, the updater
  selects that node once more, and the bootloader gives up on it again.
- **Crash before mark vs panic after mark:** the bootloader gives up on a new
  node that crashes before marking itself valid. A new node that panics on
  every boot after the mark loops in itself (Open questions).
- **Partial `otadata` erase on node Update:** may leave one valid copy (which
  the bootloader still reads) or none. The screen shows the error and the node
  keeps running; its next reset of any kind (including a Join restart) may
  come up in the updater.
- **Update while halt is stopping the node (spec 00):** restarts at once
  without waiting for the rest of the stop.
- **Stalled `stop`:** a node whose `stop` does not finish is a node reset at
  that point, which every node must survive (spec 00, Failure modes). Main
  enforces a 100 s stop cap and, past it, restarts directly into the updater
  without joining. Tender's `Wallet::stop` delegates to ldk-node's `stop`,
  which returns success even when the final ChannelManager write timed out
  after 30 s (External evidence), so nothing in the update relies on it.

## Boundaries & constraints

Owns: the partition table, the update file's format and checks, the version
floor, the updater app, the order of the update's writes, and the release
bundle.

Does not own:
- the bootloader, which ESP-IDF builds and `just flash` writes;
- the restart count and the 480 s deadline (spec 00), which the updater
  neither reads nor runs;
- the seed and the Wi-Fi credentials (specs 02, 03), which it never reads;
- the card's other files;
- the SD driver's setup, which it shares with whatever else uses the card.

Interfaces and isolation:
- The node asks main for the update across spec 01's boundary, as it does for
  Join. Every flash write, `otadata` and `ver_floor` included, runs on main,
  whose stack is in internal RAM (spec 00, Boundaries & constraints).
- The updater is a package of its own, without ESP-Hosted, so the C6 plays no
  part in it and the card has the SDMMC host to itself.

Threat model and assumptions:
- The card's file may be anything, written by anyone with the card in hand.
  On unfused hardware, anyone with the board's USB port can flash any image and
  read NVS, the seed included (spec 03, Boundaries & constraints). On fused
  hardware (`--features fused`), Secure Boot v2, Release-mode Flash Encryption,
  and disabled JTAG/ROM download mode block USB/JTAG flashing and flash readout;
  the updater and node check Secure Boot v2 and Release-mode Flash Encryption
  read-only at startup (logging JTAG and ROM download eFuses) and refuse to
  boot on unfused silicon (and halt on unfused builds too if reading eFuses
  fails).
- The signature protects the node's slot from any image that none of the
  embedded SLH-DSA-SHA2-128s keys signed and from corruption on or en route to
  the card. With the NVS floor, it protects against installing a signed image
  older than one that ran. Because the `factory` updater is immutable across
  microSD updates, `CONFIG_BOOTLOADER_APP_ANTI_ROLLBACK` stays off: because NVS
  page headers and entry bitmaps are plaintext and unauthenticated, an attacker
  with an external SPI-flash clip needs only a single dump of current flash to
  mark `ver_floor` erased (though downgrading the node also requires clearing
  or corrupting the installed-version check in `ota_0`). It also does not
  protect against a broken signed image or a stolen signing key.

Constraints:
- Flash is 16 MiB. On the unfused partition table, `nvs` is at `0x9000`,
  `0x6000` long, and never moved; the fused release profile uses a separate
  partition table that places `nvs_keys` and encrypted `nvs` at higher offsets
  after the larger signed bootloader.
- Default/unfused sdkconfig files must never enable secure boot, flash
  encryption, NVS encryption, anti-rollback, the bootloader's factory-reset pin
  (whose default list erases `nvs`), or skipping image validation at boot
  (External evidence). Fused eFuse options belong exclusively to the dedicated
  opt-in fused release profile and never enter default builds or flash recipes.
- The updater builds from the node's sdkconfig defaults, so the bootloader
  built with either has the same rollback, chip-revision (v1.x), and
  flash-execution (`CONFIG_SPIRAM_XIP_FROM_PSRAM=n`, spec 00) settings. It
  raises `CONFIG_SPI_FLASH_ERASE_YIELD_DURATION_MS` to 500 ms (leaving the node
  at ESP-IDF's 20 ms default), keeping worst-case consecutive erase wait below
  the 5 s task watchdog (`500 ms + 200 ms` idle + `4,100 ms` generic block
  erase = 4.8 s) while cutting yield sleeps during a 9+ MiB slot erase and
  RAM-backed write.
- An update's image is at most the size of the node's slot, checked before
  anything is erased.
- The card is on SDMMC slot 0 and ESP-Hosted on slot 1 of the same host. A
  node that reads or writes the card frees only its own slot, never the host
  (External evidence).
- Card power: on-chip LDO channel 4 is on for the card's IO, and GPIO45 is low
  or undriven (External evidence).

## External evidence

### ESP-IDF v5.5.6

- **Boot selection and fallback:** with no `otadata` partition or both copies
  erased/invalid, the bootloader boots `factory`. Otherwise the higher valid
  sequence selects OTA slot `(seq - 1) % app_count`. Loading works back from
  the selected index to `factory`, then forward through OTA slots, and resets
  if none loads. Checked 2026-12-11: ESP-IDF v5.5.6
  `components/bootloader_support/src/bootloader_utility.c:376-467`, `:576-627`,
  `bootloader_common_loader.c:80-88`.
- **Stale-cache fallback fix (v5.5.3+):** before v5.5.3,
  `bootloader_flash_read_allow_decrypt` mapped each page at `FLASH_READ_VADDR`
  but invalidated cache at `FLASH_MMAP_VADDR` (ESP-IDF v5.5.2
  `bootloader_flash.c:522`), causing fallback reads to see stale bytes from
  another flash page (inferred from the code and reproduced on board with
  v5.5.2; fixed in commit `3d2dda8e72`, first released in v5.5.3, present in
  v5.5.6 at
  `components/bootloader_support/bootloader_flash/src/bootloader_flash.c:526`,
  verified on board with v5.5.6). Checked 2026-12-11.
- **Boot-time image checks:** `bootloader_load_image` validates magic, chip
  id, revision range, segments, checksum, and appended SHA-256 (when
  `hash_appended` is set) unless `CONFIG_BOOTLOADER_SKIP_VALIDATE_ALWAYS` or
  `_ON_POWER_ON` is set; an attached JTAG debugger skips the SHA-256. Checked
  2026-12-11: ESP-IDF v5.5.6
  `components/bootloader_support/src/esp_image_format.c:178`, `:238`,
  `:335-345`, `:397-407`, `:573`, `:1209-1225`,
  `bootloader_common_loader.c:126-151`, `bootloader_utility.c:591-602`.
- **`otadata`, rollback, and eFuse options:** `otadata` is two 4 KiB sectors,
  each a 32-byte entry (sequence, label, state, CRC-32 of sequence alone); the
  bootloader rewrites an entry by erasing its sector, then writing it.
  `CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE` (off by default, no eFuse) advances
  NEW -> PENDING_VERIFY -> ABORTED (invalid) unless the app calls
  `esp_ota_mark_app_valid_cancel_rollback`. `CONFIG_BOOTLOADER_APP_ANTI_ROLLBACK`
  burns `secure_version` into 16 eFuse bits by default and expects `ota_0` and
  `ota_1` without `factory`. `CONFIG_BOOTLOADER_FACTORY_RESET` erases `nvs` by
  default. Secure boot and flash encryption program eFuses on first boot.
  Checked 2026-12-07: ESP-IDF v5.5.2
  `components/bootloader_support/include/esp_flash_partitions.h:76-83`,
  `components/bootloader/Kconfig.app_rollback`, `Kconfig.projbuild:148-211`,
  `bootloader_utility.c:310-350`, `:394-403`, `:443-455`, `:633-775`,
  `bootloader_start.c:90-111`.
- **`otadata` entry:** `esp_ota_select_entry_t` is `uint32_t ota_seq`,
  `uint8_t seq_label[20]`, `uint32_t ota_state`, `uint32_t crc` (of `ota_seq`
  only). The bootloader takes an entry whose sequence is not `0xFFFFFFFF`,
  whose state is neither invalid nor aborted, and whose CRC is
  `esp_rom_crc32_le(UINT32_MAX, &ota_seq, 4)`; `otatool.py` computes it as
  `binascii.crc32(seq, 0xFFFFFFFF)`. Checked 2026-12-30: ESP-IDF v5.5.6
  `components/bootloader_support/include/esp_flash_partitions.h:78-83`,
  `components/bootloader_support/src/bootloader_common_loader.c:75-88`,
  `components/app_update/otatool.py:167-169`.
- **Image and `esp_app_desc_t` format:** 24-byte header (magic `0xE9`, at most
  16 segments, chip id `0x0012` for P4, revision range, `hash_appended`),
  8-byte segment headers, and 256-byte `esp_app_desc_t` (magic `0xABCD5432`,
  `secure_version`, 32-byte version and project name) at the start of the
  first segment (defaulting to ESP-IDF's `PROJECT_VER`/`PROJECT_NAME` unless
  defined by the app via `esp_app_desc!`). Checked 2026-12-07: ESP-IDF v5.5.2
  `components/bootloader_support/include/esp_app_format.h:19-122`,
  `components/esp_app_format/include/esp_app_desc.h:21-45`; `esp-idf-sys`
  0.38.1 `src/app_desc.rs`.
- **`esp_ota_ops`:** `esp_ota_begin` accepts only `ota_N` and refuses the
  running partition. `esp_ota_set_boot_partition` verifies the image first,
  erases `otadata` for `factory`, and writes a NEW entry for OTA slots with
  rollback on. `esp_ota_mark_app_valid_cancel_rollback` fails on `factory`.
  `esp_partition_get_sha256` returns the appended digest after rehashing the
  slot (the hash of all but the last 32 bytes), not the whole-image hash that
  the signature covers. Checked 2026-12-07: ESP-IDF v5.5.2 `components/app_update/esp_ota_ops.c:154-171`,
  `:600-635`, `:904-950`, `bootloader_common.c:143-171`.
- **SPI flash erase and write yield:** `CONFIG_SPI_FLASH_YIELD_DURING_ERASE`
  (default `y`) checks before each erase (`esp_flash_api.c:715-720`) and write
  chunk (`esp_flash_api.c:1155-1160`) whether time since the last yield exceeds
  `CONFIG_SPI_FLASH_ERASE_YIELD_DURATION_MS` (default 20 ms), resetting the
  counter if cache was enabled for at least
  `CONFIG_SPI_FLASH_ERASE_YIELD_TICKS` ticks between operations, and sleeps that
  many ticks when exceeded. At `CONFIG_FREERTOS_HZ = 1000`, the updater sets
  `CONFIG_SPI_FLASH_ERASE_YIELD_TICKS = 10` so it yields up to 10 ms (at least
  9 ms, `spi_flash_os_func_app.c:340`) and keeps its 10 ms reset threshold
  (`:570-572`) across 9+ MiB slot erases/writes; the node keeps the default `1`
  (1 ms yield and reset threshold for short NVS writes). The generic flash
  driver allows `200 ms` idle wait plus `4,100 ms` per block erase
  (`spi_flash_chip_generic.c:64,67,248`), writes check yield once per 8 KiB
  chunk (`esp_flash_api.c:1155`, each 256 B page program carrying a `500 ms`
  timeout at `:68` while typical page program time is sub-millisecond), and
  `CONFIG_ESP_TASK_WDT_TIMEOUT_S` defaults to 5 s. Checked 2026-12-30: ESP-IDF
  v5.5.6 `components/spi_flash/Kconfig:318-344`,
  `components/spi_flash/spi_flash_os_func_app.c:47-55`, `:564-578`,
  `components/spi_flash/esp_flash_api.c:715-720`, `:1155-1160`,
  `components/spi_flash/spi_flash_chip_generic.c:64-68`, `:248`,
  `components/esp_system/Kconfig:509-516`.
- **PSRAM malloc:** `CONFIG_SPIRAM_USE_MALLOC` (default `y`) routes
  allocations above `CONFIG_SPIRAM_MALLOC_ALWAYSINTERNAL` (default 16,384 B)
  to external PSRAM. Checked 2026-12-29: ESP-IDF v5.5.6
  `components/esp_psram/Kconfig.spiram.common:62-107`,
  `components/esp_psram/system_layer/esp_psram.c:140-141`.
- **Flash encryption, raw partition reads, and eFuse mode detection:** under
  hardware Flash Encryption, `esp_partition_read` decrypts erased `0xFF` bytes
  into pseudorandom ciphertext, whereas `esp_partition_read_raw` reads physical
  flash bytes directly (`components/esp_partition/partition_target.c:91`).
  Encrypted flash writes require 16-byte offset and length alignment (AES-XTS
  block size). On ESP32-P4 (`SOC_EFUSE_DIS_DOWNLOAD_MSPI=1`),
  `esp_get_flash_encryption_mode` reports `ESP_FLASH_ENC_MODE_RELEASE` iff
  `SPI_BOOT_CRYPT_CNT` has an odd popcount, is write-protected or saturated
  (3 bits set), and both `DIS_DOWNLOAD_MANUAL_ENCRYPT` and
  `SPI_DOWNLOAD_MSPI_DIS` are burned (`components/bootloader_support/src/flash_encrypt.c:114-168`,
  `components/soc/esp32p4/include/soc/soc_caps.h:693`). Checked 2027-01-01:
  ESP-IDF v5.5.6.
- **Secure Boot v2 unsigned padding and `write_flash` header preservation:**
  under `CONFIG_SECURE_BOOT_V2_ENABLED` with
  `CONFIG_SECURE_BOOT_BUILD_SIGNED_BINARIES=n`, ESP-IDF passes
  `--pad-to-size 4KB` for `bootloader.bin` and `--secure-pad-v2` (64 KiB MMU
  page padding) for app images, and sets `ESPFLASHSIZE=keep` so flashing does
  not rewrite signed headers (`components/esptool_py/project_include.cmake:42-90`).
  `espsecure.py` v4.9.0 `sign_data --version 2` accepts multiple keys on one
  `--keyfile` flag and appends a 4,096-byte signature sector (up to 3 signature
  blocks); `verify_signature --version 2` succeeds if a key matches any single
  block, so each of the 3 expected keys must be verified separately.
  `esptool.py` v4.9.0 `write_flash` calls `_update_image_flash_params` whenever
  the target chip is unfused unless `--flash_mode keep --flash_freq keep
  --flash_size keep` are passed. Checked 2027-01-01: ESP-IDF v5.5.6 and
  `esptool` 4.9.0.
- **WebSerial `esptool-js` security info payload:** `loader.getSecurityInfo()`
  returns `{ flags, flashCryptCnt, keyPurposes, chipId, apiVersion, parsedFlags }`
  with `SECURITY_INFO_FLAG_MAP` defining `SECURE_BOOT_EN = 1` and
  `SECURE_DOWNLOAD_ENABLE = 4`. Checked 2027-01-01:
  `web/vendor/esptool-js/bundle.js`.
- **NVS, FAT, and SDMMC:** NVS page load erases entries left half-written by a
  reset, so a reader of NVS may still write it
  (`components/nvs_flash/src/nvs_page.cpp:566`, `:660-740`). FAT long names
  are off (`CONFIG_FATFS_LFN_NONE`) and exFAT is compiled out
  (`components/fatfs/Kconfig:10-23`, `ffconf.h:282`). `sdmmc_host_init`
  returns success if already initialised; `sdmmc_host_deinit` stops both slots
  (`components/esp_driver_sdmmc/src/sdmmc_host.c:496-501`, `:906-937`).
  Checked 2026-12-07: ESP-IDF v5.5.2.

### esp-idf-svc 0.53.0, esp-idf-hal 0.47.0, and esp-idf-sys 0.38.1

- `EspOta` writes only the next OTA slot and does not wrap `esp_image_verify`
  or `esp_partition_get_sha256`; `EspPartition` wraps raw read/write/erase.
  Every `EspPartition` constructor (`find_first` included) is `unsafe` to
  prevent aliasing; `find_first` returns `Ok(None)` or `Ok(Some)`, never
  `Err`. Checked 2026-12-20: `esp-idf-svc` 0.53.0 `src/ota.rs:541-561`,
  `src/partition.rs:196-553`.
- `SdMmcHostDriver` calls `sdmmc_host_deinit` on drop. Checked 2026-12-07:
  `esp-idf-hal` 0.47.0 `src/sd/mmc.rs:501-537`.
- `esp-idf-sys` reads components and sdkconfig defaults from
  `ESP_IDF_SYS_ROOT_CRATE`, resolving the workspace from the target directory's
  parent unless `CARGO_WORKSPACE_DIR` is set, and silently skips missing
  defaults files. Checked 2026-12-11: `esp-idf-sys` 0.38.1
  `build/config.rs:103-133`, `build/native/cargo_driver.rs:408-430`; `embuild`
  0.33.7 `src/cargo.rs:432-457`.

### espflash 4.7.0

- Writes the bootloader at `0x2000` on P4, the partition table at
  `--partition-table-offset` (defaulting to the lowest partition offset less
  `0x1000`), and the app into `--target-app-partition` (else `factory`, else
  first app partition). Erases only written sectors, never `nvs` or `otadata`
  without `--erase-parts` / `--erase-data-parts`. Refuses oversized tables,
  `otadata != 0x2000`, and app offsets not 64 KiB-aligned (ESP-IDF requires
  4 KiB-aligned app sizes without secure boot). Always sets `hash_appended`,
  defaults `--min-chip-rev` to 0 (ignoring sdkconfig, so nothing on a v1.x
  board refuses an image for v3.x), and `save-image` writes the same bytes as
  `flash`. Checked 2026-12-07: `espflash` v4.4.0
  `espflash/src/image_format/idf.rs:319-408`, `:591-672`, `target/mod.rs:332`,
  `cli/mod.rs:172-284`, `:764-773`; `esp-idf-part` 0.6.0 `src/lib.rs:262-345`;
  ESP-IDF `gen_esp32part.py:118-131`.
- Builds the app's image header from `bootloader.bin`'s header, overwriting
  flash mode (when given), flash size (always), and flash frequency (always).
  Without `--flash-freq 80mhz`, `save-image` overwrites `bootloader.bin`'s
  `0x4f` (16 MB, 80 MHz) header byte 3 with `0x40` (40 MHz), changing the
  image's SHA-256. Checked 2026-12-17: `espflash` v4.4.0
  `espflash/src/image_format/idf.rs:361-373`, `:401-408`.
- When it builds an app image from an ELF, it writes the SHA-256 of the entire
  ELF file into the app description's `app_elf_sha256`. Checked 2026-12-31:
  `espflash` v4.7.0 `espflash/src/image_format/idf.rs:583-604`.

### ESP-Hosted 1.4.7

- Starts from a C constructor in every image that links it, running on SDMMC
  slot 1. Checked 2026-12-07: `esp_hosted` 1.4.7
  `host/esp_hosted_host_init.c:16-20`, `host/api/include/esp_hosted_config.h:151`,
  `host/port/src/sdio_wrapper.c:287-396`.

### Waveshare ESP32-P4-WIFI6-Touch-LCD-3.5

- MicroSD: 4-bit SDMMC on GPIO43 (CLK), 44 (CMD), 39–42 (D0–D3), slot 0 IOMUX
  pins; IO rail `VDDPST_5` fed by LDO channel 4 (`ESP_LDO_VO4`); power through
  a P-MOSFET whose gate is GPIO45 pulled low (on); no card-detect line. C6
  SDIO is on GPIO14–19. Waveshare's BSP and factory firmware mount the card on
  slot 0 at high speed with LDO channel 4 while ESP-Hosted runs. Checked
  2026-12-07:
  Waveshare `ESP32-P4-WIFI6-Touch-LCD-3.5` commit `3e2fcd48` schematic
  ("MicroSD Card"); `waveshare/esp32_p4_wifi6_touch_lcd_3_5` 2.0.2
  `esp32_p4_wifi6_touch_lcd_3_5.c:128-164`; `waveshare/waveshare_boards` 0.2.0
  `board_devices.yaml:43-66`.

### Tender f8eb4b5 and ldk-node 0624eff

- `ldk-node`'s `stop` signals background tasks, cancels the cancellable ones
  and waits for them with no timeout, waits up to 5 s each for four background
  tasks, then waits up to 30 s for the background processor's final ChannelManager/scorer/graph write
  (at most 50 s of timed waits, inferred). On timeout it aborts remaining
  tasks, logs, and still returns `Ok`. Tender's `Wallet::stop` ends and awaits
  its event loop (no timeout) before calling `ldk-node::stop`. Checked
  2026-12-26: Tender `f8eb4b5` `crates/node/src/lib.rs:898-926`,
  `crates/node/src/wait.rs:457-463`; `ldk-node` `0624eff` `src/lib.rs:491`,
  `:810-816`, `:948`, `:1071-1085`, `:3674-3702`, `src/runtime.rs:188-279`,
  `src/config.rs:206-209`; `rust-lightning` `b050555`
  `lightning-background-processor/src/lib.rs:1389-1424`.

### FIPS 205, OpenSSL 3.6.5, and fips205 0.5.0

- **SLH-DSA-SHA2-128s:** 7,856-byte signature, 32-byte public key, all
  primitives from SHA-256. Checked 2026-12-11: FIPS 205, §11 (Table 2) and
  §11.2.1.
- **OpenSSL 3.6.5:** generates keys (`openssl genpkey -algorithm
  SLH-DSA-SHA2-128s`) and signs raw messages (`openssl pkeyutl -sign -rawin`).
  DER public key is 50 bytes: OID `2.16.840.1.101.3.4.3.20` (128f is `.21`)
  followed by the 32-byte key. Checked 2026-12-11: `openssl
  list -signature-algorithms` and throwaway key test.
- **`fips205` 0.5.0:** no `unsafe`, no allocation, uses `sha2` 0.10, runs
  NIST ACVP `sigVer` vectors through the pure interface, no RustSec
  advisories, no stated independent audit (`slh-dsa` 0.2.0 adds ~15 KB and
  tests only the internal interface). Checked 2026-12-11: crate sources,
  READMEs, NIST vector tests, and `rustsec/advisory-db`.
- **Rejected signature alternatives:** Shor's algorithm breaks elliptic-curve
  discrete logarithms (Proos & Zalka, `arxiv.org/abs/quant-ph/0301141`).
  Unreviewed 2026 preprints claim classical subexponential ECDLP algorithms:
  `eprint.iacr.org/2026/3187` covers curves over b-bit prime fields of any
  cofactor and puts its crossover far beyond deployed curve sizes;
  `eprint.iacr.org/2026/3020` covers prime-order curves (not Ed25519). SHRINCS
  (`bitcoin/bips#2407`, 2026-12-10; `github.com/SHRINCS/shrincs-bip`
  `SHRINCS.md` and bitcoindev) uses non-standard SLH-DSA parameters (5,777 B
  signatures, 2^40 signatures per key) plus a stateful leaf path where the
  signer must maintain state, and has no published optimised implementation.
  Checked 2026-12-11.

### Rust nightly (`-Zbuild-std`)

- Building std under `-Zbuild-std` pulls crates.io dependencies pinned in
  `rust-src`'s `library/Cargo.lock`, outside the workspace `Cargo.lock`.
  Checked 2026-12-12: pinned nightly in `flake.nix`.

## Open questions

- **A reset before the mark:** power loss or reset between the bootloader
  starting a node and the node marking itself valid looks like a crash and
  strands a good node (including an old node returned to after cancel) until a
  newer image or USB. Telling a crash and an accidental reset apart requires a
  person, e.g. a Try again button on the updater's screen.
- **A panic after the mark:** a node that panics on every boot never halts, so
  it shows no Update button and only USB recovers it. An Update button on the
  starting screen, or counting panics as boot restarts, would settle this.
- **Reproducible builds:** whether the Nix build produces identical bytes
  across machines is open until a second, independent machine matches an
  image's SHA-256. The component registry can also change a published
  component's `CHECKSUMS.json`. The fixed-output derivation's hash covers it,
  so a fresh fetch then fails on a hash mismatch instead of building different
  bytes, and the commit no longer builds without a cached copy.
- **m-of-n release keys:** one key signs updates, and a signed image runs with
  the seed (spec 03), so a single key holder can take funds on any board that
  installs what it signs. Requiring m-of-n signatures would add 7,856 bytes
  per signature and bump the format byte.
- **Update time:** end-to-end update duration on the board is unmeasured
  (signature check, ~9.1 MB flash erase/write, one card read or two on fallback,
  and up to four slot hashes). Settled by timing a full update on the board.
