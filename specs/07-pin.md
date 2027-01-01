# Spec 07: Owner PIN

## Motivation

The board sits on a counter, and whoever can touch its screen can spend from
the node, read the Wi-Fi password back with Show (spec 02), or move the board
to a network of their own, where the node's traffic over plain HTTP can be read
and replayed (spec 00). An owner PIN keeps those actions to the owner and
leaves what a shop needs open: showing the status, receiving, and reading past
activity.

The PIN is six digits, off until the owner sets it under Menu, then PIN.

**Rejected: a PIN that every board must set.** It adds a step to every first
boot, including boards that hold test coins on a developer's desk.

**Rejected: gating everything.** Receiving costs the owner nothing, and a
locked screen in front of an invoice gets the PIN typed in front of every
customer.

**Rejected: a PIN of chosen length or with letters.** A fixed length submits on
its last digit and needs only a number pad. No length a person will type on
this screen resists an offline search of a copied flash.

**Rejected: the PIN or an unsalted hash of it in NVS.** A read of the flash
would give the PIN away at once, and owners reuse PINs.

**Rejected: a memory-hard KDF, or the `pbkdf2` and `hmac` crates.** Each adds a
dependency to hold, at best, a six-digit secret. PBKDF2 over `sha2`'s
compression function needs nothing the firmware does not already build, and
keeps its key states in arrays it can wipe.

**Rejected: a key in eFuse for the chip's HMAC peripheral.** It would tie the
hash to this chip, but burning eFuses cannot be undone and only the maintainer
does it.

**Rejected: erasing the node after too many wrong attempts.** The seed may be
the only copy, and a child at the keypad would destroy it.

**Rejected: a wipe button for a forgotten PIN.** The firmware never erases a
stored seed (spec 03), and a button that did would do it for a passerby too.

**Rejected: a lockout on the wall clock.** The clock comes from SNTP, which
whoever controls the network controls.

**Rejected: gating an update from the halted screen.** An image is only
installed if it is signed and not older than the board's floor (spec 04), and
an update is how a board that cannot start is repaired.

## Behaviour

### What is gated

