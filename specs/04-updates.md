# Spec 04: Updates

## Motivation

A new node image reaches the board only over USB, with `just flash` and a
computer. A board that holds funds must take a fix without one, and come
through a reset at any instruction of it: on a node whose image verified,
or on none, never on a half-written one.

ESP-IDF's answer is two app slots, ota_0 and ota_1, with rollback: the
running image writes the other slot and the bootloader switches to it. The
node's image does not fit twice. In 16 MiB of flash each slot is about
8.32 MB, 0.8 MB under the node's 9.1 MB image, with that image already built
for size, without panic messages and with secp256k1's small tables (Evidence).

The mechanism is a small updater app in the factory slot and the node in one
large ota_0 slot. The node hands over by erasing the bootloader's selection
and restarting. The updater checks a signed image on the microSD card,
rewrites the node's slot only once the image has passed every check, and
selects the node again only once the slot holds exactly the bytes that were
signed. A bootloader built with ESP-IDF v5.5.3 or later falls back from an
ota slot that does not verify to the factory slot, so whatever a reset leaves
in the node's slot, the board comes up in a verified node or in the updater.

**Rejected: two ota slots and rollback.** It does not fit (above). Shrinking
the image until it does is not ruled out, and this layout does not stand in
its way: two node slots would replace the one and the updater.

**Rejected: the updater downloading the image.** It would carry Wi-Fi
through ESP-Hosted, lwIP, DNS, TLS and the stored credentials, each grown
into its size, and a second network path to keep right. The node already
has them all. A download, when it comes, is the node's: it writes the image
to the card, and the updater reads it from there (Behavior, Where an image
comes from).

**Rejected: the image in the spare flash.** Under 1 MB of flash is left
unallocated, against a 9.1 MB image. The card is the only other place
that holds one.

**Rejected: the node rewriting its own slot.** ESP-IDF refuses to write the
running partition, and a reset mid-write would leave no image that boots:
the updater is what runs while the node's slot is incomplete (Evidence).

**Rejected: the updater in C.** Without a screen it measured 363,120 B
with the card, a SHA-256 and mbedTLS's ECDSA, against 617,942 B in Rust
with SLH-DSA, a screen, touch and the slot's write; both fit the updater's
slot (Evidence). In Rust the updater shares one host-tested core with the
node: the image's parser, the version order and the signature check. In C
that core would be written and tested twice.

**Rejected: the updater as another image of the node's package.** That
package's components pull ESP-Hosted into every image, where its constructor
brings up the link to the C6 and shares the SD card's SDMMC host with it
(Evidence). The updater is the board's recovery, so it must come up with a
C6 that never answers.

**Rejected: Ed25519, or any other elliptic curve, for the signature.** On a
large enough quantum computer Shor's algorithm breaks every curve, so
another one buys nothing. Papers of late 2026, unverified, also claim
classical subexponential algorithms for the discrete logarithm on curves
over prime fields generally; one puts its gain far beyond the size of any
deployed curve, so they're a reason for caution and not yet an attack
(Evidence). An updater's key is the one thing an update can't replace.

**Rejected: LMS or XMSS.** They're hash-based with smaller signatures, but
stateful: a signer that loses count and signs twice with one leaf lets
others forge. SLH-DSA's signer keeps no state, and an update has room for its
signature.

