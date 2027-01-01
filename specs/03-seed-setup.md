# Spec 03: Seed setup

## Motivation

The node's keys, its wallet and its VSS store all derive from one BIP 39 seed
(spec 00). Compiled into the image, the phrase sits in plain text in the image
and wherever it is built, and every board flashed from one build is the same
node, which VSS cannot tell apart (spec 00, Boundaries & constraints). When
the phrase moved into the build, generating a seed on the device was rejected
because nobody would know it: the board could not show it, so losing the board
would lose the funds and the VSS data with it. The board now has a screen and
a keyboard (specs 01, 02).

The mechanism is a setup the boot opens when NVS holds no seed. It first asks,
once, whether the device is a shop's till or a personal wallet. It then either
generates a seed on the device and shows its words once, or takes an existing
phrase typed on the touchscreen. Either way the seed goes to one NVS entry,
the board restarts, and the boot builds the node from that entry. Only the
boot reads the seed, as only the boot joins Wi-Fi.

**Rejected: a development seed compiled in beside the screens.** As with Wi-Fi
credentials (spec 02), it makes two paths to the same state, and no user takes
one of them. The development node's phrase is typed once on the board, and NVS
survives `just flash`, so the phrase stays.

**Rejected: a BIP 39 passphrase.** Every passphrase "generates a valid seed"
(External evidence), so a mistyped one opens an empty node on a store of its
own, with no error (External evidence). A passphrase stored in NVS beside the
phrase adds nothing, because anyone who reads one reads both (Boundaries &
constraints). A passphrase typed at every boot would stop the board from
coming back on its own after a reset, which spec 00's restarts and a panic's
reboot rely on. The development node runs without one, so an import with one
would not be the same node.

**Rejected: storing the words.** The entropy is the seed's canonical form: the
words, their count and the checksum all follow from it, and a value of fixed
length per count can be checked for length before it is parsed.

**Rejected: showing the words before they are stored.** A reset during the
backup would leave a person holding words for a seed that was never kept,
while the next boot generated another. With the seed stored first, a reset
brings the same words back.

**Rejected: re-entering the words to confirm the backup.** It catches a word
copied wrongly, at the cost of typing the whole phrase again on a 3.5-inch
screen. One tap acknowledges the backup instead (Open questions, Backup check
on mainnet).

**Rejected: replacing or erasing the seed from the screen.** The board cannot
know that a seed's words were saved: the acknowledgement is a tap. A
replace or an erase could therefore destroy the only copy of a seed and the
funds on it. Running another node needs no replace: each seed has its own VSS
store (External evidence), so several seeds can sit side by side, each in its
own slot (Open questions, Several seeds). A seed, once stored, stays until the
maintainer erases NVS by hand (Failure modes).

**Rejected: accepting a word once it is the only match.** A typo that leaves
one match would then pick a wrong word without a tap, where a person reading
the highlighted word catches it.

**Rejected: seed setup after Wi-Fi.** The node is the only thing that needs
the seed, so setup could wait until just before the node starts. Doing setup
before Wi-Fi means a board with no seed shows no network activity until it has
one, generation does not share the boot with a station that ESP-Hosted may
restart (spec 00, External evidence), and a board without a seed fails at
once, not after the join and the clock wait.

**Rejected: a shop till that cannot open before its backup.** A café owner
setting up at the counter may have nowhere to save twelve words, and a forced
backup invites a photograph. A shop till may therefore put the backup off and
take payments first (Failure modes, Device lost before the backup). A personal
wallet may not.

