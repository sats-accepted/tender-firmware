# Spec 03: Seed setup

## Motivation

The node's keys, its wallet and its VSS store all derive from one BIP 39
seed (spec 00). Compiled into the image, the phrase sits in plain text in
the image and wherever it is built, and every board flashed from one build
is the same node, which VSS cannot tell apart (spec 00, Boundaries). When
the phrase moved into the build, generating a seed on the device was
rejected because nobody would know it: the board could not show it, so
losing the board would lose the funds and the VSS data with it. The board
now has a screen and a keyboard (specs 01, 02).

The mechanism is a setup the boot opens when NVS holds no seed. It either
generates a seed on the device and shows its words once, or takes an
existing phrase typed on the touchscreen. Either way the seed goes to one
NVS entry, the board restarts, and the boot builds the node from that
entry. Only the boot reads the seed, as only the boot joins Wi-Fi.

**Rejected: a development seed compiled in beside the screens.** As with
Wi-Fi credentials (spec 02), it makes two paths to the same state, and no
user takes one of them. The development node's phrase is typed once on the
board. NVS survives `just flash` (spec 02, Evidence), so the phrase stays.

**Rejected: a BIP 39 passphrase.** Every passphrase "generates a valid
seed" (Evidence), so a mistyped one opens an empty node on a store of its
own, with no error (Evidence). A passphrase stored in NVS beside the phrase
adds nothing, because anyone who reads one reads both (Boundaries, Exposure).
A passphrase typed at every boot would stop the board from coming back on its
own after a reset, which spec 00's restarts and a panic's reboot rely on. The
development node runs without one, so an import with one would not be the
same node.

**Rejected: storing the words.** The entropy is the seed's canonical form:
the words, their count and the checksum all follow from it, and a value
of fixed length per count can be checked for length before it is parsed.

**Rejected: showing the words before they are stored.** A reset during the
backup would leave a person holding words for a seed that was never kept,
while the next boot generated another. With the seed stored first, a
reset brings the same words back.

**Rejected: re-entering the words to confirm the backup.** It catches a
word copied wrongly, at the cost of typing the whole phrase again on a
3.5-inch screen. One tap acknowledges the backup instead (Open Questions,
Backup check on mainnet).

**Rejected: replacing or erasing the seed from the screen.** The board
cannot know that a seed's words were written down: the acknowledgement is
a tap. A replace or an erase could therefore destroy the only copy of a
seed and the funds on it. Running another node needs no replace: each seed
has its own VSS store (Evidence), so several seeds can sit side by side,
each in its own slot (Open Questions, Several seeds). A seed, once stored,
stays until the maintainer erases NVS by hand (Failure Modes).

**Rejected: accepting a word once it is the only match.** A typo that
leaves one match would then pick a wrong word without a tap, where a
person reading the highlighted word catches it.

**Rejected: seed setup after Wi-Fi.** The node is the only thing that needs
the seed, so setup could wait until just before the node starts. Doing setup
before Wi-Fi means a board with no seed shows no network activity until it has
one, generation does not share the boot with a station that ESP-Hosted may
restart (spec 00, Evidence), and a board without a seed fails at once, not
after the join and the clock wait.

**Rejected: building the node in the boot that set up the seed.** A
restart costs a few seconds and leaves one way to the node: from the seed
read back from NVS, which is then known to be on flash.

**Rejected as the first path: a camera QR (SeedQR, CompactSeedQR or an
encrypted one).** It would fill the same review screen as typing, so it
adds to the typed path and cannot replace it.

## Behavior

### The stored seed

- The board stores a seed in NVS namespace `emlit` under key `seed0`, where
  the digit names its slot. It is one value: a format version, whether its
  backup is shown or acknowledged, and its entropy, 16 bytes for 12 words or
  32 for 24. The value is 18 or 34 bytes.
- The value is written whole, in one write and commit, so a reset during the
  write leaves the old value or the new one, never a mix (spec 02, Evidence).
  Only main writes it (Boundaries).
- The firmware never replaces or erases a stored seed. The only change a
  stored seed takes is its backup going from shown to acknowledged, with the
  same entropy.