**Rejected: SHRINCS.** The hash-based scheme proposed for Bitcoin
(https://github.com/bitcoin/bips/pull/2407) is SLH-DSA with a parameter set
of its own, plus a stateful path whose signatures are small. An update has
no use for a small signature, and that path brings back the signer's state.
Its authors have yet to publish an optimized implementation (Evidence).

**Rejected: secure boot and flash encryption.** Both burn eFuses, which only
the maintainer does (spec 00). The signature check is the app's own, and
secure boot can be added beneath it later without changing it.

**Rejected: the anti-rollback eFuse for versions.** ESP-IDF's anti-rollback
burns `secure_version` into eFuses as it rises, at most 16 times by default,
and wants ota_0 and ota_1 without a factory slot (Evidence). The version
floor is kept in NVS instead (Behavior, Versions).

**Rejected: the updater updating itself.** It is the recovery for every
failed write of the node's slot; a failed write of its own slot would leave
only USB. It changes only by `just flash-updater`.

## Behavior

### The partition table

- Flash holds, by offset:

  | Name      | Type | Subtype | Offset     | Size       |
  |-----------|------|---------|------------|------------|
  | bootloader|      |         | `0x2000`   | `0x6000`   |
  | table     |      |         | `0x8000`   | `0x1000`   |
  | `nvs`     | data | nvs     | `0x9000`   | `0x6000`   |
  | `node`    | app  | ota_0   | `0x10000`  | `0xE00000` |
  | spare     |      |         | `0xE10000` | `0xEE000`  |
  | `otadata` | data | ota     | `0xEFE000` | `0x2000`   |
  | `updater` | app  | factory | `0xF00000` | `0x100000` |

  The bootloader and the table sit where ESP-IDF puts them on the P4. NVS
  keeps the offset and size it had, so the seed (spec 03) and the Wi-Fi
  credentials (spec 02) survive the change of table (Evidence).
- The node's slot starts where the factory slot did, so the node image
  already on a board stays where it is, and neither `otadata` nor the
  updater's slot covers flash that slot held. It is 14 MiB, 14,680,064 B,
  about 5.5 MB above the node's image (Evidence). It grows into the spare
  by changing its size alone, to at most `0xEEE000`.
- The updater's slot is 1 MiB at the top of flash. The updater measured
  617,942 B with the card, the checks, a screen, touch and the slot's
  write (Evidence).
- The bootloader boots the node when `otadata` selects ota_0 and the node's
  image verifies; the updater when `otadata` is erased or invalid, when the
  node's image fails a check, or when it never marked itself valid
  (Rollback). With the updater's slot holding no image,
  it tries the node's slot next (Evidence).
- `just flash` writes the node into the slot named `node`, and
  `just flash-updater` the updater into `updater`, which espflash would
  otherwise write over the node, the first app in the table. The recipe for
  an image built for remote control (spec 05) writes the node's slot as
  `just flash` does. All pin the table at `0x8000`, and none erases `nvs` or
  `otadata` (Evidence).

### Images

- An image is the ESP-IDF app image espflash builds from the ELF: a 24-byte
  header, up to 16 segments, a checksum and a SHA-256 digest of all that
  precedes it, with the app's 256-byte description at the start of the
  first segment (Evidence).
- Every image names itself in its description: the node `emlit-node`, the
  UI-only image `emlit-ui`, the updater `emlit-updater`, the mutinynet image
  built for remote control `emlit-remote`, and the regtest image built for
  remote control `emlit-regtest-remote` (spec 05), each with the workspace's
  version.
- An update file is a 7,872-byte header followed by the image. The header
  is the ASCII magic `EMLITUPD`, a format byte of 1, seven zero bytes, and
  a 7,856-byte SLH-DSA-SHA2-128s signature (FIPS 205, the pure variant with
  an empty context) over the 15 ASCII bytes `emlit update v1` followed by
  the SHA-256 of the whole image, its appended digest included. The image
  is the rest of the file. The signature's security rests on SHA-256 alone,
  which the image's integrity already does.
- A key made for releases and nothing else signs updates. Its private half
  never enters the repo, a log, or an agent's build environment. Its public
  half is committed as DER and compiled into the updater.
  `just sign-update` signs, with a key file the maintainer names, an
  image: the app image file it is given, or the node it builds with cargo.
  It refuses an image built for remote control (spec 05).
  A node it builds with cargo is for tests, samples and board checks,
  signed with a key generated for them and installed by an updater built
  with that key's `EMLIT_UPDATE_KEY`.
- The release key signs only images the project's Nix build, with crane,
  makes, and only those are published as updates, so that anyone can
  rebuild the commit the release is tagged at, with the build inputs the
  release publishes, and compare the image's SHA-256 with the one on the
  confirm screen, if that build makes the same bytes on every machine
  (Open Questions, Reproducible builds).
- An updater built with `EMLIT_UPDATE_KEY` naming another public key's file
  takes that key instead, so someone building their own images signs them
  with a key of their own, after one `just flash-updater`. The build fails
  on a file that isn't an SLH-DSA-SHA2-128s public key.
- The updater accepts an update file only if these pass, in order, before
  anything on flash changes:
  1. the image's length: at least the image header, one segment header and
     the description, at most the node's slot;
  2. the header's magic, format and zero bytes;
  3. the image's header: magic `0xE9`, chip id `0x0012` (ESP32-P4), a
     revision range holding the board's v1.3, at most 16 segments, and a
     digest appended, without which the bootloader checks no SHA-256;
  4. the description: magic `0xABCD5432`, project `emlit-node`, a version
     that parses;
  5. the version (Versions);
  6. the signature, over the SHA-256 of the image as read from the card.

  A failed check names itself and the values it read, and changes nothing.
- The updater makes a slot bootable only with bytes whose SHA-256 it has
  checked against the signature: an image whose bytes changed between the
  card's reads never becomes one (The update).

### Where an image comes from

- An update is the file `EMLIT/UPDATE.BIN` on the card's FAT16 or FAT32
  volume; names are 8.3 (Evidence). The updater reads it and writes nothing
  to the card.
- A download, once the node has one, is written by the node to that file.

### Versions

- A version is `MAJOR.MINOR.PATCH`, three decimal numbers of at most five
  digits each, ordered by the first that differs. Each image distributed as
  an update has a version above every earlier one; images built between
  releases share the last release's.
- NVS namespace `emlit` holds `ver_floor`, the highest version that has run
  on this board. The node raises it to its own version, on main, as soon
  as NVS is initialised and before it reads the seed, so before seed setup
  or anything else writes. With no `ver_floor` stored, the floor is
  0.0.0. A node below the floor halts naming both versions and writes no
  state; from that halt a person can still ask for an update, which
  erases only `otadata`. A node that cannot read the floor, for any reason
  but its absence, or cannot raise it, halts with why, as for the seed
  (spec 03). Neither halt has a Wi-Fi button, as setup would restart into
  the same one. This holds for an image flashed over USB as for one installed
  from the card: no node runs older code against state a newer one wrote.
- The updater reads the floor and writes no NVS value. One that cannot
  read the floor installs nothing and says why. It installs an image at or
  above the floor when the node's slot holds no `emlit-node` image that
  verifies, or one of a lower version. An image of the installed node's
  version is not installed again. Whatever else verifies in the slot, such
  as the UI-only image or an image flashed over USB without a description
  of its own, counts as no node.
- Nothing on the board lowers the floor. Running a node below it, as when a
  release turns out broken, takes the maintainer lowering `ver_floor` by
  hand over USB, accepting that the older node reads what the newer one
  wrote.

### The update

- On the node, a person taps Update on the settings screen or the halted
  screen (spec 01). Main clears the count of boot restarts as Join does
  (spec 00), erases `otadata`, stops the node if it runs, draining what is in
  flight as a halt does and then calling Tender's `Wallet::stop` (spec 00),
  and restarts. The bootloader then boots the updater. Every step that can
  fail comes before the stop, so a failure is answered on the screen and a
  running node runs on; nothing after it relies on `stop`'s result (Failure
  Modes). The running node reads nothing from `otadata`. Once main signals
  the running node to stop and wakes its loop, main refuses further UI
  requests without forwarding them (ignoring a duplicate Update) and checks a
  100 s stop cap between loop steps. If the node has not exited within 100 s
  (for example, an in-flight `new_address` or `Wallet::stop` stalled on VSS),
  main logs a warning and restarts directly into the updater without joining
  (Failure Modes). The node's thread forgets its tokio runtime on an update
  stop, as the board resets immediately after and background wallet shutdown
  may still run on it. Together with a worst-case 20 s Wi-Fi scan queued
  before Update, a 5 s `keep_up` rejoin, and 5 s of margin, this matches spec
  01's 130 s wait (a second rejoin right at 100 s can still push the restart
  briefly past 130 s).