**Rejected: a paper-only and "Do not photograph." warning on a shop till.** A
paper-only rule steers shop owners away from password managers, which are
practical at a counter. Naming safe storage directly ("Save in a password
manager or on paper.") keeps the prompt short and actionable on a 320x480
screen, accepting that a person who chooses to photograph the screen is not
separately warned against it.

**Rejected: building the node in the boot that set up the seed.** A restart
costs a few seconds and leaves one way to the node: from the seed read back
from NVS, which is then known to be on flash.

**Rejected as the first path: a camera QR (SeedQR, CompactSeedQR or an
encrypted one).** It would fill the same review screen as typing, so it adds
to the typed path and cannot replace it.

## Behaviour

### The stored seed

- The board stores a seed in NVS namespace `tender` under key `seed0`, where
  the digit names its slot. It is one value: a format version, whether its
  backup is shown or acknowledged, and its entropy, 16 bytes for 12 words or
  32 for 24 (18 or 34 bytes total).
- The value is written whole, in one write and commit, so a reset during the
  write leaves the old value or the new one, never a mix (spec 02, External
  evidence). Only main writes it (Boundaries & constraints).
- The firmware never replaces or erases a stored seed. The only change a
  stored seed takes is its backup going from shown to acknowledged, with the
  same entropy.
- A second key, `seed_bak`, holds one byte, 1, while a shop till's backup is
  put off. It is written before the seed it marks, so no reset leaves such a
  seed without it, and erased only after the backup is acknowledged. A value
  that is not that byte, or cannot be read, does not count as the marker.
- The firmware initialises NVS without ever erasing it. If ESP-IDF finds a
  partition with no free page, or of a newer format, the boot halts as a halt
  on the seed and names ESP-IDF's code. Both `esp-idf-svc`'s default and
  ESP-IDF's `nvs_flash_init()` under NVS encryption would instead erase the
  partition or `nvs_keys` and lose the seed (External evidence), so the
  firmware calls `nvs_flash_init_partition` (unfused) or
  `nvs_flash_secure_init_partition` (fused) directly and wraps the initialised
  partition via `EspNvsPartition::<NvsCustom>::take`.
- A value NVS returns halts the boot with why if it does not parse, has a
  format version the firmware does not know, has a length other than 18 or 34
  bytes, or has a backup byte other than the two defined. The message names
  the length and any version it read, never the contents. An empty value has
  no version, and a value longer than any version's is not read. Such a value
  is never treated as absent: a new seed over it could destroy the only copy
  of the old one.
- A boot that cannot read the value for any reason but its absence halts with
  why, as for spec 02's credentials.
- NVS itself can turn a damaged value into an absent one. ESP-IDF erases an
  entry whose header fails its CRC when loading a page or looking the key up,
  and erases a blob whose data fails its CRC when reading it, returning not
  found (External evidence). The boot then opens the seed screen as on a board
  that never had a seed, and the firmware cannot tell the two apart. The
  saved phrase is the defence: restoring it brings back the node.
- The node is built only from a seed this boot read from NVS, never from one
  setup holds in memory.

### What a boot opens

| Seed | `seed_bak` | Boot |
|---|---|---|
| Acknowledged | any | starts the node, and erases a marker left behind |
| Shown | the marker | starts the node, the backup still put off |
| Shown | absent or unreadable | the backup screen, behind the PIN (below) |
| None | any | the welcome screen or the steps after it |

In the third row, with no PIN set the words show at once. With one set, the
boot shows the PIN prompt and sends the words to the screen only once main has
matched the PIN; until then it serves nothing else. With PIN storage damaged the
boot halts, as a halt on the seed, without showing the words.

### Where setup sits in the boot

- The boot reads the seed before classifying the PIN (so fused builds verify
  the v2 seed-binding tag before publishing `PinStatus`, spec 07), after
  opening the namespace and before starting Wi-Fi, and goes as What a boot
  opens says. A stored seed never leads to the welcome screen, so a board set
  up before there was a mode is not asked for one.
- The welcome screen (spec 01) picks Shop Till or Personal Wallet. Main stores
  the mode and goes on with no restart. On unfused builds, a personal wallet
  opens the seed screen directly; a shop till takes four steps: Wi-Fi
  (spec 02), the local currency (spec 01), the owner PIN (spec 07, skippable),
  and its wallet (A shop till's wallet). On fused builds (`--features fused`),
  setting an owner PIN is mandatory in both modes (no `Skip for now`): a
  personal wallet sets its PIN before opening the seed screen, and the chosen
  PIN stays in RAM until seed creation or import commits `(a) bound v2 pin ->
  (b) pin_on = 1 -> (c) seed0` in strict order so a reset before `seed0` never
  leaves an orphaned or unbound PIN. Acknowledging a shown seed preserves any
  existing bound PIN.
- Each of those steps is skipped once NVS holds it: credentials that have
  joined, a currency that reads, a PIN that is set. A skipped PIN is offered
  again after a reset. A Wi-Fi Join restarts the board, and the next boot
  joins and goes on from the currency.
- A personal wallet still creates its seed offline, before Wi-Fi. A shop till's
  seed is drawn and stored after Wi-Fi is up, though neither step uses the
  network.
- Back on the wallet screen returns to the PIN offer where the PIN was skipped,
  else to the currency screen. Main refuses it once a seed is stored.
- Back on the seed screen returns to the welcome screen, so that a mistaken
  pick can be changed. Main refuses it once a seed is stored, as after a Create
  whose answer the screen gave up on, and where the stored seed cannot be read.
  The backup screen has no Back.
- While the boot waits on the welcome screen, an onboarding screen or a seed
  screen it is in setup's phase (spec 02): the 480 s deadline does not run in
  it, and only Join, Acknowledge, Import and a shop till's wallet requests
  change the restart count. The phase ends in a restart, or in a halt if the UI
  stops. A shop till's first join
  runs before that phase, under the deadline, unless a screen came first.
- Seed setup needs the screen and the touch controller. If either did not come
  up, the boot halts with that reason.
- Acknowledge and Import set the restart count to zero, then store the seed,
  then erase the marker, then restart the board, as Join does (spec 02). A
  reset between the first two writes leaves the old value with a count of zero;
  one after the seed's write leaves an acknowledged seed, whose marker the next
  boot erases.
- A request to store finds the slot as setup left it, or as an earlier request
  that setup gave up on left it:
  - Acknowledge of the shown seed, or Import of entropy the slot already holds
    acknowledged, stores nothing more and restarts as if it had stored.
  - Create that finds a seed with its backup shown draws nothing and answers
    with that seed, whatever count it asked for. A personal wallet's Create
    erases the marker first, here and before it draws, and fails if it cannot,
    so that the next boot shows the words again.
  - Any other request that finds a different value is refused and stores
    nothing, because a seed is never replaced.
- A halt on the seed shows the halted screen without its Wi-Fi button
  (spec 02), because setup restarts into the same halt. A halt on the seed is
  a halt on initialising NVS, reading the seed, setting one up, or
  provisioning the node from it (Esplora limits and VSS store id derivation).
  All of these halts come before Wi-Fi. A missing or invalid service endpoint
  is a config halt instead, before the seed is read (spec 00, Config
  partition).
- A board with neither a seed nor Wi-Fi credentials sets up the seed,
  restarts, opens Wi-Fi setup, and restarts again into the join.

### A shop till's wallet

- The wallet screen offers Create wallet and Restore from words. Nothing is
  drawn or stored until one is tapped, so a board whose seed NVS has dropped
  does not gain another by being switched on.
- Create wallet sets the restart count to zero, checks the source as under
  Generating, draws 16 bytes, writes the marker and the new-store request (spec
  00, Freshness partition), then stores the seed with its
  backup shown, and answers with it. A slot already holding a shown seed
  answers with that one. Main takes this request only on the wallet screen.
- Wallet ready then offers Back up later and Back up now.
  - **Back up now** shows the words. "I saved it" stores the backup as
    acknowledged, erases the marker and restarts.
  - **Back up later** drops the words from the screen and asks main to restart.
    Main does so only if the slot holds a shown seed with its marker.
- Restore from words is Importing, its Back on the word count returning to the
  wallet screen.
- Every way out draws "Starting your till..." at the tap, before main answers,
  and ends in a restart. A refusal, or no restart within 15 s, offers Back.

### Generating

- Create asks first for the word count, 12 or 24, as Restore does. It then
  reads back the RNG's SAR ADC entropy source and refuses to generate unless
  the source is on (Boundaries & constraints). It then takes the count's
  entropy, 16 or 32 bytes, from `esp_fill_random` and nothing else, never
  falling back to another source. A refusal shows why on the seed screen, and
  Restore stays offered. With no answer within 15 s the seed screen says so. A
  seed that arrives after that opens its backup screen from any seed screen
  except a backup screen or the restart that follows one, because the seed is
  stored and an import over it is refused. A refusal that arrives after that
  replaces the seed screen's line.
- Create writes the new-store request for the seed's VSS store (spec 00,
  Freshness partition) before it stores the seed, so the node may initialise
  that store while it is empty. A request that cannot be written stores no seed
  and the screen says why. Import writes none.
- The seed is stored, with its backup marked shown, before any of its words is
  drawn.
- The backup screen shows the words, then "I saved it". Its tap stores the
  backup as acknowledged and restarts. No screen shows the words after that.
- A reset before the tap leaves the backup shown, so the next boot shows the
  same words again. The node starts on a seed whose backup is shown only where
  the marker says a shop till put the backup off.

### Backing up later

- While a shop till's backup is put off, the menu says `Backup needed` on `More`
  and its second page offers Back up seed, behind the owner PIN (spec 07, What
  is gated). Once the backup is acknowledged neither shows, and no screen shows
  the words again.
- Main reads the slot again for each request. It gives the seed only while the
  slot holds it with its backup shown, and it never sends words formatted as
  text, only the entropy.
- "I saved it" asks main to confirm the seed on screen. Main writes it as
  acknowledged, only over the same seed with its backup shown, then erases the
  marker. The node keeps running, and the menu drops the reminder with no
  restart. A reset between the two writes leaves an acknowledged seed, whose
  marker the next boot erases.
- A node stopping for an update, and a halted board, refuse both requests.

### Importing

- Restore asks first for the word count, 12 or 24, then for each word in turn
  on the word screen, then shows the review screen.
- The word screen takes letters on the keyboard and shows the words that begin
  with them. A word is taken only by a tap on it; a single match is
  highlighted and waits for its tap.
- The words offered are the word list's words beginning with the letters
  typed, in the list's order, when there are four or fewer. With more, if the
  letters typed are themselves a word, that word alone is offered; otherwise
  the screen shows how many words match. Every word is offered by its fourth
  letter, as the list's words differ within their first four (External
  evidence).