- The firmware initialises NVS without ever erasing it. If ESP-IDF finds a
  partition with no free page, or of a newer format, the boot halts as a halt
  on the seed and names ESP-IDF's code. esp-idf-svc's default would instead
  erase the whole partition and the seed with it (Evidence).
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
  entry whose header fails its CRC, as it loads the page or looks the key up.
  It also erases a blob whose data fails its CRC as it reads it. It then
  reports the key not found (Evidence). The boot then opens the seed screen
  as on a board that never had a seed, and the firmware cannot tell the two
  apart. The phrase on paper is the defence: restoring it brings back the
  node.
- The node is built only from a seed this boot read from NVS, never from one
  setup holds in memory.

### Where setup sits in the boot

- The boot reads the seed after it opens the namespace and before it starts
  Wi-Fi. With no seed stored, it shows the seed screen. With a seed whose
  backup is shown, it shows the backup screen, with the same words. With an
  acknowledged seed, it goes on to Wi-Fi.
- While the boot waits on a seed screen it is in setup's phase (spec 02): the
  480 s deadline does not run in it, and only Acknowledge and Import change
  the restart count. The phase ends in their restart, or in a halt if the UI
  stops.
- Seed setup needs the screen and the touch controller. If either did not
  come up, the boot halts with that reason.
- Acknowledge and Import set the restart count to zero, then store the seed,
  then restart the board, as Join does (spec 02). A reset between the two
  writes leaves the old value with a count of zero.
- A request to store finds the slot as setup left it, or as an earlier
  request that setup gave up on left it:
  - Acknowledge of the shown seed, or Import of entropy the slot already
    holds acknowledged, stores nothing more and restarts as if it had stored.
  - Create that finds a seed with its backup shown draws nothing and answers
    with that seed, whatever count it asked for, because the next boot would
    show its words anyway.
  - Any other request that finds a different value is refused and stores
    nothing, because a seed is never replaced.
- A halt on the seed shows the halted screen without its Wi-Fi button
  (spec 02), because setup restarts into the same halt. A halt on the seed is
  a halt on initialising NVS, reading the seed, setting one up, or
  provisioning the node from it and the build's configuration (URLs, LSP node
  id and address, Esplora limits, and VSS store id derivation). A missing or
  unparseable value is included. All of these halts come before Wi-Fi.
- A board with neither a seed nor Wi-Fi credentials sets up the seed,
  restarts, opens Wi-Fi setup, and restarts again into the join.

### Generating

- Create asks first for the word count, 12 or 24, as Restore does. It then
  reads back the RNG's SAR ADC entropy source and refuses to generate unless
  the source is on (Constraints). It then takes the count's entropy, 16 bytes
  or 32, from `esp_fill_random` and nothing else, never falling back to
  another source. A refusal shows why on the seed screen, and Restore stays
  offered. With no answer within 15 s the seed screen says so. A seed that
  arrives after that opens its backup screen from any seed screen except a
  backup screen or the restart that follows one, because the seed is stored
  and an import over it is refused. A refusal that arrives after that
  replaces the seed screen's line.
- The seed is stored, with its backup marked shown, before any of its words is
  drawn.
- The backup screen shows the words, then "Written down". Its tap stores
  the backup as acknowledged and restarts. No screen shows the words
  after that.
- A reset before the tap leaves the backup shown, so the next boot shows
  the same words again. The node never starts on a seed whose backup is
  shown, so no address is handed out for it (spec 01).

### Importing

- Restore asks first for the word count, 12 or 24, then for each word in
  turn on the word screen, then shows the review screen.
- The word screen takes letters on the keyboard and shows the words that
  begin with them. A word is taken only by a tap on it. A single match is
  highlighted and waits for its tap.
- The words offered are the word list's words beginning with the letters
  typed, in the list's order, when there are four or fewer. With more, the
  letters typed, if they are themselves a word, offer that word alone, and
  otherwise the screen shows how many words match. Every word is offered by
  its fourth letter, as the list's words differ within their first four
  (Evidence).
- The last word's candidates are only those that make the phrase's
  checksum valid with the words before it: 128 of 2048 for 12 words, 8 for
  24 (Evidence). Its screen says so, and that a word not offered means an
  earlier word is wrong.