- The updater, on every boot:
  1. reads the floor, and whether the node's slot holds an image that
     verifies, which project and which version;
  2. mounts the card and checks the update file (Images), reading the
     image's header and description from the pass that hashes it;
  3. with no file, a file that fails a check, or one it need not install:
     says why, on the screen for 30 s if it has one, then goes back to the
     node: it selects the slot if its image verifies, whatever it holds,
     and was not given up on (Rollback), and restarts, else keeps showing
     why and waits (Recovery);
  4. otherwise shows the installed node's version, the file's, and the
     SHA-256 of its image, and waits for a tap: Install goes on, and Cancel
     goes back to the node as step 3 does after its 30 s. When the node's
     slot holds an `emlit-node` image that verifies and was not given up
     on, no tap within 300 s of the screen coming up counts as Cancel, and
     the screen shows the time left. With no such node it waits however
     long. Without a screen or a touch controller, or once every touch read
     has failed for 1 s, it says why, on the screen for 30 s if it has
     one, and goes back as if cancelled;
  5. erases `otadata`, unless it reads erased;
  6. erases the node's slot as far as the image reaches;
  7. reads the image from the card again, keeps its first 4 KiB sector,
     which holds the image's header, in RAM, and writes every other sector;
  8. hashes the kept sector followed by the rest of the image read back
     from flash, up to the image's length, compares that with the signed
     SHA-256, and runs checks 3 to 5 again on the kept sector, which holds
     the header and the description; on any failure it stops, the slot
     still without its first sector;
  9. writes the kept sector;
  10. selects ota_0, which runs ESP-IDF's image verification first, and
      restarts.
- The wait in step 4 has a limit because the node's Update erases
  `otadata`, so every boot after it starts in the updater until something
  selects the node's slot. Without one, any reset after Update, a power
  cut included, would leave an unattended board on the confirm screen for
  good, its node offline and not watching its channels: once the
  1440-block delay on a revoked commitment's output runs out, the peer can
  spend it first (spec 00). With it, such a boot reaches its node at most
  300 s later than it would have. 300 s is to read and compare 64 hex
  digits, which the screen shows as 16 groups of four, against a person's
  own copy kept at hand. A person who runs out of time taps Update on the
  node again. A touch does not restart the limit, so a panel that reports
  touches by itself cannot hold the board there. With no node to go back
  to there is nothing the limit would save.
- The screen labels the hash as the image's: it is of the bytes after the
  file's 7,872-byte header, so `sha256sum UPDATE.BIN` gives another
  value. It is the hash the signature covers and the one step 8
  checks the slot against, so the image installed is the image whose hash
  was shown. `just sign-update` prints it in the screen's groups. Someone
  who rebuilds a published image gets the same value from `sha256sum` of
  the image the Nix build makes, if that build makes the same bytes on
  every machine (Open Questions, Reproducible builds). An image
  `espflash save-image` writes from an ELF carries values from the
  bootloader and from save-image's flags in its header, so a rebuild
  matches only with the bootloader and flags the release was built with
  (Evidence).
- The hash is only as useful as a person's ability to rebuild the image.
  Matching it shows that the image is the one built from a source only to
  someone who built that source into the same bytes (Open Questions,
  Reproducible builds); to anyone else it shows that this is the image
  that was signed.
- The screen shows the step under way, how far the write has gone, and why
  the update stopped if it did.
- No step writes an NVS value, the card, or the updater's slot.

### Rollback

- ESP-IDF's rollback is on; it burns no eFuse. An image the updater
  selects, newly installed or gone back to, gets one boot to mark itself
  valid. If the board resets before it does, the bootloader gives up on it
  and boots the updater, then and on every boot after, and the updater
  doesn't select it again: it says the node didn't start, and waits for a
  newer image or for USB.
- The node marks itself valid, on main, once it has passed the floor check
  and its UI has sent the panel its first frame, and before Wi-Fi or a
  setup screen. Once an update is installed the old node is gone, so
  giving up on a good new one strands the board until a newer image comes.
  A mark that waited for Wi-Fi would do that for a network outage on the
  first boot, as the boot's own restarts (spec 00) count as resets. One
  made here needs nothing but the board.
- A node that marked itself valid and then fails halts, and the halted
  screen's Update button installs a fixed image. A panic is the exception:
  it resets the board without counting as one of the boot's restarts (spec
  00), so a node that panics on every boot never reaches that screen (Open
  Questions).
- A node whose screen doesn't come up runs without one (spec 01), unmarked,
  so it's given up on at its next reset: rollback can't tell a broken panel
  from an image that breaks it.
- An image that's already valid, or that the bootloader booted without a
  selection, has nothing to mark. One that can't mark itself logs why and
  goes on. The UI-only image marks itself at its first frame too. One built
  before images marked themselves would get its one boot and no more, so a
  board moves to this table by flashing a node that does.