- The last word's candidates are only those that make the phrase's checksum
  valid with the words before it: 128 of 2048 for 12 words, 8 for 24
  (External evidence). Its screen says so, and that a word not offered means
  an earlier word is wrong.
- A letter key is live only while some candidate begins with the letters typed
  and that letter; the others are drawn muted and take no taps. Backspace
  takes off the last letter, and with none does nothing.
- Back on the word screen returns to the word before (its letters empty), and
  from the first word to the word count. When the word screen was opened from
  the review screen, Back returns to the review screen with the word unchanged.
- The review screen lists every word with its number. A tap on one opens the
  word screen for that word alone, returning to review once a word is taken.
  Import stores the seed, its backup acknowledged, and restarts. While the
  words fail their checksum (which only an edit on the review screen can
  cause), Import is muted, takes no taps, and a line says a word is wrong.
- Nothing typed is stored before Import: a reset during restore loses the
  words typed, and the next boot opens the seed screen again.

### Secrets

- No log, panic message, `Debug` impl or console output carries a word, the
  letters typed, or the entropy. A type holding any of them prints through
  `Debug` as its count only. Errors name a word's position, a count or a
  length, never a word. `bip39`'s `Mnemonic` prints its words through
  `Display` (External evidence), so it is never formatted. The one exception is
  a regtest image's shot of a seed screen, which sends its pixels over the
  console (spec 05).