With a PIN set, these need it: sending, over Lightning or on chain, including
reading the destination and estimating the fee; speeding up a confirming
on-chain send from Activity Detail (while the activity list and detail stay
readable without it); the Wi-Fi screens, on a running
node, on a halted one and when boot opens setup; a halted screen's `Force
takeover` and `Start fresh store` (spec 01), which main checks again when the
warning is confirmed; an update from a running node; changing the device's mode
or currency, or whether a shop till's balance is hidden or its receive QR is
flipped (spec 01); and every
change under Menu, then PIN. While a PIN is set,
damaged or not yet heard of, `Send` carries a padlock (on the status screen in
Personal Wallet mode, and in Menu in Shop Till mode), and a confirming on-chain
send's `Speed up` carries a padlock while gated.

Back up seed (spec 03) goes further: main reads and confirms a put-off backup
only with a PIN set and unlocked, so with none set it is refused, unlike every
other gated action. With none set, the screen asks for a new PIN first and then
shows the words. The PIN is asked for again on every visit, unlocked or not.

Auto-sweep (spec 01) splits its requests by risk: reading, pausing, and removing
follow the running-action gate (allowed when unlocked or when no PIN is set,
refused when locked or damaged), while resolving, saving, resuming, and manual
`Sweep now` require a PIN to be set and unlocked (`RequirePin`). With no PIN
set, attempting to configure, resume, or trigger `Sweep now` opens `New PIN`
(`SetForSweep`) first and returns to `Auto-sweep` once stored.

The boot also asks for it before it shows the words of a seed whose backup is
owed and not put off, and halts without showing them where PIN storage is
damaged (spec 03).

Status, receiving, past activity, an update from a halted screen, seed setup
and a shop till's onboarding (spec 03) otherwise do not need it. With no PIN set, nothing
does, and anyone at the screen can set one.

A shop till's onboarding offers a PIN before its seed is set up, typed twice,
with `Skip for now` beside it. A PIN already set skips the offer. At that step
onboarding halts on a damaged PIN, rather than set up a till whose gated actions
can never open.

### Unlocking and locking

- The sixth digit submits the PIN. The screen shows a mark per digit, never
  the digit.
- A match unlocks until the screen locks. It locks on return to Status, when
  the node halts, after 60 s without a touch (a remote tap counts, spec 05)
  while no request is in flight (300 s on the seed words, below), when the
  screen sleeps, on leaving the PIN prompt, when a PIN check times out, and on
  every restart.
- Entering Menu, then PIN, with a PIN set asks for it again, unlocked or not.
- Each gated request says which unlock it was made under, and main refuses one
  made under any other. The UI's state alone is never what allows an action.
- Once main has heard of a lock, nothing made before it is let through, and a
  PIN check or a new PIN that finishes late still updates what is stored but
  unlocks nothing.
- The seed words on Back up seed idle out after 300 s rather than 60 s, so that
  they can be saved. A lock drops them whether or not a PIN is set,
  as does leaving the screen.
- A wrong PIN ends any unlock.
- Until the UI has heard whether a PIN is set, it treats one as set.
- When boot opens Wi-Fi setup with a PIN set, it neither scans nor hands the
  stored credentials to the screen until the PIN is entered.

### Changing and removing

- A new PIN is typed twice. Two that differ are both discarded.
- Removing asks for confirmation.

### Attempts and lockout

- The count of failed attempts is stored, and is raised and written before the
  PIN is compared. If that write fails, nothing is compared. A match unlocks
  only once the count is written back as zero.
- A reset at any point therefore never lowers the count.
- After the fourth failure in a row the next attempt waits 30 s, after the
  fifth 1 min, after the sixth 5 min, after the seventh 15 min, and after every
  one from the eighth 30 min. The wait runs on the time since boot, and a boot
  starts the stored count's wait again in full.
- No number of failures erases anything.

### Stored PIN

- NVS namespace `tender` holds the PIN under `pin` and a one-byte marker under
  `pin_on`.
- `pin` is one value, written whole: a format version, the failed count, the
  iteration count, a random 16-byte salt and the 32-byte hash, 54 bytes.
- The hash is PBKDF2-HMAC-SHA256 of the six ASCII digits with the salt. The
  iteration count is stored, 20,000 by default, and a value outside 1,000 to
  100,000 is refused, so a damaged or altered value cannot hold the board in
  one check.
- Setting writes `pin`, then `pin_on`. Removing disables any enabled auto-sweep
  record (`sweep` in `tender`, spec 00) first, then erases `pin_on`, then `pin`.
  A reset between the two PIN writes leaves the PIN set, and a reset after
  disabling `sweep` leaves auto-sweep off. Both setting and removing a PIN
  refuse while a failed auto-sweep boot repair or unreadable `sweep` reload is
  pending, so a subsequent reboot cannot silently reactivate an un-repaired
  record.
- The PIN is damaged if either key cannot be read, if `pin` does not parse, or
  if the marker is there without `pin`.

### Secrets

No log, panic message, `Debug` impl or console output carries a digit, the salt
or the hash. An unreadable value is named by its length, version or iteration
count. Comparing a PIN or a hash takes the same time whatever it holds.

## Failure modes

- **The PIN is damaged:** the node starts and status, receiving and activity
  work. Every gated action is refused and says the PIN storage is unreadable,
  including the PIN screens themselves. A board that also cannot join its
  network stays off it until NVS is erased or a new image reads the value.
- **A write fails while checking:** the attempt is refused. A count already
  written stays written.
- **A write fails while setting or removing:** what is on flash stands. A PIN
  whose value was written is set, with or without its marker.
- **A reset between the count's write and the match's reset of it:** the count
  stays raised, so a correct PIN can cost one of the three free attempts.
- **A forgotten PIN:** the only way out is to erase the NVS partition over USB
  (`espflash erase-region 0x9000 0x6000`). That erases the seed, the Wi-Fi
  credentials and the version floor with the PIN. The owner restores the seed
  from its words; without them the funds are lost.
- **A passerby sets a PIN on a board that has none:** the owner is locked out of
  the gated actions, with the same way out.
- **A passerby reads a put-off backup on a board that has no PIN:** Back up seed
  lets whoever is at the screen set a PIN and then read the words. This follows
  from offering the PIN with `Skip for now`; a shop that keeps funds on such a
  till sets a PIN or confirms the backup.
- **A passerby sets a PIN and configures auto-sweep on a shop till that has no
  PIN:** requiring a PIN to enable auto-sweep does not stop someone at an
  unprotected till from setting one first and pointing future takings at their
  own address. Shop till onboarding offers a PIN by default to mitigate this.
- **NVS loses both keys:** the board reads as having no PIN, and nothing is
  gated.
- **NVS loses `pin` before its marker was written:** the same, in the window a
  reset between the two writes leaves until the next attempt.

## Boundaries & constraints

Owns: the PIN, its stored form and marker, the key derivation, the lockout and
the decision whether a gated request is let through.

Does not own: the screens and their drawing (spec 01), Wi-Fi setup (spec 02),
the seed (spec 03), updates and their signatures (spec 04) or remote control's
permissions (spec 05).

The rules live in code that runs on the host; the firmware reads and writes NVS,
draws the salt and reads the time since boot. NVS writes and the key derivation
run on main, whose stack is in internal RAM (spec 02).

### Threat model

The PIN defends against a person at the screen who has no tools. It does not
defend against a person with the board and a USB cable. With flash encryption
off, the seed is plain text in NVS (spec 03), and reading it takes the funds
without the PIN. Such a person can also erase the PIN, rewrite its count or
flash other firmware. Against a copy of the stored value alone, a six-digit PIN
has only a million candidates, and the iterations slow that search without
stopping it. The lockout bounds guessing at the screen: from the eighth failure
on, two guesses an hour at most.

Wiping secrets from memory is best effort. The digits are wiped when dropped
and the key states after use, but moves, queues between threads, the
hash's message schedule and copies of a drawn frame's state can leave bytes
behind on a stack or the heap (External evidence).

## External evidence

### RFC 2104, RFC 2898, RFC 7914 and FIPS 180-4

- PBKDF2's blocks are `T_i = U_1 XOR ... XOR U_c`, with
  `U_1 = PRF(P, S || INT(i))` (RFC 2898 §5.2); HMAC hashes a key longer than
  the hash's block first (RFC 2104 §2). RFC 7914 §11 gives PBKDF2-HMAC-SHA256
  vectors for `c = 1` and `c = 80000`, and no others. SHA-256's initial value
  and padding are FIPS 180-4 §5.3.3 and §5.1.1. Checked 2026-12-29: RFC 2104,
  RFC 2898 and RFC 7914 at rfc-editor.org; NIST FIPS 180-4.

### sha2, subtle and zeroize

- `sha2` 0.10.9 exports `compress256` under its `compress` feature, documented
  as a low-level "hazmat" API, and does not export the initial value. Checked
  2026-12-29: `sha2` 0.10.9 `src/sha256.rs`.
- `zeroize` 1.9.2 warns that stack spilling and other optimisations may leave
  temporary copies of data on the stack. Checked 2026-12-29: `zeroize` 1.9.2
  `src/lib.rs`.
- Licences: `sha2` MIT or Apache-2.0, `zeroize` Apache-2.0 or MIT, `subtle`
  BSD-3-Clause. Checked 2026-12-29: each crate's `Cargo.toml`.

### ESP-IDF NVS

- NVS can erase a value whose CRC fails and report it as not found, and a
  power-off loses at most the pair being written (specs 02 and 03, External
  evidence).

## Open questions

- **Time one check takes on the board:** 20,000 iterations are 40,000 SHA-256
  compressions, unmeasured on the ESP32-P4. The target is 300 to 600 ms.
  Settled by timing a check on the board and changing the default.