### Recovery

- An updater with no image that verifies and no file it can install shows
  why, names the file it looks for, and waits. It reads the card again at
  its next boot: a person inserts a card and resets or powers the board.
- The maintainer recovers any board over USB: `just flash` writes a node at
  or above the floor and leaves NVS as it is; `just flash-updater` writes
  the updater. Neither clears `otadata`, so once the bootloader has given
  up on a node, the maintainer erases that partition too. A board whose
  updater slot is lost still boots a node that verifies.

## Boundaries

Owns: the partition table, the update file's format and checks, the
version floor, the updater app, and the order of the update's writes.

Does not own: the bootloader, which ESP-IDF builds and `just flash` writes;
the restart count and the 480 s deadline (spec 00), which the updater
neither reads nor runs; the seed and the Wi-Fi credentials (specs 02, 03),
which it never reads; the card's other files; the SD driver's setup, which
it shares with whatever else uses the card.

The node asks main for the update across spec 01's boundary, as for Join.
Every flash write, `otadata` and `ver_floor` included, runs on main, whose
stack is in internal RAM (spec 00, Constraints).

The updater is a package of its own, without ESP-Hosted, so the C6 plays no
part in it and the card has the SDMMC host to itself.

Assumes: the card's file may be anything, written by anyone with the card
in hand. Anyone with the board's USB port flashes any image and reads NVS,
the seed included (spec 03, Exposure).

The signature protects the node's slot from any image the key did not
sign, whoever wrote the card, and from one corrupted on the card or on its
way there. With the floor, it protects against a signed image older than
one that ran. It does not protect against USB, which flashes anything;
against a signed image that is broken; or against a stolen key, which
signs anything until the updater is reflashed with another public key.

## Failure Modes

The board always comes up in an image that verified, or in the updater,
given a bootloader built with ESP-IDF v5.5.3 or later (below). For each
point a reset can come at:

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
| after the restart, before the bootloader starts the node | selects ota_0, or erased | new image | the new node, or the updater, which selects it |
| the node's start, before it marks itself valid | given up on | new image, or the old node gone back to | the updater, which doesn't select it (Open Questions) |
| the mark's write | valid, or erased | new image | the new node, or the updater, which selects it |
| after the mark | valid | new image | the new node |

- The bootloader boots an app slot only after checking its image's chip,
  revision, segments, checksum and appended SHA-256, the whole image on
  every boot, and falls back to the factory slot from an ota slot that
  fails. A JTAG debugger attached skips the SHA-256 (Evidence); the board
  has none on its USB port.
- A bootloader built with ESP-IDF before v5.5.3 can read a slot's bytes
  from a cache line that still holds another flash page's, so its fallback
  from a slot that fails isn't reliable (Evidence). An update never writes
  the bootloader: a board keeps the one its last flash over USB wrote. On
  such a board the update's own writes still come up in the updater or
  the new node: `otadata` is erased while the node's slot is incomplete,
  so the bootloader tries the factory slot first, and the updater selects
  only an image that verified. The rows where `otadata` selects a slot
  that fails may boot nothing until USB.
- A card whose image changes between the two reads fails step 8, and the
  slot is left without its first sector, as a reset in the write leaves
  it.
- A card removed mid-update leaves the slot as a reset would at that point;
  the updater shows the read's error.
- A failed read, erase or write stops the update where it is: the updater
  shows the error and waits, and its next boot starts again at step 1.
- Step 5 also forgets that a node was given up on. A reset between it and
  step 6, with the card then taken out, has the updater select that node
  once more, and the bootloader give up on it again.
- A new node that crashes before it marks itself valid is given up on; one
  that panics on every boot after it loops in itself (Open Questions).
- An erase of `otadata` by the node's Update that fails partway may leave
  one copy, which the bootloader still reads, or none: the screen shows
  the error and the node runs on, and its next reset of any kind, a Join's
  restart included, may come up in the updater, as after Update.
- Update on a halted screen while the halt is still stopping the node (spec
  00) restarts at once, without waiting for the rest of the stop.
- A node whose `stop` does not finish is a node reset at that point, which
  every node must survive (spec 00, Failure Modes). Main enforces a 100 s
  stop cap and restarts directly into the updater without joining past it,
  which is equivalent to a reset during `stop`. Tender's `Wallet::stop`
  delegates to ldk-node's `stop`, which returns success even when the final
  ChannelManager write timed out after 30 s (Evidence), so nothing in the
  update relies on it.

## Constraints

- 16 MiB of flash; NVS at `0x9000`, `0x6000` long, never moved.
- No sdkconfig enables secure boot, flash encryption, anti-rollback, the
  bootloader's factory-reset pin (whose default list erases `nvs`), or
  skipping image validation at boot (Evidence).
- The updater builds from the node's sdkconfig defaults, so the bootloader
  built with either has the same rollback and chip-revision settings, v1.x. It
  turns off the one that runs the node from PSRAM (spec 00): it does its work
  on one thread that waits mostly for the card and the flash, so it would gain
  little for the copy at each boot (inferred, not measured).
- An update's image is at most the node's slot, checked before anything is
  erased.
- The card is on SDMMC slot 0 and ESP-Hosted on slot 1 of the one host: a
  node that reads or writes the card frees only its own slot, never the
  host (Evidence).
- Card power: on-chip LDO channel 4 on for the card's IO, GPIO45 low or
  undriven (Evidence).

## Evidence