- Only the backup, word and review screens draw words (spec 01). Samples,
  goldens and the fake use a published BIP 39 test vector.
- The entropy, a phrase and the words typed for one are overwritten when
  dropped. This is best effort: copies the compiler or the screen's drawing
  made may remain (spec 07, External evidence, on `zeroize`).
- The console logs whether a seed is stored, its backup state, and the word
  count, never more.

### Screens

- Every seed screen keeps the header naming the network the node runs on
  (spec 01, Screens). A tap is as spec 01 defines it.
- **Seed.** States that the node has no seed, with Back, Create and Restore. A
  refused Create's reason, or a 15 s timeout, shows under the text.
- **Wallet.** "Create wallet", what a recovery phrase is for, Create wallet,
  Restore from words, and Back.
- **Wallet ready.** "Save in a password manager or on paper.", that losing the
  device before the words are saved loses the funds, and Back up later beside
  Back up now. A shop till's backup screen repeats the note under the words.
- **Backup.** Numbered words, twelve per page in two columns of six (24 words
  page with More), a line saying they are shown only this once, and "I saved
  it" across the bottom (beside More with 24 words).
- **Back up seed.** The same words under "Your recovery phrase." and "Save in a
  password manager or on paper.", with Back beside "I saved it" (and More with
  24 words). While main reads or stores, it shows a spinner. A refusal, or no
  answer within 15 s, says so and offers Back.
- **Word count.** 12 words, 24 words, and Back to the seed screen (after both
  Create and Restore).
- **Word.** Title "Word n of N", typed letters, up to four offered words in
  two rows of two, keyboard under them, and Back across the bottom.
- **Keyboard.** One layer: the 26 letters in alphabetical order and a
  backspace key, seven columns in four rows (wider keys than spec 02's
  ten-column password keyboard).
- **Review.** Numbered words, twelve per page in two columns of six (24 words
  page with More), and Import across the bottom.
- **Restarting.** Shown after Acknowledge and Import until restart. On store
  failure or 15 s timeout, says so and returns to the backup or review screen
  where the tap can be tried again.

## Failure modes

- **Storing the mode fails:** the welcome screen says why and stays. Nothing
  else was written.
- **A reset after the mode is stored:** the next boot opens the seed screen,
  whose Back returns to the welcome screen.
- **No screen or touch at seed setup:** the boot halts with the reason,
  because nothing can enter or show a seed.
- **The ADC source reads off at Create:** generation is refused and says why.
  Restore still works. Nothing random was drawn for a seed.
- **A restored seed with no VSS store, or a store that fails the freshness
  check:** the boot with that seed halts (spec 00, Store lease and freshness).
- **A reset during generation, before the store:** nothing is stored and no
  word was shown. The next boot opens the seed screen.
- **A reset during the backup screen:** the backup stays shown, and the next
  boot shows the same words. The node has not run on the seed, so no funds can
  be on it. A shop till's marker is still there, so its boot starts the node
  instead and the backup stays put off.