- A letter key is live only while some candidate begins with the letters
  typed and that letter. The others are drawn muted and take no taps.
  Backspace takes off the last letter, and with none does nothing.
- Back on the word screen returns to the word before, its letters empty,
  and from the first word to the word count. Opened from the review
  screen, Back returns there with the word unchanged.
- The review screen lists every word with its number. A tap on one opens
  the word screen for that word alone, which returns to the review once a
  word is taken. Import stores the seed, its backup acknowledged, and
  restarts. While the words fail their checksum, which only an edit on the
  review screen can cause, Import is muted, takes no taps, and a line says
  a word is wrong.
- Nothing typed is stored before Import: a reset during restore loses the
  words typed, and the next boot opens the seed screen again.

### Secrets

- No log, panic message, `Debug` impl or console output carries a word, the
  letters typed, or the entropy. A type holding any of them prints through
  `Debug` as its count only. Errors name a word's position, a count or a
  length, never a word. bip39's `Mnemonic` prints its words through `Display`
  (Evidence), so it is never formatted.
- Only the backup, word and review screens draw words (spec 01). Samples,
  goldens and the fake use a published BIP 39 test vector.
- The console logs whether a seed is stored, its backup state, and the word
  count, never more.

### Screens

- Every seed screen keeps the header naming the network the node runs on
  (spec 01, Screens).
- **Seed.** That the node has no seed, and Create and Restore. A refused
  Create's reason, or that nothing answered within 15 s, shows under the
  text.
- **Backup.** The words numbered, twelve to a page in two columns of six.
  24 words page with a More button, as on the review screen. A line saying
  they are shown only this once, and "Written down" across the bottom,
  beside More with 24 words.
- **Word count.** 12 words and 24 words, and Back to the seed screen,
  after Create as after Restore.
- **Word.** "Word n of N" as the title, the letters typed, the offered words
  as up to four buttons in two rows of two, the keyboard under them, and
  Back across the bottom.
- **Keyboard.** One layer: the 26 letters in alphabetical order and a
  backspace key, seven to a row, in four rows. Its keys are wider than the
  password keyboard's (spec 02), as seven columns span the line where that
  keyboard has ten.
- **Review.** The words numbered, twelve to a page, in two columns of six.
  24 words page with a More button. Import across the bottom.
- **Restarting.** After Acknowledge and after Import, a screen saying the
  board restarts, until it does. If the seed could not be stored, or
  nothing answers within 15 s, it says so and returns to the backup or
  review screen, where the tap can be tried again.
- A tap is as spec 01 defines it.

## Boundaries

Owns: the seed's NVS entry, the seed screens, the word matching, and the
choice at boot between seed setup and going on.

Does not own: the RNG's entropy source, which spec 00 turns on at boot, the
restart count and the 480 s deadline, which are spec 00's, Wi-Fi, which is
spec 02's, or the panel, touch and rendering, which are spec 01's.

The UI asks main, not the node, to create a seed, to acknowledge its backup
and to import a phrase, as requests across spec 01's boundary. A create is
answered by the words to back up, or by why there are none. Acknowledge and
import are answered by the restart, or by why the seed could not be stored.
NVS writes run on main, whose stack is in internal RAM (spec 02,
Constraints), never on the UI's thread.

Assumes: a person who creates a seed writes down its words before the tap,
and a person who restores types the words of a phrase they hold.