- Two ota slots: 16 MiB less the bootloader, table and NVS (64 KiB) and
  `otadata` (8 KiB), halved and 64 KiB-aligned, is about 8.32 MB each. The
  node image loads 11,672,684 B with secp256k1's small tables (spec 00,
  Evidence), so it is 3.4 MB over. The size levers found summed to about
  3.5 MB at their upper bounds, 1.1 MB of it those tables. Checked
  2026-12-04 to 2026-12-07: `just size` on ELFs `just build` makes.
  `opt-level = "z"` and immediate abort then took it from 12,205,734 to
  8,668,884 B (2eeffe3); it has grown since, and loads 9,149,106 B, 826,034 B
  over. Checked 2026-12-24: `just size`.
- Boot selection: with no `otadata` partition the bootloader boots factory;
  with both copies erased or invalid and a factory slot, it boots factory;
  else the copy with the higher valid sequence selects ota slot `(seq - 1) %
  app_count`. Loading works back from the selected index to factory, then
  forward through the ota slots, and resets if none loads. Checked 2026-12-07:
  ESP-IDF v5.5.2
  `components/bootloader_support/src/bootloader_utility.c:379-470`
  (`bootloader_utility_get_selected_boot_partition`), `:579-630`
  (`bootloader_utility_load_boot_image`), `bootloader_common_loader.c:71-79`.
  The same in v5.5.6, at `bootloader_utility.c:376-467`, `:576-627` and
  `bootloader_common_loader.c:80-88`. Checked 2026-12-11.