- **Device lost before the backup:** while a shop till's backup is put off, the
  seed on the board is the only copy. Losing or breaking the board, erasing
  NVS, or NVS dropping a damaged `seed0` loses every satoshi received, on chain
  and in channels. The VSS store does not help, as its keys derive from the
  same seed.
- **A reset during a shop till's Create:** between the marker's write and the
  seed's, the slot is empty and the wallet screen opens again. After the seed's
  write the next boot starts the node with the backup put off.
- **The marker is lost or damaged:** the next boot shows the backup screen, so
  the loss fails towards a forced backup.
- **A reset between the acknowledgement's write and the restart:** the next
  boot finds the backup acknowledged and starts the node.
- **Confirming a put-off backup fails:** the screen says why and returns to the
  words. No answer within 15 s leaves it unknown whether the backup is stored;
  the next read says so if it is.
- **A reset while Back up seed shows the words:** the backup stays put off.
- **Storing fails:** the restarting screen says why and returns to the backup
  or review screen. The seed's value is as it was, but the restart count may
  already be zero.
- **A stored value that will not parse:** the boot halts with its length and
  any version it read. The funds stay with whoever holds the phrase. Recovery
  is the maintainer's, by hand: read the value out over USB, or erase the NVS
  partition and restore the phrase.
- **NVS erases a damaged seed:** the boot finds no seed and opens the seed
  screen. Restore brings back the node from the saved phrase. Create makes
  another node, and the old one's funds stay with the phrase.
- **NVS will not initialise:** the boot halts, names ESP-IDF's code, and shows
  no Wi-Fi button. Nothing is erased, so the seed is still on flash. Recovery
  is the maintainer's, by hand, never a recipe's: for a newer format, flash
  the image that wrote it; otherwise read the partition out over USB
  (`espflash read-flash 0x9000 0x6000`, the `nvs` row of `partitions.csv`) and
  read `seed0` with ESP-IDF's `nvs_tool.py`, or erase the partition and
  restore the saved phrase.
- **A mistyped import whose checksum passes:** with one wrong word among the
  first 11 of 12, the written last word is still offered one time in 16
  (External evidence). The node is then another node: it opens its own empty
  VSS store, and the store of the intended seed is untouched (External
  evidence). It shows a node id and balance the person does not expect. The
  funds stay with the intended seed. Erasing the wrong one is the
  maintainer's, by hand.
- **The UI stops during seed setup:** the boot halts with that reason.

## Boundaries & constraints

Owns: the seed's NVS entry, the seed screens, the word matching, and the
choice at boot between seed setup and going on.

Does not own: the RNG's entropy source (spec 00 turns it on at boot), the
restart count and the 480 s deadline (spec 00), Wi-Fi (spec 02), or the panel,
touch and rendering (spec 01).

The UI asks main, not the node, to create a seed, to acknowledge its backup,
to put it off, to read it back for a put-off backup and to import a phrase, as requests across spec 01's boundary. A create is
answered by the words to back up, or by why there are none. Acknowledge and
import are answered by the restart, or by why the seed could not be stored.
NVS writes run on main, whose stack is in internal RAM (spec 02, Boundaries &
constraints), in one blob write and commit, never on the UI's thread.

Assumes: a person who creates a seed saves its words before the tap, and
a person who restores types the words of a phrase they hold.

Exposure: on unfused builds (flash encryption off), the seed's entropy is plain
text in NVS, as spec 02's Wi-Fi password is. Anyone holding the board can read
it over USB with `espflash` (inferred, as for spec 02's credentials). On fused
builds (`--features fused`), hardware Flash Encryption and encrypted NVS
(`nvs_keys`) protect `seed0` against USB/JTAG readout (spec 04, spec 07).
Anyone who sees the screen during the backup or a restore sees the words, and
until the tap a reset shows the backup again. A put-off backup can be shown
again, behind the owner PIN, until it is confirmed. Words saved in a password
manager are exposed to whatever can read that manager, including its sync
service and synced devices; words photographed from the screen are exposed in
the camera roll. eFuses are burned only by the maintainer.

Constraints:

- NVS keys are at most 15 characters (spec 02, External evidence).
- The UI's thread has a 16 KiB stack in internal RAM (spec 01). Matching, the
  live letters (a 26-bit set) and the last word's candidates (at most 128,
  kept on the heap) are computed from the static word list.
- Generation draws only after the firmware has switched the source on as it
  starts (spec 00, Behaviour), from `esp_fill_random`, which paces its reads
  (spec 00, External evidence). The source's output looks the same whether it
  is on or off (spec 00, External evidence), so the check reads the bits that
  turn it on, never the output. It checks each of the following, as
  `bootloader_random_enable` leaves it or, for the `LP_ADC` gate, as it is at
  reset (External evidence):
  - the ADC's APB, function and `LP_ADC` clock gates
  - the digital controller's clock
  - SAR1's power forced on
  - SAR1 under that controller
  - the controller's trigger timer and its selection

  The check leaves out the analog `ENT` bit, which only an analog I2C read
  reaches.