Exposure: with flash encryption off, the seed's entropy is plain text in NVS,
as spec 02's Wi-Fi password is (spec 00, Open Questions, Provisioning).
Anyone holding the board can read it over USB with espflash (inferred, as for
spec 02's credentials). Anyone who sees the screen during the backup or a
restore sees the words, and until the tap a reset shows the backup again.
eFuses and flash encryption are the maintainer's.

## Failure Modes

- **No screen or touch at seed setup:** the boot halts with the reason,
  because nothing can enter or show a seed.
- **The ADC source reads off at Create:** generation is refused and says why.
  Restore still works. Nothing random was drawn for a seed.
- **A reset during generation, before the store:** nothing is stored and no
  word was shown. The next boot opens the seed screen.
- **A reset during the backup screen:** the backup stays shown, and the next
  boot shows the same words. The node has not run on the seed, so no funds
  can be on it.
- **A reset between the acknowledgement's write and the restart:** the next
  boot finds the backup acknowledged and starts the node.
- **Storing fails:** the restarting screen says why and returns to the backup
  or review screen. The seed's value is as it was, but the restart count may
  already be zero.
- **A stored value that will not parse:** the boot halts with its length and
  any version it read. The funds stay with whoever holds the phrase.
  Recovery is the maintainer's, by hand: read the value out over USB, or
  erase the NVS partition and restore the phrase.
- **NVS erases a damaged seed:** the boot finds no seed and opens the seed
  screen. Restore brings back the node from the phrase on paper. Create makes
  another node, and the old one's funds stay with the phrase.
- **NVS will not initialise:** the boot halts, names ESP-IDF's code, and
  shows no Wi-Fi button. Nothing is erased, so the seed is still on flash.
  Recovery is the maintainer's, by hand, never a recipe's. For a newer
  format, flash the image that wrote it. Otherwise read the partition out
  over USB (`espflash read-flash 0x9000 0x6000`, the `nvs` row of
  `partitions.csv`) and read `seed0` from it with ESP-IDF's `nvs_tool.py`, or
  erase the partition and restore the phrase from paper.
- **A mistyped import whose checksum passes:** with one wrong word among the
  first 11 of 12, the written last word is still offered one time in 16
  (Evidence). The node is then another node: it opens its own empty VSS
  store, and the store of the intended seed is untouched (Evidence). It shows
  a node id and balance the person does not expect. The funds stay with the
  intended seed. Erasing the wrong one is the maintainer's, by hand.
- **The UI stops during seed setup:** the boot halts with that reason.

## Constraints

- NVS keys are at most 15 characters (spec 02, Evidence).
- The UI's thread has a 16 KiB stack in internal RAM (spec 01). Matching,
  the live letters and the last word's candidates are computed from the
  static word list, the live letters as a set of 26 bits. The candidates,
  at most 128, are kept on the heap.
- Generation draws only after the firmware has switched the source on as it
  starts (spec 00, Behavior), from `esp_fill_random`, which paces its reads
  (spec 00, Evidence). The source's output looks the same whether it is on or
  off (spec 00, Evidence), so the check reads the bits that turn it on, never
  the output. It checks each of the following, as `bootloader_random_enable`
  leaves it or, for the `LP_ADC` gate, as it is at reset (Evidence):
  - the ADC's APB, function and `LP_ADC` clock gates
  - the digital controller's clock
  - SAR1's power forced on
  - SAR1 under that controller
  - the controller's trigger timer and its selection

  The check leaves out the analog `ENT` bit, which only an analog I2C read
  reaches.
- The check loads those fields from six memory-mapped registers with volatile
  reads, because esp-idf-sys binds no accessor for them (Evidence). This
  `unsafe` is not an ESP-IDF call, which is where `AGENTS.md` (Style) allows
  firmware `unsafe`. This spec makes the exception, and the reads have no
  side effect. The check reads the ADC's and `LP_ADC`'s registers only once
  their APB and `LP_ADC` clock gates read on, because what a read of a
  peripheral with its clock gated returns was not checked. The gates
  themselves sit in `HP_SYS_CLKRST` and `LPPERI`, which ESP-IDF reads and
  writes without first setting a gate for them (Evidence). The TRM was not
  checked for such a gate.
- Nothing else drives the ADC (spec 00, Behavior). An ESP-IDF ADC driver
  resets it when it claims it and gates its clock when it releases it,
  which turns the source off (Evidence).
- NVS writes run on main, in one blob write and commit (spec 02).

## Evidence

- BIP 39: "A checksum is generated by taking the first `ENT / 32` bits of
  its SHA256 hash", 4 bits for 128 bits of entropy and 12 words, 8 for 256
  and 24; the wordlist is "created in such a way that it's enough to type
  the first four letters to unambiguously identify the word"; "every
  passphrase generates a valid seed (and thus a deterministic wallet) but
  only the correct one will make the desired wallet available". Checked
  2026-12-03: bkb, BIP 39, Generating the mnemonic, Wordlist, From mnemonic
  to seed.
- The last word of 12 carries 7 bits of entropy and the 4 checksum bits,
  and of 24, 3 bits and 8, so 2^7 = 128 and 2^3 = 8 of its 2048 values are
  valid (computed from BIP 39's table). One wrong word among the others
  leaves a given last word valid with probability 1/16 for 12 words and
  1/256 for 24 (inferred, taking the hash's checksum bits as uniform).
- bip39 3.0.0 ships the same English list as 2.2.2: 2,048 words, sorted,
  3 to 8 letters, SHA-256
  2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda as
  BIP 39's `english.txt`, each unique by its first 4 letters. No word
  begins with `x`. The most words sharing one first letter is 250, two
  letters 48, three 13. On average 3.12 letters, at most 4, leave 4 or
  fewer matches. Six words leave more than four matches when typed in
  full, themselves included: `act` (5 words), `can` (8), `car` (7), `cat`
  (5), `man` (6), `win` (7).
  Checked 2026-12-03: bip39 3.0.0 and 2.2.2 `src/language/english.rs`,
  `src/language/mod.rs:240`; counted over the list.
- bip39 3.0.0's `Mnemonic` prints only its language through `Debug` and
  its words, space-separated, through `Display`. Checked 2026-12-03: bip39
  3.0.0 `src/lib.rs:791` and `:803`.
- Tender's `Mnemonic::entropy` converts the mnemonic with an empty passphrase
  (`to_seed_normalized("")` -> `NodeEntropy::from_seed_bytes`, Tender
  `8b1a9de` `crates/node/src/mnemonic.rs:346-358`, `:602-659`), matching BIP
  39 (`From mnemonic to seed`): "If a passphrase is not present, an empty
  string \"\" is used instead." and "To create a binary seed from the
  mnemonic, we use the PBKDF2 function with a mnemonic sentence (in UTF-8
  NFKD) used as the password and the string \"mnemonic\" + passphrase (again
  in UTF-8 NFKD) used as the salt. The iteration count is set to 2048 and
  HMAC-SHA512 is used as the pseudo-random function. The length of the
  derived key is 512 bits (= 64 bytes)." Checked 2026-12-21 with `bkb` and
  Tender `8b1a9de`.
- A channel peer that publishes a revoked commitment can be punished only
  until its `to_local` output's `to_self_delay` passes, by a node that is
  running: BOLT 3, Commitment Transaction Outputs, `to_local` Output: "It
  can be claimed, without delay, by the other party if they know the
  revocation private key", and otherwise after `to_self_delay` by the
  owner. Checked 2026-12-03 with bkb.
- An LSP calls a client's webhooks when the client is not connected and a
  payment is incoming, an HTLC is within 24 blocks of a timeout that would
  close the channel, the LSP wants liquidity back, or an onion message
  waits; no notification is defined for a revoked commitment. Checked
  2026-12-03 with bkb: bLIP-55 (LSPS5), Webhook Call and Webhook
  Notification Methods.
- Two seeds under one store id get separate VSS stores. ldk-node signs
  VSS requests with a key derived from the seed (m/877'/139'), and
  vss-server's signature authorizer takes the hex public key as the
  request's `user_token`; every row is keyed by
  `(user_token, store_id, key)`, and get, put, delete and list all filter
  on both. A wrong seed therefore cannot read, overwrite or delete the
  intended seed's keys (inferred), and leaves a store of its own on the
  server. Checked 2026-12-03: ldk-node `src/io/vss_store.rs:78`, `:79`,
  `:1005` to `:1023`, `src/builder.rs:865` (fork 6c0cd1a); vss-client-ng
  0.6.0 `src/headers/sigs_auth.rs:35`; vss-server `server/src/main.rs:111`,
  `auth-impls/src/signature.rs:86`,
  `impls/src/postgres/sql/v0_create_vss_db.sql:10`,
  `impls/src/postgres_store.rs:396`, `:482`, `:536`, `:697` (4063706).
- On a v1.x image ESP-IDF v5.5.2's `bootloader_random_enable` resets the
  ADC, then sets `HP_SYS_CLKRST` `reg_adc_apb_clk_en` and `reg_adc_clk_en`,
  powers the analog I2C peripheral group through the PMU and enables the
  analog I2C master's clock, sets the regi2c `ENT` bit and SAR1's
  calibration, a one-entry pattern table on channel 10, `LP_ADC`
  `sar1_dig_force` to hand SAR1 to the digital controller, `ADC`
  `xpd_sar1_force` to 3 (on) and `sar_clk_gated`, and the controller's
  timer (`timer_sel`, `timer_target` 100, `timer_en`). `trng_ll_enable`
  runs only when the minimum revision is v3.0 or later, and this build's
  is v0.1. Each memory-mapped field reads back through its register; the
  analog I2C read that reaches `ENT` is marked "don't use in application".
  `bootloader_random_disable` clears the trigger, `ENT` and the
  calibration and hands SAR1 back to the ULP; in the application only
  `nvs_sec_provider` calls it, which the firmware does not link
  (inferred from its configuration). `adc_apb_periph_claim` resets the ADC
  on its first claim, which `bootloader_random_enable` does not count, and
  the last release gates its clock. Checked 2026-12-03: ESP-IDF v5.5.2
  `components/bootloader_support/src/bootloader_random_esp32p4.c:25` to
  `:88`, `components/hal/esp32p4/include/hal/adc_ll.h`,
  `components/hal/esp32p4/include/hal/regi2c_ctrl_ll.h:36`,
  `components/esp_hw_support/adc_share_hw_ctrl.c:203` to `:226`,
  `components/esp_adc/adc_oneshot.c:283`, the build's `sdkconfig.h`
  (`CONFIG_ESP_REV_MIN_FULL` 1). The TRM's register descriptions were not
  checked.
- The fields' registers on a v1.x P4, from ESP-IDF v5.5.2's `hw_ver1`
  register headers: `HP_SYS_CLKRST` at `DR_REG_HPPERIPH1_BASE + 0x26000`,
  `reg_adc_apb_clk_en` bit 5 of `SOC_CLK_CTRL2` (+0x1c) and
  `reg_adc_clk_en` bit 0 of `PERI_CLK_CTRL23` (+0xa0); `ADC` at
  `DR_REG_HPPERIPH1_BASE + 0x1e000`, `sar_clk_gated` bit 5 and
  `xpd_sar1_force` bits 26 and 27 of `CTRL_REG` (+0x0), `timer_sel` bit 11
  and `timer_en` bit 24 of `CTRL2` (+0x4); `LP_ADC` at
  `DR_REG_LPPERIPH_BASE + 0x7000`, `sar1_dig_force` bit 31 of `MEAS1_MUX`
  (+0x10); `LPPERI` at `DR_REG_LPPERIPH_BASE`, `ck_en_lp_adc` bit 23 of
  `CLK_EN` (+0x0), 1 at reset, which `adc_ll_set_power_manage` clears as
  it powers SAR1 off. The `hw_ver3` headers give the same base addresses,
  offsets and bits for all six registers. The accessors in `adc_ll.h` are
  `static inline`; esp-idf-sys 0.38.1's bindings carry the two base
  addresses and none of the fields. Checked
  2026-12-03:
  `components/soc/esp32p4/register/hw_ver1/soc/hp_sys_clkrst_reg.h:605`,
  `:647`, `:2548`, `:2555`; `adc_reg.h:17`, `:52`, `:109`, `:128`, `:163`,
  `:177`; `lp_adc_reg.h:97`, `:104`; `lpperi_reg.h:17`, `:73`;
  `reg_base.h:10`, `:12`, `:110`, `:120`, `:147`, `:154`, `:200`;
  `adc_ll.h:610` to `:625`; the build's `bindings.rs`.
- ESP-IDF sets no clock gate before it touches `HP_SYS_CLKRST` or
  `LPPERI`: `bootloader_random_enable` begins by writing the ADC's reset
  and bus clock bits in `HP_SYS_CLKRST`, in the bootloader as in the
  application, and `adc_ll_set_power_manage` writes `LPPERI`'s
  `ck_en_lp_adc` directly. `HP_SYS_CLKRST`'s first register holds a
  `reg_clk_en` bit, 1 at reset, described only as "Reserved"; nothing in
  ESP-IDF writes it (inferred from a search of its sources). Checked
  2026-12-04: ESP-IDF v5.5.2
  `components/bootloader_support/src/bootloader_random_esp32p4.c:27`,
  `:28`; `components/hal/esp32p4/include/hal/adc_ll.h:546`, `:558`,
  `:617` to `:637`; `hw_ver1/soc/hp_sys_clkrst_reg.h:14` to `:21`. In
  v5.5.6 the application's reset goes through `sar_periph_ctrl_adc_reset`,
  under `ADC_BUS_CLK_ATOMIC`; the bus and controller clock writes after it
  take none of their own, and the firmware holds the RCC lock around the
  whole call (spec 00, Evidence). Checked 2026-12-11: ESP-IDF v5.5.6
  `components/bootloader_support/src/bootloader_random_esp32p4.c:28` to
  `:37`, `components/esp_hw_support/port/esp32p4/sar_periph_ctrl.c:127` to
  `:132`.
- On the board, 2026-12-03, the check reads every field on after
  `bootloader_random_enable`. An image that skipped the call reads
  `sar1_dig_force` and `timer_en` off and the rest on, as
  `bootloader_random_disable` hands SAR1 back to the ULP and stops the
  trigger but leaves the clocks and SAR1's power as enable set them.
- esp-idf-svc 0.53.0's `EspDefaultNvsPartition::take` is
  `take_with(true)`, which on `ESP_ERR_NVS_NO_FREE_PAGES` or
  `ESP_ERR_NVS_NEW_VERSION_FOUND` from `nvs_flash_init` logs a warning,
  calls `nvs_flash_erase` and initialises again; `take_with(false)` returns
  the error. ESP-IDF's `nvs_tool.py` parses a partition read out of flash
  and prints its blobs. Checked 2026-12-04: esp-idf-svc 0.53.0
  `src/nvs.rs:88` to `:103`, `:268`; ESP-IDF v5.5.2
  `components/nvs_flash/nvs_partition_tool/README.rst`.
- ESP-IDF's NVS erases an entry whose header fails its CRC or type
  check when it loads an active page and when it loads a full one, and
  when `findItem` passes over it, and then goes on as if it were not there;
  reading a variable-length item, as a blob's data is, erases it and
  returns `ESP_ERR_NVS_NOT_FOUND` when its data fails its CRC. Checked
  2026-12-04: ESP-IDF v5.5.2 `components/nvs_flash/src/nvs_page.cpp:687`
  to `:694`, `:767` to `:774`, `:954` to `:960`, `:278` to `:285`;
  `nvs_types.cpp:46`.
- Coinkite's advisory: "A firmware bug in affected releases caused
  weakened seed generation", on Mk2 and Mk3 from 4.0.1 (March 2021) and on
  later models before their fixed releases; "If you entered at least 50
  fair and independent rolls, and the rolls were not recorded or exposed,
  we do not consider the resulting seed at risk from this RNG issue
  alone." The advisory names no cause; reports that seeds came from a
  software fallback instead of the hardware RNG are secondary. Checked
  2026-12-03: https://blog.coinkite.com/coldcard-mk3-seed-generation-warning/
  (published 2026-07-30).

## Open Questions

- **Backup check on mainnet:** whether a node holding real funds asks for
  some words back before it starts. Settled before mainnet.
- **15, 18 and 21 words:** import takes 12 or 24. Settled when someone
  needs another count.
- **Several seeds:** whether the board holds more than one seed, in slots
  `seed1` onwards, with a screen at boot choosing which node runs. Only the
  chosen node runs, so the others cannot punish a revoked commitment while
  parked (Evidence), and nothing on the board stops one seed running on two
  boards at once against one VSS store. An LSP's webhook could wake a
  parked node for a payment, but not for a revoked commitment (Evidence),
  so a parked node with channels still needs waking within
  `to_self_delay`. Settled by a milestone that wants it, along with the
  slot limit and how the choice is stored.
- **Erasing the seed:** a board handed on, or a mistyped import, needs NVS
  erased by hand. Settled if a board is ever handed on, with spec 02's
  Forgetting a network.
- **Adding entropy:** whether Create mixes in dice rolls or touch timing,
  as Coinkite's fix asks for, against a hardware RNG whose source the
  firmware checks. Settled before mainnet.