- Stale fallback: with `otadata` blank and the updater's slot empty, a board
  holding a node that espflash read back intact at `0x10000` (magic `0xE9`,
  `emlit-node`, 0.0.1) logged "image at 0xf00000 has invalid magic byte",
  then "image at 0x10000 has invalid magic byte", and reset in a loop.
  `bootloader_flash_read_allow_decrypt` maps each page it reads at
  `FLASH_READ_VADDR` but invalidates the cache at `FLASH_MMAP_VADDR`, so a
  read can return bytes cached by an earlier read of another page through
  that window, at the same offset (inferred from the code and that boot).
  Checked 2026-12-11: the board; ESP-IDF v5.5.2
  `components/bootloader_support/bootloader_flash/src/bootloader_flash.c:522`;
  fixed by commit 3d2dda8e72 ("fix(bootloader_flash): invalidate
  FLASH_READ_VADDR before read", 2025-12-01), first released in v5.5.3
  (`:522` there); v5.5.6, the build's (`flake.nix`), has it at `:526`.
  With v5.5.6's bootloader the same state, `otadata` and the updater's
  slot erased and the node at `0x10000`, logged the factory slot's invalid
  magic byte, then loaded the node from `0x10000`. Checked 2026-12-11: the
  board.
- Image checks at boot: `bootloader_load_image` loads with validation unless
  `CONFIG_BOOTLOADER_SKIP_VALIDATE_ALWAYS` or `_ON_POWER_ON`, both unset in
  the build. It checks the magic, chip id and revision range
  (`esp_image_format.c:367-375`, `bootloader_common_loader.c:117-142`),
  segments and checksum, and the appended SHA-256 only when the header's
  `hash_appended` is set (`:541`), skipping it with a debugger attached
  (`:208`). A mismatch logs "Image hash failed - image is corrupt" and returns
  `ESP_ERR_IMAGE_INVALID` (`:1137-1153`), and the loader logs the slot as not
  bootable and tries the next (`bootloader_utility.c:594-606`). Checked
  2026-12-07: ESP-IDF v5.5.2 `components/bootloader_support/src/`; the build's
  `sdkconfig`. In v5.5.6 the chip id and revision check runs only when the
  load mode verifies, as `ESP_IMAGE_LOAD` does; the rest is the same. Checked
  2026-12-11: ESP-IDF v5.5.6 `esp_image_format.c:178`, `:335-345` (the skip
  options), `:397-407` (magic, chip, revision), `:573` (`hash_appended`),
  `:238` (debugger), `:1209-1225` (mismatch),
  `bootloader_common_loader.c:126-151`, `bootloader_utility.c:591-602`.
- `otadata` is two 4 KiB sectors, each a 32-byte entry: sequence, label,
  state, and a CRC-32 of the sequence alone. The bootloader rewrites an entry
  by erasing its sector, then writing it. Checked 2026-12-07: ESP-IDF v5.5.2
  `components/bootloader_support/include/esp_flash_partitions.h:76-83`,
  `bootloader_utility.c:310-320`.
- Rollback (`CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE`, off by default, no
  eFuse): a selected entry in state NEW turns PENDING_VERIFY as it boots, and
  one still PENDING_VERIFY at the next boot turns ABORTED, which counts as
  invalid; with no valid entry left, the bootloader boots factory. The app
  marks itself valid with `esp_ota_mark_app_valid_cancel_rollback`.
  Anti-rollback (`CONFIG_BOOTLOADER_APP_ANTI_ROLLBACK`) depends on it, burns
  `secure_version` into an eFuse field of 16 bits by default, and its help
  asks for ota_0 and ota_1 without factory. Checked 2026-12-07: ESP-IDF v5.5.2
  `components/bootloader/Kconfig.app_rollback`,
  `bootloader_utility.c:394-403`, `:443-455`, `:322-350`.
- The factory-reset pin (`CONFIG_BOOTLOADER_FACTORY_RESET`) erases the data
  partitions in `CONFIG_BOOTLOADER_DATA_FACTORY_RESET`, default "nvs". Checked
  2026-12-07: ESP-IDF v5.5.2
  `components/bootloader/Kconfig.projbuild:148-211`,
  `components/bootloader/subproject/main/bootloader_start.c:90-111`.
- Secure boot and flash encryption are enabled by the bootloader on first boot
  by programming eFuses. Checked 2026-12-07: ESP-IDF v5.5.2
  `bootloader_utility.c:633-775`.
- Image format: the 24-byte header (magic `0xE9`, segment count, chip id,
  revision range, `hash_appended`), 8-byte segment headers, at most 16
  segments; the 256-byte `esp_app_desc_t` (magic `0xABCD5432`,
  `secure_version`, a 32-byte version and project name) at the start of the
  first segment, which ESP-IDF fills from `PROJECT_VER` and `PROJECT_NAME`
  unless the app defines its own; chip id `0x0012` is the P4. Checked
  2026-12-07: ESP-IDF v5.5.2
  `components/bootloader_support/include/esp_app_format.h:19-122`,
  `components/esp_app_format/include/esp_app_desc.h:21-45`,
  `components/esp_app_format/esp_app_desc.c`; esp-idf-sys 0.38.1
  `src/app_desc.rs` (`esp_app_desc!`).
- An image that defines no description of its own reads version
  `dca92c4-dirty` and project `libespidf`: ESP-IDF's defaults, naming neither
  emlit nor its version.
  Checked 2026-12-07: `.flash.appdesc` of the ELF `just build` makes at
  bfa6d37.
- `esp_ota_ops`: `esp_ota_begin` takes only an ota_N target and refuses the
  running partition; `esp_ota_set_boot_partition` verifies the image first,
  erases all of `otadata` for a factory target, and writes the next entry for
  an ota target, NEW with rollback on;
  `esp_ota_mark_app_valid_cancel_rollback` fails on a factory app;
  `esp_partition_get_sha256` on an app slot returns the appended digest, the
  hash of all but the image's last 32 bytes, after rehashing the slot, so not
  the hash the signature covers. Checked 2026-12-07: ESP-IDF v5.5.2
  `components/app_update/esp_ota_ops.c:154-171`, `:600-635`, `:904-950`;
  `components/bootloader_support/src/bootloader_common.c:143-171`.
- esp-idf-svc's `EspOta` writes only `esp_ota_get_next_update_partition`'s
  slot, erasing it whole up front unless given a size, and does not wrap
  `esp_partition_get_sha256` or `esp_image_verify`; `EspPartition` wraps raw
  read, write and erase of any partition. Checked 2026-12-07: esp-idf-svc
  0.53.0 `src/ota.rs:541-561`, `src/partition.rs:299-553`. Every way to make
  an `EspPartition`, `find_first` included, is an unsafe fn, as two for one
  partition must not be alive at once, so the lookup of a partition is an
  unsafe block, behind a flag per partition that refuses a second holder.
  Checked 2026-12-13: esp-idf-svc 0.53.0 `src/partition.rs:196`, `:255`,
  `:270`, `:286`, `:310`. `find_first` returns `Ok(None)` or `Ok(Some)`,
  never `Err`. Checked 2026-12-20: esp-idf-svc 0.53.0
  `src/partition.rs:310-321`.
- espflash 4.4.0 writes the bootloader at `0x2000` on the P4, the table at
  `--partition-table-offset` or else the lowest partition's offset less
  `0x1000`, and the app into `--target-app-partition`, else the partition
  labelled `factory`, else the first app partition. It erases only the sectors
  it writes, never `otadata` or NVS without `--erase-parts` or
  `--erase-data-parts`. It refuses a table whose sizes sum past the flash, an
  `otadata` other than `0x2000`, and an app offset not 64 KiB-aligned; ESP-IDF
  wants app sizes 4 KiB-aligned without secure boot. Its images always have
  `hash_appended` set, and the bootloader's header but for the minimum
  revision, which is `--min-chip-rev`'s, 0 unless given, whatever the sdkconfig
  says. So nothing on a v1.x board refuses an image for v3.x; `save-image`
  writes the same bytes as `flash`. Checked 2026-12-07: espflash v4.4.0
  `espflash/src/image_format/idf.rs:319-329`, `:401-408`, `:591-634`,
  `:650-672`, `target/mod.rs:332`, `cli/mod.rs:172-181`, `:271-284`,
  `:764-773`; esp-idf-part 0.6.0 `src/lib.rs:262-345`; ESP-IDF v5.5.2
  `components/partition_table/gen_esp32part.py:118-131`.
- espflash writes the flash mode when one is given, and the flash size and
  frequency always, its defaults when none is given, into the bootloader's
  header before the app's header is made from it, so the flags
  `save-image` gets change the image's bytes and its SHA-256. Without
  `--flash-freq 80mhz`, `save-image` overwrites `bootloader.bin`'s `0x4f`
  (16 MB, 80 MHz) header byte 3 with `0x40` (40 MHz); both `espflash flash`
  and `sign-update` (`espflash save-image`) in `justfile` pass
  `--flash-freq 80mhz` to keep `0x4f`. Checked 2026-12-11 and 2026-12-17:
  espflash v4.4.0 `espflash/src/image_format/idf.rs:361-373`, `:401-408`, and
  `espflash save-image` output headers on `emlit-esp32p4`.
- The updater's size, loaded sections by `just size`, one build each of a
  throwaway package, not committed, under the firmware's profile and sdkconfig
  defaults, without esp_hosted or esp_wifi_remote: with the card mounted
  through esp-idf-svc's FAT, SHA-256, raw partition writes and an NVS read,
  514,642 B; with a line of text on the panel, 556,246 B; with that and an
  SLH-DSA verifier, 564,584 B (fips205) or 579,568 B (slh-dsa). No symbol of it
  names ESP-Hosted or Wi-Fi. Checked 2026-12-11. In C under `idf.py`, with
  ESP-IDF's sdmmc, FAT and mbedTLS (SHA-256, and ECDSA), no screen and no
  ESP-Hosted: 363,120 B. Checked 2026-12-07.
  The updater itself, reading and checking the card with fips205, its screen
  included: 608,608 B; with the confirm screen's touch, 611,990 B; with
  the slot's write, 617,942 B. Checked 2026-12-11.
- esp-idf-sys takes its components and sdkconfig defaults from the package
  `ESP_IDF_SYS_ROOT_CRATE` names. It finds those files from the workspace, which
  embuild takes to be the target directory's parent unless `CARGO_WORKSPACE_DIR`
  is set; a defaults file it doesn't find is skipped without an error, as in a
  build under `target/updater`. Checked 2026-12-11: esp-idf-sys 0.38.1
  `build/config.rs:103-133`, `build/native/cargo_driver.rs:408-430`; embuild
  0.33.7 `src/cargo.rs:432-457`; the `sdkconfig` of such a build.
- ESP-IDF's NVS, loading a page as it initialises, erases entries a reset left
  half-written, so a reader of NVS may still write it. Checked 2026-12-07:
  ESP-IDF v5.5.2 `components/nvs_flash/src/nvs_page.cpp:566`
  (`Page::mLoadEntryTable`), `:660-740`.
- ESP-Hosted's host starts from a C constructor in every image that links it,
  and runs on SDMMC slot 1; `sdmmc_host_init` returns success when the host is
  already up, and `sdmmc_host_deinit` stops both slots; esp-idf-hal 0.47.0's
  `SdMmcHostDriver` calls it on drop. Checked 2026-12-07: esp_hosted 1.4.7
  `host/esp_hosted_host_init.c:16-20`,
  `host/api/include/esp_hosted_config.h:151`,
  `host/port/src/sdio_wrapper.c:287-396`; ESP-IDF v5.5.2
  `components/esp_driver_sdmmc/src/sdmmc_host.c:496-501`, `:906-937`;
  esp-idf-hal 0.47.0 `src/sd/mmc.rs:501-537`.
- The board's card: 4-bit SDMMC on GPIO43 (CLK), 44 (CMD), 39 to 42 (D0 to
  D3), slot 0's IOMUX pins; its IO rail is the P4's `VDDPST_5`, fed by LDO
  channel 4 (`ESP_LDO_VO4`); card power through a P-MOSFET whose gate is
  GPIO45, pulled low (on); no card-detect line. The C6's SDIO is on GPIO14 to
  19. Waveshare's BSP and factory firmware mount the card on slot 0 at high
  speed with LDO channel 4 while ESP-Hosted runs. Checked 2026-12-07:
  Waveshare `ESP32-P4-WIFI6-Touch-LCD-3.5` repository at 3e2fcd48,
  `schematic/ESP32-P4-WIFI6-Touch-LCD-3.5-schematic.pdf` ("MicroSD Card"); BSP
  `waveshare/esp32_p4_wifi6_touch_lcd_3_5` 2.0.2
  `esp32_p4_wifi6_touch_lcd_3_5.c:128-164`; `waveshare/waveshare_boards` 0.2.0
  `board_devices.yaml:43-66`.