- The check loads those fields from six memory-mapped registers with volatile
  reads, because `esp-idf-sys` binds no accessor for them (External evidence).
  This `unsafe` is not an ESP-IDF call (where `AGENTS.md` Style allows
  firmware `unsafe`); this spec makes the exception, and the reads have no
  side effect. The check reads the ADC's and `LP_ADC`'s registers only once
  their APB and `LP_ADC` clock gates read on, because what a read of a
  peripheral with its clock gated returns was not checked. The gates
  themselves sit in `HP_SYS_CLKRST` and `LPPERI`, which ESP-IDF reads and
  writes without first setting a gate for them (External evidence; Open
  questions).
- Nothing else drives the ADC (spec 00, Behaviour). An ESP-IDF ADC driver
  resets it when it claims it and gates its clock when it releases it, which
  turns the source off (External evidence).

## External evidence

### BIP 39

- **Checksum, wordlist and passphrase:** "A checksum is generated by taking
  the first `ENT / 32` bits of its SHA256 hash" (4 bits for 128-bit / 12
  words, 8 for 256-bit / 24 words). The wordlist is "created in such a way
  that it's enough to type the first four letters to unambiguously identify
  the word". "Every passphrase generates a valid seed (and thus a
  deterministic wallet) but only the correct one will make the desired wallet
  available"; "If a passphrase is not present, an empty string `""` is used
  instead" in PBKDF2-HMAC-SHA512 (2048 iterations, 512-bit derived key, UTF-8
  NFKD mnemonic and `"mnemonic" + passphrase` salt). Checked 2026-12-03 and
  2026-12-21: `bkb`, BIP 39 (Generating the mnemonic, Wordlist, From mnemonic
  to seed).
- **Last-word cardinality:** the last word of 12 carries 7 bits of entropy and
  4 checksum bits (`2^7 = 128` of 2048 valid); of 24, 3 bits of entropy and 8
  checksum bits (`2^3 = 8` of 2048 valid) (computed). One wrong word among the
  others leaves a given last word valid with probability 1/16 for 12 words and
  1/256 for 24 (inferred, taking checksum bits as uniform).

### bip39 3.0.0

- **English wordlist:** 2,048 sorted words, 3 to 8 letters, SHA-256
  `2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda` (matching
  BIP 39 `english.txt`), unique by first 4 letters. Counted on the list: no
  word begins with `x`; max matches for 1, 2 and 3 letters are 250, 48 and 13;
  on average 3.12 letters (at most 4) leave 4 or fewer matches; six full words
  leave > 4 matches: `act` (5), `can` (8), `car` (7), `cat` (5), `man` (6),
  `win` (7). Checked 2026-12-03: `bip39` 3.0.0 `src/language/english.rs`,
  `src/language/mod.rs:240`.
- **`Mnemonic` formatting:** prints only its language through `Debug` and its
  space-separated words through `Display`. Checked 2026-12-03: `bip39` 3.0.0
  `src/lib.rs:791` and `:803`.

### Tender (8b1a9de)

- **Empty-passphrase derivation:** `Mnemonic::entropy` derives the seed with
  an empty passphrase (`to_seed_normalized("")` ->
  `NodeEntropy::from_seed_bytes`). Checked 2026-12-21: Tender `8b1a9de`
  `crates/node/src/mnemonic.rs:346-358`, `:602-659`.

### BOLT 3 & bLIP-55 (LSPS5)

- **Revoked-commitment punishment window:** BOLT 3 (Commitment Transaction
  Outputs, `to_local` Output): "It can be claimed, without delay, by the other
  party if they know the revocation private key", otherwise after
  `to_self_delay` by the owner; punishing requires a running node within
  `to_self_delay`. Checked 2026-12-03: `bkb`, BOLT 3.
- **LSP webhooks:** bLIP-55 (Webhook Call and Webhook Notification Methods)
  defines notifications when the client is not connected for an incoming
  payment, an HTLC within 24 blocks of timeout, liquidity reclaim, and a
  waiting onion message; no notification is defined for a revoked commitment.
  Checked 2026-12-03: `bkb`, bLIP-55.

### ldk-node (6c0cd1a), vss-client-ng 0.6.0 & vss-server (4063706)