- FAT: long names are off in the build (`CONFIG_FATFS_LFN_NONE`) and exFAT is
  compiled out. Checked 2026-12-07: ESP-IDF v5.5.2
  `components/fatfs/Kconfig:10-23`, `components/fatfs/src/ffconf.h:282`; the
  build's `sdkconfig`.
- ldk-node's `stop` signals the background tasks, cancels the cancellable
  ones and waits for them with no timeout, waits up to 5 s for each next one
  of its four other background tasks to finish, then up to 30 s for the
  background processor, which on its way out writes the ChannelManager, the
  scorer and the network graph a last time. On a timeout it aborts what is
  still running, logs, and `stop` still returns `Ok`. Its timed waits so add
  up to at most 50 s (inferred). Tender's `Wallet::stop` ends its event loop,
  and waits for it with no timeout, before it calls that `stop`. Checked
  2026-12-26: Tender f8eb4b5 `crates/node/src/lib.rs:898-926`,
  `crates/node/src/wait.rs:457-463`; ldk-node 0624eff `src/lib.rs:491`,
  `:810`, `:816`, `:948`, `:1071-1085`, `:3674-3702`,
  `src/runtime.rs:188-279`, `src/config.rs:206-209`; rust-lightning b050555
  `lightning-background-processor/src/lib.rs:1389-1424`.
- SLH-DSA-SHA2-128s signs with a 7,856-byte signature and verifies with a
  32-byte public key, and takes every function it uses from SHA-256. Checked
  2026-12-11: FIPS 205, §11 (Table 2) and §11.2.1.
- OpenSSL 3.6.5 makes an SLH-DSA-SHA2-128s key (`openssl genpkey -algorithm
  SLH-DSA-SHA2-128s`) and signs a raw message with it (`openssl pkeyutl -sign
  -rawin`), in 0.2 s on the desktop and differently each time. The DER public
  key is 50 bytes, the key itself the last 32 and the algorithm before it, OID
  2.16.840.1.101.3.4.3.20 (128f, the next in NIST's list, is .21). Both
  verifiers below accept such a signature as the pure variant with an empty
  context, and refuse it with a bit of the message or of any of every seventh
  byte of the signature flipped. Checked 2026-12-11: a throwaway key; `openssl
  list -signature-algorithms`.
- The verifier is fips205 0.5.0. It has no `unsafe`, allocates nothing, takes
  SHA-256 from sha2 0.10, and its repository runs NIST's ACVP sigVer vectors
  through the pure interface the update's signature uses. slh-dsa 0.2.0 comes
  from RustCrypto, with many more maintainers and users, but that version is of
  2026-12-03, adds 15 KB more, and its sigVer test calls only the internal
  interface. Neither states an independent audit, and slh-dsa's README says it
  has had none; RustSec lists no advisory for either. Verifying takes 0.28 ms
  (fips205) and 0.22 ms (slh-dsa) on the desktop. Checked 2026-12-11: both
  crates' source, READMEs and changelogs; fips205's
  `tests/nist_vectors/main.rs` and RustCrypto/signatures'
  `slh-dsa/tests/acvp_ver.rs` on their main branches; rustsec/advisory-db.
- Shor's algorithm computes discrete logarithms on elliptic curves: Proos and
  Zalka, "Shor's discrete logarithm quantum algorithm for elliptic curves",
  https://arxiv.org/abs/quant-ph/0301141. Checked 2026-12-11.
- https://eprint.iacr.org/2026/3187 claims a classical algorithm in `2^(O(b /
  (log b)^(1/4)))` for curves over b-bit prime fields, of any cofactor, and
  says "Our estimated crossover with Pollard's rho lies far beyond the group
  sizes of deployed curves such as NIST P-256, NIST P-521, and Ed25519".
  https://eprint.iacr.org/2026/3020 claims a deterministic one for curves of
  prime order, so not Ed25519's. Both rest on an algorithm of OpenAI's that
  isn't peer-reviewed. Checked 2026-12-11: both abstracts, and
  https://postquantum.com/security-pqc/subexponential-ecdlp-attacks/ for the
  review.
- SHRINCS was submitted as a BIP on 2026-12-10, "a hash-based semi-stateful
  signature scheme"; its text says "An optimized implementation of SHRINCS is
  open work". Jonas Nick, one of its authors: its "stateless path is compatible
  with standardized SLH-DSA". That path is FIPS 205's algorithms over SHA-256
  with parameters FIPS 205 doesn't standardize (5,777-byte signatures, 2^40 of
  them per key), so a verifier of the standard sets doesn't verify it. On the
  other, "The signer must maintain state so that no leaf is used to sign more
  than once". Checked 2026-12-11: bitcoin/bips#2407; bitcoindev, "2854 byte
  stateless hash-based signature", 2026-12-06; the draft's `SHRINCS.md`
  (https://github.com/SHRINCS/shrincs-bip), "Relation to SLH-DSA" and
  "Overview".
- Build inputs outside `Cargo.lock`: `components_esp32p4.lock` names
  `espressif/esp_hosted` 1.4.7, `esp_wifi_remote` 0.14.5, `eppp_link`
  1.1.6 and `esp_serial_slave_link` 1.1.2, each with a `component_hash`,
  and the lock's `manifest_hash`; the dev shell's nightly builds std
  under `-Zbuild-std` from rust-src's `library/Cargo.lock`, whose
  dependencies are crates.io crates, each with a `checksum` (checked
  2026-12-12: `components_esp32p4.lock` and the nightly of 2026-10-19 that
  `flake.nix` pins); the node reads `EMLIT_VSS_URL`, `EMLIT_ESPLORA_URL`,
  `EMLIT_RGS_URL`, `EMLIT_LSP_NODE_ID` and `EMLIT_LSP_ADDRESS` with
  `option_env!` (`platforms/esp32p4/src/node.rs:50-55`), which the justfile
  loads from `.env.local` (checked 2026-12-25).

## Open Questions

- **A reset before the mark:** power lost, or a reset pressed, in the
  seconds between the bootloader starting a node and the node marking
  itself valid looks like a crash, and strands a good node until a newer
  image or USB. That includes the old node when an update is cancelled or
  finds nothing to install. Telling the two apart takes a person: a Try
  again button on the updater's screen would select the slot once more.
- **A panic after the mark:** a node that panics on every boot never halts,
  so it shows no Update button, and only USB recovers it. An Update button
  on the starting screen, or panics counted as restarts, would.
- **Reproducible builds:** published images come from the project's Nix
  build (Images), and whether it makes the same bytes on every machine is
  open. The node compiles in the VSS, Esplora and RGS URLs and the LSP node id
  and address, which a `just` build takes from `.env.local`, outside the repo,
  so the Nix build has to take them as inputs and a release has to publish
  them. Two sets of inputs are downloaded during a
  build, outside the workspace's `Cargo.lock`, and a Nix build has to
  fetch them as inputs of its own: the ESP-IDF components in
  `components_esp32p4.lock`, `esp_hosted`, `esp_wifi_remote` and the two
  they pull in, which the component manager downloads; and std's
  dependencies under `-Zbuild-std` (Evidence). The lock pins the
  components' versions and hashes only while its `manifest_hash` matches
  the manifest esp-idf-sys generates; otherwise the manager solves the
  ranges again, `1.4.*` and `0.14.*` for the two named and looser ones,
  such as `>=0.1`, for those they pull in (inferred). ESP-IDF's build and the
  paths compiled into panic messages may still differ between machines
  (inferred). The description's build time, date and ELF hash are zero
  (`platforms/esp32p4/board/src/description.rs`).
- **m-of-n release keys:** one key signs updates, and a signed image runs
  with the seed (spec 03), so whoever holds that key can take the funds on
  every board that installs what it signs. Requiring m signatures of n
  keys would take m holders; each signature adds 7,856 bytes to the header
  and the format byte would change.
- **Update time:** verifying the signature, erasing and writing about
  9.1 MB of flash, reading it from the card twice, and hashing the slot up
  to four times (the updater's first step, its read-back, ESP-IDF's check
  as it selects the slot, and the bootloader's) is not measured.