- **Per-seed VSS isolation:** `ldk-node` signs VSS requests with a key derived
  from the seed (`m/877'/139'`), `vss-server`'s signature authoriser takes the
  hex public key as `user_token`, and every row and operation (get, put,
  delete, list) is keyed and filtered by `(user_token, store_id, key)`. Two
  seeds under one `store_id` therefore get separate VSS stores, and a wrong
  seed cannot read, overwrite or delete the intended seed's keys (inferred).
  Checked 2026-12-03: `ldk-node` `6c0cd1a` `src/io/vss_store.rs:78-79`,
  `:1005-1023`, `src/builder.rs:865`; `vss-client-ng` 0.6.0
  `src/headers/sigs_auth.rs:35`; `vss-server` `4063706`
  `server/src/main.rs:111`, `auth-impls/src/signature.rs:86`,
  `impls/src/postgres/sql/v0_create_vss_db.sql:10`,
  `impls/src/postgres_store.rs:396`, `:482`, `:536`, `:697`.

### ESP-IDF v5.5.x & esp-idf-sys 0.38.1

- **SAR ADC entropy source (`bootloader_random_enable`):** on a v1.x P4 image
  (`CONFIG_ESP_REV_MIN_FULL` < 300; this build's is 1 (v0.1), checked in the
  build's `sdkconfig.h`; `trng_ll_enable` runs only on v3.0+),
  `bootloader_random_enable` resets the ADC (via `sar_periph_ctrl_adc_reset`
  under `ADC_BUS_CLK_ATOMIC` in v5.5.6; the subsequent bus and controller
  clock writes take no lock, so firmware holds the RCC lock around the whole
  call, spec 00 External evidence), sets `HP_SYS_CLKRST` `reg_adc_apb_clk_en`
  and `reg_adc_clk_en`, enables the analog I2C master's clock, powers the
  analog I2C group and sets regi2c `ENT` (whose read is marked "don't use in
  application") and SAR1 calibration, configures a one-entry pattern table on
  channel 10, sets `LP_ADC` `sar1_dig_force`, `ADC` `xpd_sar1_force` to 3 and
  `sar_clk_gated`, and enables the controller timer (`timer_sel`,
  `timer_target` 100, `timer_en`). `bootloader_random_disable` clears the
  trigger, `ENT` and calibration and hands SAR1 back to the ULP (only
  `nvs_sec_provider` calls it in an application, unlinked in this build's
  config, inferred). `adc_apb_periph_claim` (which `bootloader_random_enable`
  does not count) resets the ADC on first claim and the last release gates its
  clock. Hardware-verified on P4 v1.3: all eight fields, in six registers,
  read on after `bootloader_random_enable`; skipping it leaves `sar1_dig_force`
  and `timer_en` off and the rest on (as `bootloader_random_disable` leaves
  the clocks and SAR1's power as enable set them). Checked 2026-12-03 and
  2026-12-11: ESP-IDF v5.5.2 and v5.5.6
  `components/bootloader_support/src/bootloader_random_esp32p4.c:25-88`,
  `components/hal/esp32p4/include/hal/adc_ll.h`,
  `components/hal/esp32p4/include/hal/regi2c_ctrl_ll.h:36`,
  `components/esp_hw_support/port/esp32p4/sar_periph_ctrl.c:127-132`,
  `components/esp_hw_support/adc_share_hw_ctrl.c:203-226`,
  `components/esp_adc/adc_oneshot.c:283`.
- **ESP32-P4 register map (v1.x and v3.x identical):**
  - `HP_SYS_CLKRST` (`DR_REG_HPPERIPH1_BASE + 0x26000`): `reg_adc_apb_clk_en`
    bit 5 of `SOC_CLK_CTRL2` (`+0x1c`); `reg_adc_clk_en` bit 0 of
    `PERI_CLK_CTRL23` (`+0xa0`).
  - `ADC` (`DR_REG_HPPERIPH1_BASE + 0x1e000`): `sar_clk_gated` bit 5 and
    `xpd_sar1_force` bits 26–27 of `CTRL_REG` (`+0x0`); `timer_sel` bit 11 and
    `timer_en` bit 24 of `CTRL2` (`+0x4`).
  - `LP_ADC` (`DR_REG_LPPERIPH_BASE + 0x7000`): `sar1_dig_force` bit 31 of
    `MEAS1_MUX` (`+0x10`).
  - `LPPERI` (`DR_REG_LPPERIPH_BASE`): `ck_en_lp_adc` bit 23 of `CLK_EN`
    (`+0x0`), 1 at reset, cleared by `adc_ll_set_power_manage` as it powers
    SAR1 off.
  - ESP-IDF accesses `HP_SYS_CLKRST` and `LPPERI` without setting a prior
    clock gate, in the bootloader as in the application
    (`bootloader_random_enable` writes the ADC clock bits directly and
    `adc_ll_set_power_manage` writes `ck_en_lp_adc` directly; `HP_SYS_CLKRST`
    offset 0 has a `reg_clk_en` bit, 1 at reset, "Reserved", unwritten in
    ESP-IDF, inferred). `adc_ll.h` accessors are `static inline`;
    `esp-idf-sys` 0.38.1 binds only the two base addresses.
  Checked 2026-12-03 and 2026-12-04: ESP-IDF v5.5.2
  `components/soc/esp32p4/register/hw_ver1` and `hw_ver3`
  `soc/{hp_sys_clkrst,adc,lp_adc,lpperi,reg_base}_reg.h`, `adc_ll.h:546-637`;
  `esp-idf-sys` 0.38.1 `bindings.rs`.
- **NVS CRC erasure and tooling:** ESP-IDF NVS erases any entry whose header
  fails its CRC or type check when loading an active/full page or during
  `findItem`, and erases a variable-length blob whose data fails its CRC on
  read, returning `ESP_ERR_NVS_NOT_FOUND`. `nvs_tool.py` parses a partition
  read out of flash and prints its blobs. Checked 2026-12-04: ESP-IDF v5.5.2
  `components/nvs_flash/src/nvs_page.cpp:278-285`, `:687-694`, `:767-774`,
  `:954-960`, `nvs_types.cpp:46`,
  `components/nvs_flash/nvs_partition_tool/README.rst`.

### esp-idf-svc 0.53.0 & ESP-IDF v5.5.6 NVS encryption

- **NVS init erase defaults:** `EspDefaultNvsPartition::take` calls
  `take_with(true)`, which logs a warning and calls `nvs_flash_erase` on
  `ESP_ERR_NVS_NO_FREE_PAGES` or `ESP_ERR_NVS_NEW_VERSION_FOUND`;
  `take_with(false)` still calls `nvs_flash_init()`, which under
  `CONFIG_NVS_ENCRYPTION` calls `nvs_flash_generate_keys_v2()` (erasing
  `nvs_keys`) on any non-`ESP_OK` return from `nvs_flash_read_security_cfg_v2()`.
  `EspNvsPartition::<NvsCustom>::take` calls `nvs_flash_init_partition()`,
  which returns `ESP_OK` immediately without erasing when the partition is
  already registered in `NVSPartitionManager`. Checked 2027-01-01:
  `esp-idf-svc` 0.53.0 `src/nvs.rs:88-103`, `:138-156`, `:268`; ESP-IDF v5.5.6
  `components/nvs_flash/src/nvs_api.cpp:139-178`, `:595-735`,
  `nvs_partition_manager.cpp:41-44`, `:107-122`.

### Coinkite advisory (2026-07-30)

- **Weakened hardware seed generation:** "A firmware bug in affected releases
  caused weakened seed generation" on Coldcard Mk2/Mk3 from 4.0.1 and later
  models before their fixes; "If you entered at least 50 fair and independent
  rolls, and the rolls were not recorded or exposed, we do not consider the
  resulting seed at risk from this RNG issue alone." The advisory names no
  cause; software-fallback reports are secondary. Checked 2026-12-03:
  `https://blog.coinkite.com/coldcard-mk3-seed-generation-warning/`.

## Open questions

- **Backup check on mainnet:** whether a node holding real funds asks for some
  words back before it starts. Settled before mainnet.
- **15, 18 and 21 words:** import takes 12 or 24. Settled when someone needs
  another count.
- **Several seeds:** whether the board holds more than one seed, in slots
  `seed1` onwards, with a screen at boot choosing which node runs. Only the
  chosen node runs, so the others cannot punish a revoked commitment while
  parked (External evidence), and nothing on the board stops one seed running
  on two boards at once against one VSS store. An LSP's webhook could wake a
  parked node for a payment, but not for a revoked commitment (External
  evidence), so a parked node with channels still needs waking within
  `to_self_delay`. Settled by a milestone that wants it, along with the slot
  limit and how the choice is stored.
- **Erasing the seed:** a board handed on, or a mistyped import, needs NVS
  erased by hand. Settled if a board is ever handed on, with spec 02's
  Forgetting a network.
- **Adding entropy:** whether Create mixes in dice rolls or touch timing, as
  Coinkite's fix asks for, against a hardware RNG whose source the firmware
  checks. Settled before mainnet.
- **TRM register verification for RNG check:** the ESP32-P4 TRM register
  descriptions for the six volatile-read RNG registers, and whether
  `HP_SYS_CLKRST`/`LPPERI` have a clock gate or what reading a clock-gated
  peripheral returns, have not been checked against the TRM (only against
  ESP-IDF headers and source). Settled by checking the ESP32-P4 TRM.
