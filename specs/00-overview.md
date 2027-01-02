# Spec 00: Overview

## Motivation

Tender firmware is a non-custodial Lightning node that runs on a
microcontroller. The keys and signing live on a device small enough to carry,
paying invoices without a phone or server holding funds for it. The node is
Tender's library (`tender-node`, https://github.com/sats-accepted/tender) over
`ldk-node` and LDK, in Rust.

The first board is the Waveshare ESP32-P4-WIFI6-Touch-LCD-3.5: an ESP32-P4 with
32 MB of PSRAM, 16 MB of flash, a microSD slot, and an ESP32-C6 for Wi-Fi. The
workspace layout leaves room for other chip families under `platforms/`.
`platforms/sim` is not a chip's firmware: it runs the screens and remote
control on the host over a made-up node, or over the real one (specs 01 and 05),
and the firmware never links it.

The node manages its channels and signs for itself. It persists channel state
to a VSS server, reaches Lightning peers over Wi-Fi, takes chain data from a
remote source, recovers from a crash at any point, and computes its own routes
over the public graph delivered by a Rapid Gossip Sync (RGS) server.

**Rejected: `no_std` on `esp-hal`.** Pure Rust on a stable toolchain would be
the simplest build, but `esp-hal` does not support the board's chip revision
(v1.3). Even on a v3 chip, Wi-Fi through the C6 would rely on
`embassy-net-esp-hosted` over `esp-hal`'s unstable SDMMC driver, which has no
public P4 example. The board's factory firmware uses ESP-IDF's ESP-Hosted,
which joins a network from Rust.

**Rejected: upstream LDK's network graph.** Upstream LDK sizes its graph for
63,000 channels and 20,000 nodes on mainnet (60,000 channels in 0.2.8) and
stores each channel's announcement and both updates inline, which RGS never
fills. An empty 0.2.8 graph took 162 MB on desktop and aborted the board while
allocating 151 MB. Tender firmware builds LDK from a fork (branch `wallet-0.3` of
https://github.com/amackillop/rust-lightning, on v0.3-rc5 with LSPS2 and
splicing patches; External evidence) that lets the caller size the graph, boxes
gossip announcements and updates, drops x86-64 cache-line alignment under
`compact-graph` (enabled via `tender-node`'s feature of that name, shrinking
`ChannelInfo` from 384 B to 208 B so the pre-reserved 65,536-bucket mainnet
channel table fits in ~14.2 MB of PSRAM), and counts `lightning-net-tokio`
connections with a mutex on targets without 64-bit atomics.

**Rejected: plain LDK as the node's base.** Plain LDK leaves persistence
ordering, event handling, sweeping, the on-chain wallet, and the LSP client to
the caller, where integration mistakes lose funds. `ldk-node` provides that
integration with BDK and LSPS2; copying its patterns into plain LDK would
freeze them and require porting fixes by hand. Plain LDK would omit tokio and
produce a smaller image by an unmeasured amount, though LDK's `lightning` crate
is already the dominant share of the binary (inferred). Tender firmware builds
`tender-ldk-engine` (vendored inside `sats-accepted/tender`)
that sizes the graph, configures the RGS timeout and bounds, skips graph
persistence, bounds Esplora responses, and avoids 64-bit atomics in `VssStore`
and RGS counters. Its TLS uses
`rustls` over `aws-lc-rs`, built from `espidf` forks
(https://github.com/amackillop/aws-lc-rs on 0.48.0,
https://github.com/amackillop/aws-lc on v5.16.0) because upstream passes
`-pthread` (rejected by ESP-IDF's GCC), falls back to `/dev/urandom` (absent on
ESP-IDF), and includes socket and terminal headers absent from the toolchain
(External evidence).

**Rejected: Tender firmware's own integration over `ldk-node`.** Tender drains
and records `ldk-node`'s events and implements the one-LSP policy Tender
firmware shares: zero-conf opens and splices, zero-fee commitments, no anchor
fee reserve, a single balance, and spending fee limits. Keeping that policy in
Tender avoids maintaining a second copy of persistence and event-handling rules.

**Rejected: seeding a software DRBG once and turning the ADC source off.**
ESP-IDF suggests this when the ADC cannot stay on. LDK already derives its
random stream from its seed and start time, but TLS (`rustls`/`aws-lc-rs`),
BDK, and `ldk-node`'s key generation read the system RNG, so a DRBG would have
to replace the system RNG for all of them (inferred from their build, not
traced call by call). Keeping the SAR ADC noise source on reserves the ADC for
the RNG while the node runs; its power draw is unmeasured.

**Rejected: state on the device.** Keeping state only in VSS
(`lightningdevkit/vss-server`) on every network lets the node run without local
storage and survive both resets and a lost board, provided the seed survives
and no second board runs on it. The trade-off is trusting the server for
availability and freshness (Boundaries & constraints). A local store on microSD
or flash would also require a mounted filesystem under `ldk-node` and
measurements of wear and write stalls.

**Rejected: forcing the core to `no_std` on ESP-IDF.** The device has `std`,
and LDK's `std` feature does not change graph data layout; a `no_std` core
would save nothing and make desktop and device measurements incomparable.

## Behaviour

- No log, panic message, `Debug` impl, or console output carries the node's
  keys, but for a regtest image's shots of the seed screens (spec 05).
- The node's keys come from a BIP 39 seed set up on the screen (generated or
  imported) and stored in NVS (spec 03), so every boot of a board is the same
  node. A node image is built without any network or service endpoint: it takes
  them from the board's config partition and does not start the node unless
  that holds a valid configuration (Config partition).
- To send Lightning payments, the device scans BOLT 11, BIP 321, or LNURL-pay
  QR codes with its camera, or types a Lightning Address or LNURL-pay target on
  screen, including sending the full spendable balance (specs 01 and 06).
- The node uses Tender's default fee limits: `max_liquidity_fee` at 2%
  proportional (no total cap), `max_splice_in_fee_rate` at 25 sat/vB,
  `max_splice_in_fee_share` at 30%, `max_sweep_fee_rate` at 25 sat/vB,
  `max_sweep_fee_share` at 30%, `max_close_fee_rate` at 25 sat/vB with
  `allow_close_fee_above_limit` on, and `max_routing_fee` unset (defaulting to
  1% + 50 sat). `max_onchain_send_fee_rate` is set to 25 sat/vB, above Tender's
  default of 15; because every on-chain send submits `FeeSelection::Custom` (which
  Tender never checks against the cap), it drives only the over-cap warning on
  `Confirm` (spec 01). Once a channel exists,
  Tender automatically splices confirmed on-chain deposits into it, so
  `max_splice_in_fee_rate` and `max_splice_in_fee_share` spend funds without
  user confirmation. While an invoice recorded as needing bought capacity is
  unpaid and unexpired, a deposit waits at most until its newest coin reaches
  about 6 confirmations. Automatic sweeps of released closed-channel outputs
  use `max_sweep_fee_rate` and `max_sweep_fee_share` as static startup policy
  (deferring fresh and orphaned sweeps when exceeded and capping live RBF bumps
  at `max_sweep_fee_rate`), while `max_close_fee_rate` applies to a unilateral
  force-close made by the node and to its claims on that close's payments
  (Failure modes).
- State that an outgoing message depends on must be durable before the message
  leaves the device.
- The node stores wallet state and scorer in VSS, keeping only its seed on the
  device. The network graph stays in memory only (`persist_network_graph =
  false`): startup skips reading any persisted `network_graph` key and
  constructs a fresh graph pre-reserved for 8,000 nodes (16,384 buckets) and
  28,673 channels (65,536 buckets), while background processing skips
  serialising and writing the graph on hourly pruning and shutdown (keeping
  stale-channel pruning and failed-payment updates active). Runtime RGS limits
  cap the graph at 28,671 channels, 7,167 nodes, 4 MiB snapshot bodies, 512 B
  feature vectors (live mainnet and mutinynet RGS v2 `default_node_features`
  reach 253 B for LND feature bit 2023), and 4 node addresses per node (per-entry containment skips
  oversized untrusted gossip features/addresses while server-controlled caps
  reject atomically, with in-place full-snapshot replacement on over-cap
  deltas). A channel monitor update goes to VSS only after the `ChannelManager`
  state written before it, and is durable once the server acknowledges it; until
  then LDK keeps the channel frozen and sends nothing that depends on the
  update.
- The hardware till (and `platforms/sim --live`, which shares `crates/runtime`)
  sets Tender's `max_activity_entries` to 1,000, leaving desktop Tender's
  10,000 default untouched. Once older entries fold into checkpoints, rows
  beyond the 1,000-entry window are permanently deleted from VSS
  `tender/activity` across every surface sharing that store, while on-chain and
  channel balances stay exact (and auto-sweep reconciliation reads
  `Wallet::payment` independently of the feed). `max_activity_entries` is a
  pruning trigger on persisted foldable rows rather than a hard RAM cap:
  pending, unfinalised, or unpriced rows do not fold until settled, and
  restoring a larger store scans its existing rows before pruning runs.
- The node sets every channel peer a `to_self_delay` of 1,440 blocks (about ten
  days; LDK's default is 144). After a revoked commitment confirms, the node
  has 1,440 blocks to come online and claim the peer's output (Boundaries &
  constraints), since an offline board is the normal case and no watchtower
  watches for it. An LSPS2 LSP caps the delay (`max_client_to_self_delay`) and
  `ldk-node` skips offers below its own delay; the development LSP caps it at
  1,440 (LDK and `lnd` cap peer delays at 2,016; External evidence).
- The device reaches the network through the C6 on 2.4 GHz Wi-Fi only, with
  credentials entered on screen and kept in NVS (spec 02).
- NVS also keeps the device's mode (a shop's till or a personal wallet) under
  `mode`, its local currency under `currency`, whether a till hides its
  balance under `hide_bal`, and whether a shop till flips its customer-facing
  receive QR under `flip_qr`, in the `tender` namespace, each one byte, chosen on
  screen (spec 01), and the shop till's auto-sweep record under `sweep` (35 to
  290 bytes: version byte `0x01`, enabled flag byte, 32-byte `StoreIdentity`
  binding the record to this seed, network and VSS URL, and 1 to 256 UTF-8 bytes
  of target text, written in one `nvs::put` call). Main alone reads and writes
  them.
  A corrupt `sweep` value is treated as damaged rather than absent so it cannot
  silently pass as unset; an I/O read failure latches a reload repair so
  `SetPin`, `RemovePin`, and mode changes re-read and repair `sweep` first and
  refuse while it stays unreadable. On boot, main erases `sweep` if its
  32-byte identity differs from the current wallet's `StoreIdentity` (so a
  replaced seed or network never inherits an old destination) and durably writes
  `enabled = false` if the owner PIN is unset or damaged or the mode is Personal
  Wallet. If that boot repair write fails, main refuses both setting a PIN and
  switching to Shop Till mode until the repair write succeeds, so a subsequent
  reboot can never silently reactivate an un-repaired record. Removing the owner
  PIN or switching to Personal Wallet writes `enabled = false` to `sweep` first
  (before erasing `pin_on` then `pin`, or writing `mode`) and aborts the
  transition if that write fails.
  Any of the one-byte keys that is absent, unreadable or holds no known choice
  reads as Personal, as sats, as a shown balance or as an unflipped receive QR, the console saying
  why if it did not read, so a damaged setting never halts the boot. A board
  with a seed therefore runs as Personal until
  someone chooses otherwise, and is never asked. A board with neither a seed
  nor a readable mode opens the welcome screen (spec 03). A shop till with no
  seed connects to Wi-Fi, chooses its currency and is offered an owner PIN
  before it creates or restores its wallet (spec 03). A currency that is absent
  or does not read is asked for again there.
- A shop till may put off saving its words. Until it does, the board
  holds the only copy of the seed, so losing the board loses the funds (spec
  03, Failure modes).
- The firmware runs on chip revision v1.x; v3.x requires a separate build.
- The node starts and syncs the graph only once the wall clock is set. LDK's
  `KeysManager` keys its random stream for handshake keys and signing nonces
  from the seed and start time, so the start time must differ on every start.
  With `std`, LDK also subtracts two weeks from the system clock to check
  channel-update age, which wraps near 1970 without overflow checks (rejecting
  every update) or panics with them.
- An RGS snapshot older than about one week applies no channel updates because
  RGS backdates each update by a week before LDK's two-week age check; when
  given the current time (as `ldk-node` does), RGS refuses snapshots older than
  two weeks outright.
- At startup, before anything draws randomness (TLS, wallet), the firmware
  re-enables the RNG's SAR ADC noise source and keeps it on while the node
  runs. Nothing else uses the ADC.
- Flash holds Tender firmware's partition table: NVS, the node slot, the
  `freshness` NVS partition (Freshness partition), the `config` partition,
  `otadata`, and an updater app that rewrites the node slot from microSD
  (spec 04).
- Node images execute code from flash (`CONFIG_SPIRAM_XIP_FROM_PSRAM=n`),
  leaving ~27 MB of PSRAM free (inferred pending on-device measurement) for the
  bounded mainnet network graph; the updater also executes from flash (spec 04).
- Every Rust allocation comes from PSRAM; ESP-IDF's C components keep their own
  placement, preferring internal RAM for small allocations.
- Every 2 minutes while the node runs, each status line logs heap counters and,
  on one line, the least free stack and stack size of the freshness thread,
  the main task, the node thread, tokio's threads (one combined minimum), and
  the UI thread.
- A shop till with a local currency fetches its exchange rates (spec 01) once
  the node runs, never on regtest. The fetcher's thread asks only while the
  screen is lit, the Wi-Fi link looks up and no update or halt is stopping the
  node: five minutes after an answer, one minute after a failure, and at once
  if that long has already passed. It is never joined; a restart cuts off a
  request in flight. Its 64 KiB stack is in PSRAM, at priority 1, and the
  thread `bitreq` starts to time a request out inherits both, but for the size,
  which is `std`'s 256 KiB. Priority 1 preempts the node's threads.

### Shared runtime

The node's loop, its handling of the screens' requests and the rules for how a
start takes the VSS store's lease live in `crates/runtime`. The firmware and the
live simulator (spec 05) each give it their platform: threads, randomness, the
key-value store, the freshness cell, the way to the UI and what a lost lease
does.

### Config partition

The partition named `config` (spec 04, The partition table) holds the network
and the five service endpoints: the VSS URL, Esplora URL, RGS URL, LSP node ID
and LSP address. `just flash-config` writes it over USB and leaves every other
partition as it is; a card update does not touch it.

Version 1 is the whole 8 KiB partition, with little-endian integers:

| Offset   | Size | Field          | Value                                              |
|----------|------|----------------|----------------------------------------------------|
| 0        | 8    | magic          | ASCII `TENDERCF`                                   |
| 8        | 1    | version        | 1                                                  |
| 9        | 1    | network        | 1 mutinynet, 2 regtest                             |
| 10       | 2    | reserved       | zero                                               |
| 12       | 4    | payload length | at most 8,172                                      |
| 16       | 4    | CRC-32         | IEEE 802.3, over bytes 0 to 15, then the payload   |
| 20       |      | payload        | the five strings, each a 2-byte length, then bytes |
| after it |      | padding        | `0xFF` to the end of the partition                 |

- The strings are in the order VSS URL, Esplora URL, RGS URL, LSP node ID, LSP
  address, with no bytes left over in the payload.
- Every string is printable ASCII without spaces.
  - A URL is 1 to 512 bytes, starts `http://` or `https://`, names a host that
    is not a bracketed IP literal, has no `@`, `?` or `#`, and any port is 1 to
    65535. The Esplora and RGS URLs do not end with `/`.
  - The LSP node ID is 66 hexadecimal digits starting `02` or `03`, and must
    also be a public key on the curve.
  - The LSP address is 1 to 256 bytes of `host:port`, the port 1 to 65535. The
    host is a bracketed IPv6 address, or ASCII letters, digits, `.`, `_` and
    `-`; a `.onion` host is 56 base32 characters before the suffix.
- There is no mainnet code, and any code but 1 or 2 is refused. Enabling
  mainnet requires `https://` endpoints (TLS) for VSS, Esplora, and RGS in
  `crates/config` and `tender-node`.
- A regtest image (spec 05) refuses a configuration for any other network. A
  fused release image (`--features fused`) forbids `remote` and `regtest` at
  compile time and refuses `Network::Regtest` in the config partition at
  runtime.
- Version 2 is the authenticated config partition required by fused release
  images (`--features fused`). Its layout matches version 1 with version byte
  `2`, maximum payload 8,108 bytes, and a 64-byte Ed25519 signature appended
  immediately after the payload (covered by the CRC-32). The signature covers
  ASCII `tender config v2` followed by header bytes `0..16` and the payload. A
  fused node embeds 1 to 3 distinct RFC 8410 Ed25519 SPKI DER public keys via
  `TENDER_FW_CONFIG_KEY` or `TENDER_FW_CONFIG_KEYS` and rejects unsigned
  version 1 images (`Unauthenticated`) and invalid signatures
  (`InvalidSignature`). `tender-fw-config-host --sign-key <pkcs8-der>` writes
  version 2 and refuses `--network regtest`.
- An unfused node image reads every earlier unfused config version; a fused
  node image requires authenticated version 2 (and any later authenticated
  version), so card updates never strand a fused board whose `config` cannot
  be reflashed over USB.
- An optional support email address (`TENDER_FW_SUPPORT_EMAIL`) may be baked
  into the node image at build time for the offline diagnostic Support QR
  (spec 01). Unset or empty means none (the default for unfused DIY builds,
  with no hardcoded fallback). Any non-empty value is validated at build time
  as strict printable ASCII without spaces, 1 to 64 bytes, with one `@`,
  `[A-Za-z0-9._+-]` local part (no leading, trailing, or doubled `.`), and at
  least two DNS labels ending in a two-or-more letter ASCII TLD; invalid or
  over-long values fail the build. Because the address lives in the node image
  rather than `TENDERCF`, it reaches already-fused boards via microSD
  `TENDER/UPDATE.BIN` and stays available on config-partition halts.

The boot reads the partition once, before the screen starts, so the screen
names the configured network, or none if the configuration did not load. Under
`--features fused`, startup first reads the ESP32-P4 security eFuses
(read-only, zero eFuse writes) and refuses to boot or touch `nvs_keys` unless
Secure Boot v2 and Release-mode Flash Encryption are active in hardware (on
unfused builds it logs those eFuses and halts only if the eFuse read itself
fails). It acts on a config failure only after checking the version floor and
marking the image valid (spec 04), so that on unfused boards flashing a
configuration over USB boots the same image, and on fused boards an update
missing the board's config signing key can still be recovered via a subsequent
card update from the config halt's Update button, before reading the seed or
the count of boot restarts. The halt takes no restart, and its screen has the
Update button and no Wi-Fi button.

### Freshness partition

The partition named `freshness` (spec 04, The partition table) is 128 KiB of
NVS, apart from `nvs`, for the record of the newest state the node has stored.
A store is named by its 32-byte identity.

- A store's two NVS keys are 15 ASCII characters: `f` for its record, or `s` for
  its marker that a record was written, then the first 14 characters of the
  identity's unpadded base64url.
- A record is 82 bytes: the identity, then 50 bytes of freshness state. The
  marker is kept in `nvs`, so that losing `freshness` alone does not lose it.
- Neither marker nor record means the store has none yet. A marker without a
  record, a record of another length, or one naming another identity is refused.
- A takeover request is 40 bytes: the identity, then the lease epoch to take
  over, big-endian and at least 1. A new-store request is the identity alone.
  They are kept in `nvs` under `vss_tk` and `vss_new`.
- A start takes over at that epoch if a takeover request names its store. Else
  it initialises an empty store if a new-store request names it and it has
  neither marker nor record. Else it starts normally, creating no store.
- The partition is initialised without erasing it: one that ESP-IDF finds full
  or of a newer format halts the boot, after the image is marked valid (spec
  04), with ESP-IDF's error. Under `--features fused`, both `nvs` and
  `freshness` bypass `nvs_flash_init()`, read XTS keys from an `nvs_keys`
  partition marked `encrypted`, generate keys once only if every physical byte
  of `nvs_keys` reads `0xFF`, fail closed without erasing on any other error,
  and zeroize `nvs_sec_cfg_t` before returning.
- The record is written before the marker.
- One thread, its 8 KiB stack in internal RAM, reads and writes the records and
  markers, as LDK Node asks for them from threads whose stacks are in PSRAM
  (Boundaries & constraints).
- A takeover request is erased before the node that uses it starts, so it is
  used at most once. A failed erase halts the boot.
- A new-store request is written before the seed of a wallet the board creates,
  not one it restores, and is erased at a boot that finds the store has a
  record or marker.
- A board keeps a 32-byte device ID in `nvs` under `dev_id`, drawn from the RNG
  at the first boot that finds none. A boot that cannot read it, finds another
  length, or finds the RNG's entropy source off while drawing one halts.

The live simulator has no flash partition. Its `FileFreshnessCell` keeps each
store's record in a file of its own under `freshness/` in the state directory,
replaced atomically and synced on a dedicated FIFO storage thread (so async
calls never block the Tokio worker and writes land in submission order), and
keeps the marker in its file-backed NVS. The record is written before the
marker, so a kill between the two leaves no marker without its record. Losing
`freshness/` alone halts the node, as losing the partition does.

## Failure modes

Every mechanism inherits one rule: a reset can come at any instruction, and the
node must come back without losing what it signed.

- **Persistent unreadable `sweep` key in NVS:** if NVS I/O errors keep `sweep`
  unreadable across boots, `SetPin`, `RemovePin`, and mode changes refuse
  rather than risk reactivating an unreadable enabled record; the node still
  boots and receives without sweeping. Recover by erasing NVS over USB
  (`espflash erase-region 0x9000 0x6000`) and restoring the seed from its
  backup words (spec 03).
- **Balance `uncounted` holds off automatic sweeps:** Tender sets
  `BalanceReading.uncounted` on unreadable or missing outgoing, closing, or
  splice-in records, closing, mutating, or closed-channel balances, or
  unattributed locked coins (spec 01, External evidence). Because the runtime
  cannot distinguish an unreadable outgoing payment from the other `uncounted`
  conditions, automatic sweeps pause until `uncounted` and pending outgoing
  amounts both clear (which after a force-close can last up to 4,038 blocks,
  or longer while an orphaned output waits under the sweep fee-rate limit,
  fee-share limit, or uneconomic check). The till keeps receiving
  normally and funds can still be sent manually.
- **Transient sweep retries exhausted:** after 3 transient failures (30 s,
  2 min, 10 min), background sweeping stops retrying until a new incoming
  payment, lagged event stream, or policy change arrives.
- **Unresolved sweep record never appears:** if an admitted sweep is unfollowed
  and `Wallet::payment` keeps returning `Ok(None)` or a non-fail-stop read
  error, the runtime retains ownership and holds off further automatic sweeps
  until a terminal state appears or the node restarts.
- **NVS write failure after policy revocation:** `RemovePin` and mode changes
  revoke the live `SweepControl` generation before writing NVS, so if the NVS
  write fails sweeping stays paused in memory for this boot but can resume
  after a reboot unless the policy is repaired.

### VSS connectivity and writes

The node needs VSS to start and run, and a wall clock within 24 hours of the
server's because every request signs the time. When a VSS write still fails
after `VssStore`'s retries (up to about 5 minutes):

- A monitor write is not retried; its channel stays frozen until restart.
- A `ChannelManager` write, or a scorer write at shutdown, panics
  `tender-ldk-engine`'s background processor, aborting the firmware and
  rebooting the board.
- Any other scorer write is logged only (the network graph is RAM-only and is
  never written to VSS).

At startup, `VssStore` reads the freshness record, takes the store's lease and
checks the store against the record, then Tender reads its `tender` schema key
and builds `ldk-node`. If that fails, startup fails: the firmware logs the
error, shows the halt screen (spec 01), drops Wi-Fi, and waits for a reset or a
request from that screen: setup (spec 02), update (spec 04) or a recovery
(Store lease and freshness). If it outlasts the start's 60 s (below), which
cuts the retries short, the firmware writes a one-shot marker and restarts so
the detached start and Tokio runtime are killed before the next boot shows the
halt screen (cleanup of a dropped start has no time bound, the node can still
run and broadcast under a halted screen, and its PSRAM stays pinned; below).

If Tender's event loop ends (`Wallet::events_ended()`), the first balance read
fails after `VssStore` retries, or a local `status()` read fails (runtime shut
down), the firmware halts with that cause and calls `Wallet::stop()`. Any
unconsumed balance-read failure during shutdown is logged once the reader
stops.

### Store lease and freshness

The node holds its store's lease under the board's device ID, and renews it
while it runs. A start the store refuses halts with the cause, and the board
does not retry it by itself:

- Another device holds the lease, or the store holds data and was never leased.
  The error names the lease epoch. A board whose `nvs` was erased has a new
  device ID, so it is another device to its own lease. With an epoch of at least
  1, the halt screen offers a takeover at that epoch. A store never leased
  offers nothing.
- The store is empty and no new-store request names it: a restored seed with no
  store, a wiped server, or a changed VSS URL. The halt screen offers to start a
  fresh store, which is safe only if the seed has no channels. A board with a
  record or marker for the store erases the request at its next boot (Freshness
  partition), and the halt repeats.
- The store is behind or diverged from the freshness record, or the record
  cannot be read. Nothing resets the record, and the screen offers no way past.
  After a server wipe on purpose (its `vss_db`, `vss_store_leases` and
  `vss_key_fences` all cleared), both `freshness` and `nvs` must be erased,
  which loses the seed and the owner PIN, and the seed restored; the store is
  then empty, as above.
- The server does not implement leases.

A person confirms either way past on the halt screen (spec 01), after the owner
PIN where one is set (spec 07). Main then zeroes the count of boot restarts,
writes the takeover or new-store request for the stored seed's store (Freshness
partition) and restarts. A failed read or write is shown on the halt screen,
which offers the same recovery again.

A store written by an image without leases is never adopted: it has no
freshness manifest and its values are not sealed with their versions.

When a write or renewal shows that the lease is lost, `VssStore` panics, which
resets the board. The next start does not take the lease back from another
device.

`Wallet::stop` waits up to 200 s for VSS writes before it releases the lease,
longer than the 100 s an update restart waits for the node (spec 04). The board
then restarts with the lease held, and takes it back under the same device ID.

A response over 8 MiB is refused. Because the network graph is RAM-only
(`persist_network_graph = false`), stored-graph reads cannot hit this cap.

### Fail-stop on unknown-outcome store writes

If a payment-store write or an on-chain locked-coin/owner write fails or is
abandoned, its outcome is unknown and `ldk-node` fail-stops: it refuses all
further sends, splices, and lock mutations, stops itself, and calls the
firmware's fail-stop handler once on the failing thread (which may hold a
payment lock, the lock-record lock, or run inside `Drop`; External evidence).
Because lock records mutate during splice-in, startup, and post-sync sweeps, a
node that never sends can still fail-stop.

The handler records the fail-stop, with its I/O cause message shortened to 160
characters, sets a latch the UI thread reads, and wakes the boot-deadline
thread, the node thread, and in-flight wallet calls without taking the
boot-phase lock; it never logs, blocks, or calls the wallet (logging there
would nest the console lock under `ldk-node`'s lock). The node thread checks
for fail-stop before other checks (about once a second, and before and after
requesting an address) so it answers no request after a fail-stop. Once the
latch is set, the node clears the answers it retains rather than sending them,
and the UI discards any node answer it receives, so the halt takes precedence.
Main drops its own answers to sends unsent, and the UI discards its other
refusals of node requests, which is safe because the halt screen replaces the
screen that waited for them. The wakeup cancels in-flight wallet start, lock
report, status read, follower join, and address calls, detaching their blocking
tasks on the runtime so slow VSS writes cannot delay the halt. While waiting
for the first balance, the boot-deadline thread wakes immediately to show the
halt screen and the node thread stops the wallet within 1 s. The firmware halts
with the fail-stop cause (or an unrecorded fail-stop if the cause is still
unstored when the halt reads it), logging it and any superseded reason;
cancelled calls discard their own errors and an abandoned start is logged.

`Wallet::stop` then lets Tender finish its current event, awaits `ldk-node`'s
async fail-stop task, skips draining detached write tasks on fail-stop, and
returns `NotRunning` (with `quiescent` reporting whether `ldk-node`'s own tasks
joined). Because the firmware also cancels in-flight start, status, lock,
address, and send calls early on fail-stop, detached futures can still poll
tokio timers (which panics after `shutdown_timeout` stops the time driver,
rebooting out of the halt screen; inferred). After a fail-stop, the firmware
therefore leaks the runtime (`core::mem::forget`) until reset (External
evidence). Stopping a node while VSS is down can itself raise a fail-stop when
`ldk-node` abandons a retrying lock write (after 5 s with no background task
ending, or 30 s later for the event handler); the already-shown halt stands and
the runtime is leaked if the cause is set before `Wallet::stop` returns (if set
during runtime shutdown, `ldk-node`'s stop has already run; inferred).

The firmware builds the node once per boot and never auto-restarts on a
fail-stop halt (preventing boot loops on a broken store). A manual reset builds
afresh from VSS. The new session takes the lease at a new epoch, so the server
refuses a late write from the stopped session (External evidence).

The boot deadline shares the fail-stop cell: a fail-stop recorded before the
deadline commits halts without restarting or logging a duplicate halt; one
recorded before the boot commits running prevents entering the running state or
clearing the restart count; one recorded after the deadline commits loses to
the deadline (restarting if retries remain, or logging after the deadline's
halt).

### Locked-coin owner records and store downgrades

At startup, `ldk-node` reads the record of who holds each locked coin and the
mark that the record was ever written. If either read fails after `VssStore`'s
retries, startup fails and the firmware halts ("store could not be read"; only
`ldk-node`'s log names the record); a reset retries.

A missing (beside its mark) or undecodable record does not fail startup:
`ldk-node` rebuilds it from the wallet's locks, keeping every locked coin
locked and allowing deposits to splice in again. Any locked coin not accounted
for by a splice LDK still lists becomes held (`Unattributed`): deposits cannot
use it (though a force-close can still spend it for fees), and it is freed only
once a spending transaction reaches 6 confirmations—which may never happen. A
coin from a listed splice that ends without spending it also becomes held. A
coin held mid-run shows on the status screen at the next balance read, while
the firmware logs one warning after a rebuild and on every subsequent start
while any coin is held (naming rebuild cause, count, and satoshi value), and
the status screen displays held satoshis as set aside and temporarily
unusable without suppressing the `uncounted` warning (spec 01; External
evidence; inferred).

Store compatibility and downgrade rules (for a wallet that opens no channel
itself, as Tender's does not):

- **Never delete the owner record or its mark.** Deleting the record alone
  holds usable coins (some permanently); deleting both makes startup treat the
  store as never having had a record, leaving only LDK's listed splices to
  protect locked coins.
- **Do not downgrade past owner tracking.** Nothing on the board prevents
  flashing an earlier build without owner tracking (spec 04's version floor
  cannot catch it while both images share version `0.0.1`). That older
  `ldk-node` ignores the record and unlocks locked coins not referenced by a
  listed splice or upon discarded funding / 1-confirmation spend, risking
  double-spending a coin already signed into an unconfirmed splice (External
  evidence; inferred). Moving back up to an owner-tracking firmware retains
  out-of-date locks (permanently if a closed channel's monitor was archived in
  between) and unlocks coins from unlisted splices signed by the older build.
- **Pre-`0624eff` owner-tracking downgrade:** an image that tracks owners but
  does not know `Unattributed` cannot decode a record with held coins; it keeps
  all locks, halts splice-ins, and leaves the record intact for a newer build.
- **Tender schema 6 downgrade:** starting on Tender `1a0dc7d` upgrades
  `tender / "" / schema_version` to 6 without altering older records (older
  v1–3 on-chain send records are still read, with omitted rates read as medium);
  any older schema 1–5 firmware refuses a schema-6 store at startup and names
  both versions (External evidence).
- **Bought-capacity invoice mark:** open invoices record whether capacity was
  bought (version 2 vs 1). An older build skips version-2 records (raising no
  expiry until paid or upgraded); an upgraded build sees version-1 records as
  unbought (so deposits do not wait for them, and a payment to an unmarked
  invoice can fail while a splice is on its way). Neither prevents claiming an
  arriving payment (External evidence).

### Ordered halt and shutdown drain

A running node halts in a fixed order:

1. The halt screen shows immediately and is reported once. Main refuses all
   further screen requests as halted except setup (spec 02), update (spec 04)
   and the PIN check that setup asks for (spec 07), routing send and fee-bump
   refusals through the retained send-answer slot (spec 01) so a waiting send or
   bump screen never spins indefinitely.
2. In-flight receive, send (or on-chain fee bump), and QR parse operations, the
   activity-page read and the shared quote lane (fee estimate, on-chain
   preflight, or fee-bump read) drain within one shared 60 s deadline
   (`HALT_DRAIN`), logging those that finish and abandoning any that outlast it.
   The page read and the quote lane record nothing, but each holds a blocking
   thread that aborting its task would not free. A request queued behind one is
   dropped. An in-flight send or fee bump is never aborted on Back or a new scan
   because Tender runs hand-over on a blocking thread and records direct or
   splice bumps in VSS before asking LDK (so a reset mid-bump reconciles on the
   next boot from Tender's VSS record). A newer parse, send, or fee bump
   replaces any active send or bump follower. An on-chain send or fee bump stops
   waiting early on a fail-stop (which already leaks the runtime); Tender's
   spawned splice-out task may still finish hand-over, with the same funds and
   state rules as an abandoned send below. A splice-out bump follower watches
   wallet events and polls every 3 s: `Next::Ended` halts the node,
   `Next::Lagged` re-reads once and ends as `Unknown` if still pending, and
   `OnchainPaymentBumpFailed` matching both send id and `bump_id` re-reads once
   before ending as `SpliceFailed`.
   - **Abandoned send (funds & state):** Tender's detached blocking task may
     still hand the send over after halt without the firmware logging it. LDK
     and VSS hold the payment record and channel state. If handed over, the
     payment settles to the payee or fails back (off-chain or on-chain), and
     the next boot's balance reflects the outcome (or shows `outgoing` pending
     until resolved). For BOLT 11, duplicate protection blocks resending while
     the payment is pending or succeeded, and a failed or unrecorded invoice can
     be paid again on rescan. For an on-chain send, rescanning the address mints
     a fresh `OnchainSendId`: Tender warns while an identical send is still in
     flight (subject to override and readable records), but treats a rescan
     after confirmation as a new payment. If hand-over did not happen, the
     wallet keeps the funds.
   - **Abandoned receive:** Tender's detached half may still record an invoice
     unlogged (a normal receive can take ~70 s). If still waiting for a
     splice-in to start, nothing is bought. A recorded bought-capacity invoice
     still delays deposits; if only the first of Tender's two writes lands,
     Tender's next startup removes the orphaned open record. No QR code is
     shown once halted, though `ldk-node` logs created invoices on the console
     (spec 01).
3. All tasks holding `Arc<Wallet>` (including invoice and send followers) are
   stopped and joined so `Wallet::stop` has exclusive ownership. At shutdown,
   `follow_send` uses unconditional abort-and-join even if fail-stop is set.
   While running, a newer QR parse, send, or fee bump cancels any active send or
   bump follower (stopping that cancellation wait on fail-stop), so a superseded
   send or bump may go unlogged on the console while LDK still settles or fails
   it and balance reads reflect the result. VSS calls run in spawned tasks that
   runtime shutdown cancels before stopping the time driver, so a stranded
   lookup receives a `JoinError` rather than panicking on a stopped timer
   (External evidence).
4. `Wallet::stop` runs, and the runtime is dropped unless the node fail-stopped,
   abandoned a receive, send (or on-chain fee bump), parse, activity read, or
   quote (fee estimate, on-chain preflight, or fee-bump read), still had shared
   `Arc<Wallet>` references at stop, or `Wallet::stop` reported non-quiescence
   (`!StopError::is_quiescent()`), in which case the runtime is leaked
   (`core::mem::forget`) until reset so detached `ldk-node` futures polling
   tokio timers do not panic and reboot the board (External evidence;
   inferred). A dropped runtime cancels spawned tasks at their next yield and
   waits up to 10 s for blocking threads, leaving stuck DNS lookups running and
   logged.

Stopping tasks and `Wallet::stop` can queue behind the 14-thread blocking pool
while dropped DNS lookups stay queued until lwIP gives up. Halt-to-stopped takes
at most 70 s (60 s `HALT_DRAIN` plus 10 s runtime shutdown) beyond
`Wallet::stop`, task joins, and that pool wait. `Wallet::stop` itself is
unbounded: Tender finishes its current event (including VSS writes), then
`ldk-node` waits up to 5 s for cancellable tasks, up to 5 s per other
background task, and up to 30 s for LDK's background processor (including final
writes). Late Tender event-loop errors are logged and not shown; unhandled
events replay on the next start. Because std's `Condvar` timed waits use
`CLOCK_REALTIME` on ESP-IDF, a backward SNTP step lengthens tokio's 10 s
shutdown wait by the step size (External evidence; inferred).

### Stale state and revoked commitments

If the node starts on state older than a channel's latest, an honest peer
proves staleness on reconnect via `channel_reestablish`'s revocation secret.
LDK logs that it has fallen behind and panics instead of broadcasting (as BOLT
2 requires), rebooting the board into the same stale state in a loop (a panic
resets the NVS restart counter, keeping the whole node down). LDK sends no
`error`, so an honest peer does not fail the channel and **channel funds stay
locked until the peer force-closes**; LDK's panic message states how to recover
(External evidence; inferred).

That proof can arrive too late or never: if old state holds an HTLC near or
past expiry, LDK may force-close before the peer proves staleness; if the peer
already closed, an LDK peer answers with an invalid `channel_reestablish` and
an `error`, causing the node to broadcast its commitment unless it has seen the
peer's close confirm. **If a revoked commitment confirms, the peer can claim
the entire channel balance.** Without enough on-chain coins to broadcast, the
close waits (a later deposit can still send it), and an honest peer that learns
of the close publishes its latest commitment first (External evidence;
inferred).

### Unilateral force-closes, zero-fee commitments, and sweeping

LDK unilaterally force-closes a channel when:

- a claimed received payment is still open 36 blocks before expiry,
- a sent payment is still open 3 blocks past expiry,
- startup finds `ChannelManager` behind a channel's monitor, or
- the LSP violates the protocol or sends an `error`.

Zero-fee commitments pay no fee themselves, so LDK emits
`BumpTransactionEvent::ChannelClose` (retrying roughly every 30 s and after
restart) instead of broadcasting directly. `ldk-node` funds a CPFP child (up to
1,000 vB) from confirmed, unspent on-chain coins—including splice-locked
coins—and submits the package via `submitpackage`. If coins cannot meet LDK's
target fee rate, neither transaction is sent (External evidence).

The close and its claims are held to `max_close_fee_rate`: a fee over it is
not refused, and the limit is paid instead. With `allow_close_fee_above_limit`
on, claimed inbound payments can raise the limit, up to their value and 4 times
the fee estimate (External evidence). With too few confirmed coins for the
target, the close pays the highest rate they allow.

- **Funds & state while unconfirmed:** the channel balance stays locked until
  the node can fund its close or the LSP publishes its commitment (a BOLT 1 LSP
  does so on LDK's `error` or on reconnect). A claimed but unsettled received
  payment is at risk: after expiry the LSP can publish its commitment and race
  to reclaim the HTLC. An Esplora server that drops the broadcast leaves the
  node in the same state. The status screen notes only that some funds may be
  excluded (spec 01).
- **After own commitment confirms:** LDK releases the node's output after the
  longer of 6 blocks or the LSP's `to_self_delay`, then sweeps it when fees
  allow. Claiming a received HTLC requires another transaction funded from
  confirmed on-chain coins at LDK's target rate; if the close child exhausted
  them, LDK cannot send the claim and the LSP can reclaim the payment after
  expiry (External evidence).
- **Held closed-channel sweeps:** LDK's `OutputSweeper` enforces
  `max_sweep_fee_rate` (25 sat/vB) and `max_sweep_fee_share` (30%) statically
  from startup. Fresh and orphaned outputs whose fee estimate exceeds either
  limit, or that cannot pay their own fee plus dust, wait without invoking
  `get_change_destination_script()` or rewriting sweeper state to VSS every
  30 s (still persisting `best_block`, confirmations, and pruning). Small
  over-share or uneconomic outputs are excluded individually so they do not
  block larger sibling outputs, and live `PendingFirstConfirmation` sweeps take
  precedence, bumping up to `max_sweep_fee_rate` and rebroadcasting unchanged
  once capped (never blocked by `max_sweep_fee_share`). A deferred fresh output
  stays in `closing` (`uncounted: false`) with its hold reason shown on the
  status screen (spec 01) and logged on UART, and sweeps automatically once
  fees fall within policy. In a rare sequential two-channel fee spike where one
  closed channel's sweep is held while a second channel force-closes with a
  claimed inbound HTLC and zero confirmed on-chain coins, `CloseBumpExecutor`
  cannot spend the held sweep output to fund the second close; depositing
  confirmed on-chain coins is needed to fund it while the device's static sweep
  limits stay at their defaults (External evidence).

### Esplora failures, DNS timeouts, and blocking-pool exhaustion

Building the node does not contact Esplora. Startup runs a fee update (10 s
timeout), a Lightning wallet sync (30 s timeout), and a `submitpackage` check;
any failure halts the firmware (External evidence).

Each Esplora request has a single 10 s deadline (`per_request_timeout_secs`)
covering DNS lookup, connect, write, and full response. Only HTTP 429, 500, and
503 are retried (up to 6 times from 256 ms doubling); connect errors, resets,
and deadlines fail immediately, so honest responses slower than 10 s fail.
Failed responses keep at most 512 B of body. Once running, sync and fee-update
failures are logged and retried on schedule (30 s Lightning, 80 s on-chain, 10
min fees).

Timeouts drop async Esplora futures and connections, except DNS lookups, which
run on tokio's blocking pool until lwIP finishes (~7 s per server across up to
3 servers, doubled if a server errors on IPv4 and ignores IPv6; External
evidence). Exhausting the blocking pool stalls queued blocking callers and DNS
lookups (including VSS retries, which time out after 10 s per attempt and stop
after ~180 s of backoff), which can fail store writes or delay HTLC settlement.

To prevent a full blocking pool from stalling store writes and blocking callers
during a VSS stall, the blocking pool has 14 threads (`12 + 2`): 12 for the
expected maximum of concurrent non-DNS blocking callers (1 direct node call, 1
background balance reader, 1 receive, 1 single-slot QR parse, up to 2 in-flight
send calls when `Wallet::send` leaves `sync_first_snapshot` unjoined alongside
`records()` on `None`/`Unusable` paths, up to 2 for an on-chain/bump follower
while a superseded read finishes, 1 activity-page read, 1 shared quote lane for
Lightning fee estimates, BOLT 11 Send-All plans, and on-chain preflights, 1
Tender Phase 2 event loop, and 1 LDK RGS background graph update), plus 2 spare
threads for DNS lookups. Because DNS lookups never wait on a blocking caller,
1 free thread beyond all non-DNS callers suffices for progress and 14 leaves 2
spare; a full pool is a bounded stall (VSS requests time out after 10 s and
stop retrying after ~180 s), not a permanent hang. The single-flight LNURL lane
shares those DNS threads (preempting an in-flight background `SweepPrepare`
starts a 45 s `Preempted` cooldown that holds off only background
`SweepPrepare`, letting interactive LNURL calls proceed immediately; an LNURL
timeout or task panic starts a 45 s `TimedOut` cooldown that blocks both
background and interactive LNURL calls and is never downgraded by a later
preemption; unbounded tokio blocking-pool queueing remains a documented
assumption). QR parse refuses concurrent scans as busy instead of aborting.

Background auto-sweeping, interactive `Auto-sweep` address validation, and
interactive send LNURL resolution and preparation share that single-flight
LNURL slot (`prepare_lnurl_send_all`, `prepare_lnurl_send`, and `resolve_lnurl`
plus a 1 sat (1,000 msat) / `min_sendable` probe for auto-sweep). Sweeps trigger on
boot, incoming payments or splice-in confirmations, a lagged event stream, a new
active policy generation, or a manual `Sweep now` tap, holding off before
preparing whenever the latest balance reports pending outgoing payments or any
`uncounted` condition (unreadable or missing payment or splice-in records,
closing, mutating, or closed-channel balances, or unattributed locked coins). A
fresh funding trigger that lands below the 1,000 sat floor schedules one 2 s
holding-cell re-check; transient failures retry after 30 s, 2 min, and 10 min
(woken early on LSP reconnect without resetting the retry count); a manual
`Sweep now` resets exhausted retries and runs immediately; clamped single-chunk
successes schedule no immediate follow-up. Before handing a prepared invoice to
`Wallet::send`, the loop verifies the 1,000 sat floor and interactive hold
(`Model::holds_sweeps()`, true during `Pay`, `Bump`, and active `Auto-sweep`
setup/save screens, cleared on sleep/idle-lock and UI exit), then acquires the
short `SweepControl` lock shared with policy revocation (`RemovePin`, mode
changes, pause, remove) to verify the active generation and atomically mark the
sweep
admitted. Admitted sweep sends are never aborted and keep ownership in an
unresolved-payment slot independent of `follow_send`, reconciling via
`Wallet::payment` on settlement events or every 5 s if unfollowed.

A new invoice aborts and joins the follower of the one before it if that
follower is still running. Because `Wallet::invoice` and `Wallet::payment`
await async store lookups directly (`inbound_payment_by_hash_async`,
`payment_record_async`), aborting an invoice follower strands zero blocking
threads and replacing unpaid invoices is unlimited (`Wallet::invoice` may
remove a dangling `inbound_hash_index` entry, which is not money state and
remains ordered by per-key versions).

The activity-page read (`Wallet::activity`) and the shared quote lane
(Lightning fee estimates, BOLT 11 Send-All plans, and on-chain preflights,
spec 01) are single-flight:
aborting one would leave its blocking call running, so at
most one of each runs, the newest request waits behind it, and a newer one
replaces that. The price is that during a VSS stall, where the live join of a
page read waits on `mutation_lock`, a later read waits for the one in flight
instead of taking another thread.

Up to 4 stuck DNS lookups (lwIP's concurrency cap, shared across VSS, Esplora,
RGS, LSP, and LNURL) can compete for the 2 spare threads and temporarily stall
the pool when all non-DNS callers are active.

If ESP-IDF refuses to spawn a thread (`ENOMEM`), tokio panics and resets the
board.

### Wi-Fi boot failures, boot deadline, and restart counter

Before the node runs, the firmware restarts the board (which also resets the C6
over GPIO 54; External evidence) if:

- the Wi-Fi station fails to start or does not report started within 15 s,
- the station fails to connect or does not associate within 15 s, or
- the station gets no DHCP address within 20 s of associating (twice the
  longest observed DHCP wait on joining boots).

Instead of restarting, boot opens Wi-Fi setup (spec 02) when no credentials are
stored, a setup request is stored, or never-joined credentials fail to
associate. Once the node is running, a dropped Wi-Fi link rejoins without
restarting.

The node's start has 60 s of its own, covering opening the VSS store
(`VssStore::open_async`, whose spawned setup task detaches on drop) and
building and starting `ldk-node` inside an uncancellable `spawn_blocking`
closure on the single Tokio runtime. Although a dropped start eventually cleans
up via `PendingStore::drop` or `Started::drop`, that cleanup has no time bound,
the node can still run and broadcast under a halted screen, and its PSRAM stays
pinned. A start that takes longer than 60 s therefore logs the store ID and
URL, leaks the runtime so the node thread can return, and asks main to restart
into a clean halt:

- Under the boot phase lock, main checks that no fail-stop or other halt
  already stands (preserving any racing fail-stop or spent-budget deadline
  halt), writes a one-shot `start_to` marker in NVS namespace `tender`, and
  calls `esp_restart`. This restart neither uses nor changes the 3-restart
  count. The window before reset is typically <= 100 ms, or up to several
  seconds if an ESP-Hosted C6 RPC (such as `rpc_wifi_stop`) is wedged. A
  fail-stop latched after the lock check is lost to the reset without having
  been shown.
- On the next boot, once credentials, PIN state and config are read (so `Wi-Fi`
  and `Update` stay functional behind the owner PIN), boot reads and erases
  `start_to` for every start path, and on a software reset opening the node
  halts immediately before bringing up Wi-Fi or the node, saying to check the
  Wi-Fi network and its firewall. Any non-software reset (power cycle, manual
  reset, panic or watchdog) ignores the marker and boots normally.
- If `start_to` cannot be written, main routes the failure through the
  3-restart budget (halting with the runtime alive only if the count could not
  be read, cannot be written, or is spent). If `start_to` cannot be erased, a software restart
  (such as Wi-Fi Join) re-halts until a power cycle or manual reset. If the
  next boot fails before reading credentials, `start_to` survives until a later
  boot reads and clears it (causing at most one spurious halt on a software
  reset). If the detached `vss.open` acquired the lease before reset, the reset
  leaves it held under this board's device ID so the same board can retake it
  on the next boot, while another board needs Force takeover.
- The 60 s limit cuts short `VssStore`'s own retries, so a VSS or network too
  slow to start the node in 60 s halts every boot.

A boot never hangs except while waiting on a setup screen (specs 02 and 03),
where the deadline is paused. If the node is not running with its first balance
within 480 s of firmware start (covering ~60 s Wi-Fi with 5 s ESP-Hosted RPC
bounds, <= 30 s SNTP, the 60 s node start and the first balance), the board
restarts—or halts if stuck before reading its restart count. Once halted (by
deadline or otherwise), boot takes no further steps except setup (spec 02),
behind its PIN check (spec 07), or update (spec 04), shows no second halt, stops
any node that finishes starting late, and leaves Wi-Fi up on a deadline halt
until the stuck step returns.

The Wi-Fi failures above, the 480 s boot deadline and a failed `start_to` write
restart at most 3 times in a row (counted together in NVS; a normal 60 s start
timeout halt-after-reset does not touch this count), then halt and leave the
count stored. The count persists across software resets (the board's own and
ESP-Hosted's SDIO watchdog resets) and resets to 0 on manual, power, or panic
resets, when the node starts running, or on Join (spec 02), Acknowledge/Import
(spec 03), halted store recovery, and Update (spec 04). If the count's NVS
namespace cannot be opened, boot halts (Wi-Fi credentials share it, spec 02); if
the count cannot be read, boot logs and continues with 0 restarts allowed; if a
restart cannot be recorded, boot halts with both errors.

The live simulator has neither the 480 s deadline nor this count, though it
restarts its supervised child via the same one-shot `start_to` marker on the
60 s start timeout so the detached start is killed before halting, and a
crashed board is respawned without limit (spec 05).

### Exchange rate fetch

A failed request, a status other than 200 or a response the parser refuses is
logged without its body, and the rates held stay, ageing until spec 01 stops
using them. `bitreq` panics, which resets the board, if it cannot start the
thread that times a request out. DNS and the TCP connect run on the rate thread,
so its 10 s timeout does not bound the lookup. A timeout during the TLS
handshake, request write or header read returns to the fetcher but leaves that
thread running until the connection ends (inferred), and a drip-fed response is
bounded only by the socket timeouts.

### Configuration

- A config partition that is missing, is not 8 KiB, cannot be read, is erased
  ("no configuration flashed"), or does not hold a valid configuration halts
  the boot with that cause. Nothing is sent over the network and NVS keeps the
  seed; `just flash-config` recovers the board.
- A board still on a partition table without `config` halts the same way after
  a card update; it needs the new table over USB (spec 04).
- **Changing the VSS URL of a board that has a seed points the node at another
  store.** The seed gives the same store ID there. An empty store starts a
  fresh node that knows none of the channels, so their funds stay in them until
  the LSP closes them (inferred); an older copy of the state is stale state
  (Stale state and revoked commitments). Nothing on the board detects either.

## Boundaries & constraints

### Ownership and trust boundaries

- **Owns:** keys and signing, channel state, peer connections, route
  computation.
- **Does not own:** the Bitcoin chain (during development, a plain-HTTP Esplora
  server / Blockstream `electrs` on mutinynet) or durable storage (encrypted
  state held on a VSS server).
- **Assumes:** ESP-IDF and FreeRTOS underneath, the C6 running ESP-Hosted slave
  firmware, a 2.4 GHz Wi-Fi network, and a semi-trusted RGS server (can omit
  channels to break routing or bloat the graph toward OOM; during development,
  a developer-run plain-HTTP server on mutinynet because mutinynet's public RGS
  stopped updating).
- **LSP policy trust:** Tender trusts the configured LSP for zero-confirmation
  opens and inbound splices (`trusted_peers_0conf`,
  `inbound_splice_min_depth = 0`, risking double-spent unconfirmed funding).
  It accepts inbound channels only from the configured LSP and only with
  zero-fee commitments (refusing keyed anchors).
  With zero-fee commitments (requiring `submitpackage`), it keeps no on-chain
  anchor reserve (`per_channel_reserve_sats = 0`), relying on the LSP to
  publish a commitment if the node lacks on-chain coins (Failure modes).
  Outbound splices require 1 confirmation (`outbound_splice_min_depth = 1`),
  the wallet contributes only to its own splices
  (`contribute_only_to_own_splices = true`), and Tender firmware assumes the LSP imposes
  no client reserve (`disable_client_reserve`).
- **VSS trust and freshness:** the server is trusted for availability and
  freshness. It sees ciphertext, sizes, timing, store ID, a seed-derived public
  key, and stable obfuscated keys (revealing rewrite frequency). The freshness
  record refuses a store older than the last money-state write the board saw
  acknowledged. It does not cover a board that has no record yet, as after a
  restore: the server is then trusted once, and can serve a consistent older
  state, exposing the node to revoked-commitment loss if it colludes with a
  peer to withhold staleness proof (Failure modes). During development over
  plain HTTP, VSS's signature-auth token covers neither request nor nonce and
  can be replayed for 24 h to delete or overwrite keys. **One writer per
  seed:** the lease lets one board at a time write the store, and writes are
  conditional on each key's version. The store ID is derived by
  `Mnemonic::vss_store_id` (HMAC-SHA256 keyed by `m/877'`, 64 lowercase hex
  chars); once `VssStore` holds the lease, Tender checks `tender / "" /
  schema_version` and refuses a store holding LDK keys without a `tender`
  namespace.
- **Esplora trust, privacy, and response bounds:** during development, Esplora
  traffic is plain HTTP. LDK verifies Merkle proofs against server-supplied
  headers without verifying the headers themselves; the on-chain wallet trusts
  the server's confirmation status directly. The server or network can hide or
  delay transactions, confirmations, or blocks, and drop broadcasts—threatening
  the `to_self_delay` justice window and HTLC `cltv_expiry` claim/timeout
  deadlines. Tied to the node's IP, the server learns every watched wallet
  script (plus up to 20 unused scripts per keychain on a full scan), every
  LDK-registered transaction and output, every fetched transaction, and every
  broadcast.
- **Esplora memory bounds:** raw transactions are capped at 4 MiB (above the
  4,000,000 B consensus max), other whole responses at 1 MiB, redirects at 0,
  and error bodies at 512 B. The wallet streams script history pages
  (`EsploraTxSource::Raw`), keeping only txid, status, and prevouts and
  fetching missing transactions raw (avoiding Esplora JSON, where a single
  standard transaction reaches ~6.9 MB). Prevouts are capped at 1 MiB per
  transaction (44 B + script; standard transactions reach <= ~230 KB, so only
  non-standard ones fail a page and block subsequent on-chain syncs) and 4 MiB
  per page (~11 max-input standard transactions; past 4 MiB, prevouts are
  dropped with a logged txid warning and fee recorded as 0). The wallet issues
  1 request at a time with no page cap (a page cap would allow dust DoS); LDK
  channel monitoring is independent of wallet sync.
- **Unbounded wallet state and client quirks:** `bdk_wallet` retains every
  history transaction and prevout in memory and in VSS (~40 or fewer max-input
  standard transactions paying the node fill PSRAM, breaking every subsequent
  load; inferred). The wallet never sees more than 50 unconfirmed transactions
  per script (server cap). A malformed bare-LF header line in `bitreq` can wrap
  its header budget and lift the header cap on LDK's sync, VSS's client and the
  exchange rate fetch (External evidence; inferred).

### Hardware, memory, flash, stack, and scheduling constraints

- **Silicon & flash speed:** ESP32-P4 rev v1.3 (separate images for v1.x and
  v3.x). ESP-IDF v5.5.6+ defaults to v3.x, so v1.x requires
  `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y` and a minimum revision of v0.1 or v1.0
  (`CONFIG_ESP32P4_REV_MIN_1=y`) to keep 80 MHz flash (v0.0 caps flash at 40
  MHz); `espflash` requires `--flash-freq 80mhz`. `CONFIG_ESPTOOLPY_FLASHMODE_QIO=y`
  switches MSPI cache reads and flash-to-PSRAM copy to 4-bit QIO at 80 MHz once
  a USB flash writes the bootloader (a card update keeps the existing
  bootloader, leaving cache reads in its mode; spec 04). `bootloader.bin` stays
  in DIO for the ROM loader, then sets XMC `0x204018` QE in SR2 bit 1 and
  enables QIO (External evidence). Secure boot and flash encryption are off;
  only the maintainer burns eFuses.
- **RAM & cache:** 768 KB HP L2 SRAM and 32 MB PSRAM (CPU 360 MHz, PSRAM 200
  MHz). `CONFIG_CACHE_L2_CACHE_256KB=y` (128 KB above default) reserves 256 KiB
  of HP L2 SRAM for cache, leaving 512 KiB of HP SRAM before static
  `.iram0`/`.dram0` allocations.
- **XIP from PSRAM:** off (`CONFIG_SPIRAM_XIP_FROM_PSRAM=n`). Executing code
  from flash frees the ~9–10.4 MB PSRAM that XIP from PSRAM copied at boot,
  leaving ~27 MB PSRAM headroom (inferred pending on-device measurement) for
  the bounded mainnet graph, at the cost of ~1.5 s vs ~1.2 s CPU time per
  received payment and ~25 ms stalls on the other core during flash erases
  (External evidence).
- **Flash & build optimisation:** 16 MiB SPI NOR flash (too small for two ~9 MB
  node slots). `secp256k1` builds with `lowmemory`, saving ~1 MB flash and 1 MB
  PSRAM (costing ~64 ms per received payment in PSRAM, measured under `-Os`).
  The firmware builds with `opt-level = "z"`, except `tender-fw-ui` at
  `opt-level = "s"` for drawing, `chacha20-poly1305`,
  `bitcoin_hashes`, and `bitcoin-io` at `opt-level = 3` (~50 ms faster received
  payment for ~8 KB; building the whole image at 3 overflows the flash slot),
  `secp256k1-sys` at `opt-level = 3` (+~65 KB code, inlining `fe_storage_cmov`
  and `gej_add_ge`'s `memcpy` calls), `sha2` at `opt-level = 3` for the owner
  PIN's key derivation (spec 07), and `tender-fw-update` and `fips205` at
  `opt-level = 3` for update checks and SLH-DSA signature verification (spec
  04). Rust `std`
  builds with `backtrace-trace-only` and without `optimize_for_size` so
  `slice::sort_unstable` uses `ipnsort` and integer formatting uses digit
  tables instead of per-digit division loops. ESP-IDF C components build at
  `-O2` (`CONFIG_COMPILER_OPTIMIZATION_PERF=y`, assertions kept enabled) with
  `CONFIG_SPI_MASTER_IN_IRAM=y` placing SPI master transaction queueing in IRAM
  beside its ISR (`CONFIG_LWIP_IRAM_OPTIMIZATION` stays off; External evidence).
  An opt-in `firmware-dev` profile (`lto = false`, 16 codegen units, inheriting
  `firmware`) speeds up local builds; `build`, `build-remote`, `build-regtest`,
  `build-updater`, and `sign-update` stay on fat LTO, and `frames` and `size`
  default to the fat-LTO ELF.
- **Graph & routing budgets:** the node pre-reserves capacities of 28,673
  channels (65,536 `hashbrown` buckets, ~14.2 MB alone under `compact-graph`)
  and 8,000 nodes (16,384 buckets), and caps RGS snapshots at 28,671 channels,
  7,167 nodes, 4 MiB snapshot bytes, 512 B feature vectors, and 4 node
  addresses so `hashbrown` 0.13.2 stays below half capacity and rehashes in
  place under arbitrary churn without doubling. Mainnet routing takes ~0.7 s
  median from random payers (~0.05 s from the best-connected node) and up to
  2.8 s for a failed search; back-to-back routing starves the 5 s task watchdog
  on idle tasks.
- **FreeRTOS priorities:** once started, the node caller thread, tokio workers
  (from next unpark), and subsequent blocking threads lower themselves to
  FreeRTOS idle priority 0 so they share the core with idle tasks and yield to
  higher-priority work (during startup they run at default priority 5, avoiding
  a 3–7 s startup penalty). `VssStore` shares this single Tokio runtime, so its
  TLS handshakes, commits, and 10 s lease renewals also run on the priority-0
  worker after startup. Pre-start blocking threads stay at 5 until their next
  unpark as a worker, or exit.
  Because `std::sync::RwLock` has no priority inheritance on ESP-IDF, a
  priority-5 thread waiting on a priority-0 thread stalls while tasks > 0
  occupy both cores.
- **Wi-Fi:** 2.4 GHz only, via ESP-Hosted over 4-bit SDIO (40 MHz; CLK 18, CMD
  19, D0–D3 14–17, C6 reset GPIO 54).
- **Toolchain:** pinned Rust nightly (`nightly-2026-10-19`) solely to build
  `std` for `riscv32imafc-esp-espidf` and emit `-Zemit-stack-sizes` (no
  `#![feature]`). `ldk-node` requires ESP-IDF's eventfd VFS registered (and
  never unregistered while background runtimes or detached blocking threads may
  hold descriptors), and `ring`'s C code requires `-D__ILP32__`.
- **Stacks & flash-cache invariant:** `ldk-node` threads place stacks in PSRAM:
  160 KiB for the node caller thread, 384 KiB for each tokio worker and
  blocking thread (LDK's peer handler has a 166,176 B frame). Unsized
  dependency threads get 256 KiB via `RUST_MIN_STACK` (ESP-IDF defaults to 3
  KiB), landing in PSRAM only if spawned from a thread carrying inherited PSRAM
  config; main spawns the UI thread before enabling that config with a 16 KiB
  stack in internal RAM (spec 01), and the freshness thread, with 8 KiB at
  priority 5 (Freshness partition). **A thread whose stack lives in PSRAM must
  never call ESP-IDF's SPI flash read, write, erase, or mmap APIs**: ESP-IDF
  disables the caches on flash access and asserts an internal DRAM stack
  (External evidence).
- **Stack monitoring limits:** the freshness (after each request), main, node,
  tokio (one combined figure, sampled on worker unpark at most once per minute
  and on thread exit), and UI threads measure their own high-water marks
  lock-free (main at most once per minute while running, UI at most once per
  minute on redraw; a byte walk over 384 KiB takes several milliseconds).
  Measurements miss peak depth since the last sample, reused blocking threads
  that never exit, ESP-IDF tasks, the boot deadline thread, and
  dependency-spawned threads.
- **Static stack-frame check:** fat-LTO node builds (`build`, `build-remote`,
  and `build-regtest`) inspect `-Zemit-stack-sizes` records and fail if any
  Tender firmware function (or runner of a Tender firmware closure/future)
  exceeds 2 KiB without an explicit exemption or lacks a record. Opt-in
  `firmware-dev` recipes
  (`build-fast` and `build-regtest-fast`) skip `just frames` because non-fat-LTO
  codegen changes frame layout. Known blind spots: Tender firmware code inlined
  into foreign generics or `drop_glue`, uninlined library functions over Tender
  firmware types
  (listed only), C/C++/assembly, dynamic stack realignment, call-graph depth,
  and the updater / UI-only images.

## External evidence

### Waveshare ESP32-P4-WIFI6-Touch-LCD-3.5 & ESP32-P4

- **Hardware specs & board info:** ESP32-P4 rev v1.3 (ROM
  `esp32p4-eco2-20240710`), 360 MHz CPU, 40 MHz crystal, 32 MB in-package PSRAM
  at 200 MHz, 768 KB HP L2 SRAM, 16 MiB SPI NOR flash (JEDEC ID `0x204018`, XMC
  per ESP-IDF v5.5.6 `components/spi_flash/spi_flash_hpm_enable.c:152`), secure
  boot and flash encryption off. P4–C6 link is 4-bit SDIO at 40 MHz on CLK 18,
  CMD 19, D0–D3 14–17, C6 reset on GPIO 54; C6 supports 2.4 GHz Wi-Fi 6 only (a
  5 GHz-only SSID fails with `wifi_err_reason_t` 201 `NO_AP_FOUND`). Checked
  2026-11-14 and 2026-12-25: Waveshare docs, `just board-info`, factory boot
  log, `esp_flash_read_id`.
- **v1.x vs v3.x incompatibility:** v1.x and v3.x require separate firmware
  images, and v3 requires board hardware changes (pin 54 to `VDD_HP_1`, DCDC
  parts). Checked 2026-11-14: Espressif *ESP32-P4 Chip Revision v3.x User
  Guide*, §2.1.1.
- **Hardware RNG:** mixes SAR ADC thermal noise, `RC_FAST_CLK` jitter, and
  `BUF_CHAIN`. TRM requires at least SAR ADC or `RC_FAST_CLK` ("Otherwise,
  pseudo-random numbers will be returned"; both recommended for maximum
  entropy; read <= 1 MHz; `esp_random` paces reads at ~75 KB/s). Checked
  2026-11-19: ESP32-P4 TRM v1.0 §36.3–36.4; ESP-IDF
  `components/esp_hw_support/hw_random.c`.
- **Flash sector erase stall vs XIP from PSRAM:** a 4 KiB sector erase on the
  board's XMC flash takes ~25 ms. Under `CONFIG_SPIRAM_XIP_FROM_PSRAM=n`, a
  peer-core timer probe observed ~23 ms stalls matching the erase; under
  `CONFIG_SPIRAM_XIP_FROM_PSRAM=y`, the peer core did not stall beyond the
  10 ms FreeRTOS tick active during that probe (inferred). Checked 2026-12-25:
  board probe on XMC flash.

### ESP-IDF & esp-idf-svc

- **Chip revision & flash frequency (v5.5.6 / v6.0):** ESP-IDF v5.5.6 defaults
  `CONFIG_ESP32P4_SELECTS_REV_LESS_V3` to `n` and min revision to v3.1 (v6.0
  also defaults to v3.x, with min revision v3.0). Setting only
  `_SELECTS_REV_LESS_V3=y` falls back to `REV_MIN_0`, capping flash at 40 MHz;
  adding `CONFIG_ESP32P4_REV_MIN_1=y` restores 80 MHz (`bootloader.bin` header
  byte 3 = `0x4f`). Checked 2026-12-11: ESP-IDF v5.5.6
  `components/esp_hw_support/port/esp32p4/Kconfig.hw_support:4-15`,
  `components/spi_flash/esp32p4/Kconfig.flash_freq:3-12`; ESP-IDF v6.0 release
  notes.
- **4-bit QIO flash mode on XMC `0x204018`:** `CONFIG_ESPTOOLPY_FLASHMODE_QIO=y`
  keeps `CONFIG_ESPTOOLPY_FLASHMODE="dio"` so `bootloader.bin` boots from ROM
  in DIO mode before the second-stage bootloader calls
  `bootloader_enable_qio_mode()`. XMC `0x204018` falls through to the default
  QE table entry (SR2 bit 1 via `bootloader_read_status_8b_rdsr2` /
  `bootloader_write_status_8b_wrsr2`), then switches MSPI to QIO; app startup
  initialises `default_chip.read_mode` to `SPI_FLASH_QIO` (`flash io: qio`)
  without reconfiguring MSPI cache reads, so cache reads switch to QIO only
  once a USB flash writes this bootloader. Checked 2026-12-30: ESP-IDF v5.5.6
  `components/esptool_py/Kconfig.projbuild:39-84`,
  `components/bootloader_support/bootloader_flash/src/bootloader_flash_config_esp32p4.c:242-244`,
  `components/bootloader_support/bootloader_flash/src/flash_qio_mode.c:38-55,71-110,131-172`,
  `components/spi_flash/esp_flash_spi_init.c:85-87,473-477`,
  `components/spi_flash/esp_flash_api.c:437-450`.
- **L2 cache & heap placement:** `CONFIG_CACHE_L2_CACHE_256KB=y` shrinks
  `SRAM_HIGH_SIZE` from 384 KiB to 256 KiB. `SPIRAM_MALLOC_ALWAYSINTERNAL` defaults to 16,384 B; with
  `CONFIG_SPIRAM_TRY_ALLOCATE_WIFI_LWIP` off, lwIP uses plain `malloc` and
  `LWIP_WND_SCALE` is disabled. Checked 2026-11-15 and 2026-12-16: ESP-IDF
  v5.5.6 `components/esp_system/ld/esp32p4/memory.ld.in:31`,
  `components/heap/port/esp32p4/memory_layout.c:89`,
  `components/lwip/Kconfig` (`LWIP_WND_SCALE`).
- **RNG early entropy & RCC locking:** ESP-IDF's bootloader enables SAR ADC
  entropy and disables it before `app_main` (despite `random.rst` claiming P4
  keeps it on); `trng_ll_enable` runs only for min-rev >= v3.0, and
  `RC_FAST_CLK` alone is not guaranteed true random. In v5.5.6,
  `bootloader_random_enable`'s ADC reset takes the RCC lock
  (`sar_periph_ctrl_adc_reset`), but its writes to shared `HP_SYS_CLKRST`
  registers (`SOC_CLK_CTRL2`, `PERI_CLK_CTRL22` shared with LEDC/RMT) do not.
  Wrapping the call in `periph_rcc_enter`/`periph_rcc_exit` (private header,
  FreeRTOS critical section masking interrupts on core) nests safely with the
  `regi2c` lock (`periph_rcc` -> `regi2c`; no P4 caller takes RCC under
  `regi2c`, and `esp_phy` is not built for P4). Checked 2026-11-19 and
  2026-12-12: ESP-IDF v5.5.6
  `components/bootloader_support/src/bootloader_random_esp32p4.c:28-47`,
  `components/esp_hw_support/port/esp32p4/sar_periph_ctrl.c:127-132`,
  `components/esp_hw_support/include/esp_private/periph_ctrl.h`,
  `components/esp_hw_support/port/esp32p4/rtc_clk.c:657-684`,
  `docs/en/api-reference/system/random.rst`.
- **SPI flash cache-disable stack assert:** `FREERTOS_TASK_CREATE_ALLOW_EXT_MEM`
  defaults on for P4, and `esp_pthread_cfg_t.stack_alloc_caps` with
  `inherit_cfg` places child stacks in PSRAM. Disabling flash caches asserts
  `esp_task_stack_is_sane_cache_disabled` (internal DRAM stack). Under
  `CONFIG_SPIRAM_XIP_FROM_PSRAM=y`, flash reads leave caches on, writes/erases
  disable them only while a page is memory-mapped, and mapping/unmapping a page
  (`esp_partition_mmap`, `otadata` read, first partition-table load) always
  disables them. Checked 2026-12-24: ESP-IDF v5.5.6
  `components/esp_mm/esp_mmu_map.c:379,445,642`,
  `components/spi_flash/spi_flash_os_func_app.c:234-245`,
  `components/spi_flash/cache_utils.c:57,141`.
- **FreeRTOS scheduler, tick rate, priorities, and stack measurement:**
  `CONFIG_FREERTOS_HZ = 1000` (`portTICK_PERIOD_MS = 1`) sets a 1 ms tick across
  node and updater: `esp_vfs_select` (`vfs/vfs.c:1644`) and `sys_arch_sem_wait`
  (`lwip/port/freertos/sys_arch.c:174`) have a 2-tick minimum timeout floor,
  `usleep` busy-waits below 1 ms (`newlib/src/time.c:206-209`), and priority-0
  idle wakeup latency is bounded at <= 1 ms (`prvIsYieldRequiredSMP`,
  `tasks.c:815-866`, yields only when
  `uxTaskPriority > pxCurrentTCBs[core]->uxPriority`). `pdMS_TO_TICKS` uses
  32-bit arithmetic (`projdefs.h:46`), overflowing above ~71.6 min at 1 kHz
  (pthread condvars and `select` divide directly). Time-slicing is best-effort
  round-robin; idle tasks run `esp_cpu_wait_for_intr` with
  `configIDLE_SHOULD_YIELD = 0` (so a busy priority-0 thread shares its core
  roughly half-and-half with the idle task; inferred). Task watchdog defaults
  to 5 s on both cores' idle tasks. `pthread_create` treats priority 0 as unset
  (`CONFIG_PTHREAD_TASK_PRIO_DEFAULT = 5`), `esp-idf-hal` 0.47.0 panics on
  priority < 1, and `vTaskPrioritySet` accepts 0 (taking `xKernelLock` in
  `taskENTER_CRITICAL` unconditionally before checking whether the priority
  changed, `tasks.c:1804-1825`). `uxTaskGetStackHighWaterMark` walks the
  one-time `0xA5` fill bytes from the stack bottom lock-free (~5
  instructions/byte, >= 5.4 ms for 384 KiB at 360 MHz plus PSRAM misses;
  `tasks.c:4807-4888`), whereas `uxTaskGetSystemState` masks interrupts across
  all walks. FreeRTOS TCB is 340 B in internal RAM. Checked 2026-11-30,
  2026-12-23, 2026-12-29, and 2026-12-30: ESP-IDF v5.5.6 `FreeRTOSConfig.h`,
  `projdefs.h:46`, `tasks.c`, `pthread.c`, `pthread_cond_var.c:139`,
  `vfs/vfs.c:1644`, `lwip/port/freertos/sys_arch.c:174`,
  `newlib/src/time.c:206-209`, `esp_idf_hal` `src/task.rs:451`.
- **ESP-Hosted 1.4.7 SDIO TX backpressure:** when the ESP32-C6 reports no free
  write buffers, the host TX task retries 50 times and calls `_h_msleep(1)`
  (`vTaskDelay(pdMS_TO_TICKS(1))`, `os_wrapper.c:216`) for the last 25 retries
  while holding `SDIO_DRV_LOCK()` (shared with the RX task at line 811). At
  1 kHz, `pdMS_TO_TICKS(1) == 1` (up to ~25 ms wait holding the bus lock before
  dropping at verbose log level). Checked 2026-12-30: `espressif__esp_hosted`
  1.4.7 `host/drivers/transport/sdio/sdio_drv.c:309-337,446-451,811`,
  `host/port/src/os_wrapper.c:216`.
- **eventfd VFS:** `mio` 1.2.5 uses `eventfd(0, 0)` on `espidf`, requiring
  `MountedEventfs::mount`. Unregistering eventfd VFS frees its table without
  checking for open descriptors. Checked 2026-11-17 and 2026-12-22: `mio` 1.2.5
  `src/sys/unix/waker/eventfd.rs`; ESP-IDF v5.5.6
  `components/vfs/vfs_eventfd.c:383-397`.
- **lwIP DHCP & DNS:** DHCP discover resends at 0.25, 0.5, 1, 2, 4 s, then
  every 4 s. DNS lookup blocks on an untimed semaphore; `DNS_MAX_RETRIES = 4`
  (1, 1, 2 s retries + 3 s wait ≈ 7 s/server) across up to
  `CONFIG_LWIP_DNS_MAX_SERVERS = 3`, trying IPv4 then IPv6 (`LWIP_IPV6` on;
  IPv4 error + silent IPv6 doubles the time). DNS table holds 4 concurrent
  entries; a 5th fails with `ERR_MEM`. Checked 2026-11-27, 2026-12-22, and
  2026-12-23: ESP-IDF v5.5.6 `components/lwip/port/include/lwipopts.h`,
  `components/lwip/lwip/src/core/dns.c`, `api_lib.c`, `netdb.c`.
- **esp-idf-svc Wi-Fi waits & esp-idf-sys partition table:** `esp-idf-svc`
  0.52.0+ supports P4 Wi-Fi via `esp_wifi_remote`. In 0.53.0,
  `BlockingWifi::start` waits without timeout, `connect` and `wait_netif_up`
  wait 15 s (restarting their timer on every Wi-Fi event), and the event
  handler notifies waiters without holding the wait lock (possible lost
  wakeup; inferred). `esp-idf-sys` 0.38.1 does not build a custom partition
  table from `sdkconfig.defaults`; the CSV must be passed via
  `espflash flash --partition-table`. Checked 2026-11-19 and 2026-11-29:
  `esp-idf-svc` 0.53.0 `src/wifi.rs`, `src/eventloop.rs`,
  `src/private/waitable.rs`; `esp-idf-sys` 0.38.1 `README.md`.
- **Compiler optimisation & IRAM options (v5.5.6):** ESP-IDF defaults to `-Og`
  (`Kconfig:340`), and `esp-idf-sys 0.38.1` forwards Cargo's `opt-level = "z"`
  as `CONFIG_COMPILER_OPTIMIZATION_SIZE=y` (`-Os -freorder-blocks`;
  `build/native/cargo_driver.rs:628-653`). Setting
  `CONFIG_COMPILER_OPTIMIZATION_PERF=y` in `sdkconfig.defaults` overrides that
  forwarding (so Cargo's `opt-level` no longer controls ESP-IDF C code) and
  switches ESP-IDF C compilation to `-O2` while keeping
  `CONFIG_COMPILER_OPTIMIZATION_ASSERTIONS_ENABLE=y` (no `-DNDEBUG`), keeping
  `-fno-jump-tables -fno-tree-switch-conversion`, and enabling
  `__builtin_expect` in `likely()`/`unlikely()`. `CONFIG_SPI_MASTER_IN_IRAM=y`
  places `spi_device_queue_trans`, `spi_device_get_trans_result`,
  `spi_device_transmit`, `spi_device_queue_multi_trans`, and
  `spi_device_get_multi_trans_result` in IRAM and selects
  `ESP_SPI_BUS_LOCK_FUNCS_IN_IRAM` (`CONFIG_SPI_MASTER_ISR_IN_IRAM` already
  defaults `y`). `CONFIG_LWIP_IRAM_OPTIMIZATION` places 64 lwIP functions in
  IRAM (Kconfig cites ~10 KiB IRAM and minimal benefit on dual-core targets).
  Checked 2026-12-30: ESP-IDF v5.5.6 `Kconfig:338-407`,
  `CMakeLists.txt:49-67,273-278`,
  `components/esp_common/include/esp_compiler.h:19-33`,
  `components/esp_driver_spi/Kconfig:3-35`,
  `components/esp_driver_spi/src/gpspi/spi_master.c:141-144,1265,1317,1342,1839,1937`,
  `components/lwip/Kconfig:82-91`, `components/lwip/linker.lf:4-68`;
  `esp-idf-sys 0.38.1` `build/native/cargo_driver.rs:628-653`.
- **Panic handler:** device target panic strategy is `abort`; ESP-IDF defaults
  to `ESP_SYSTEM_PANIC_PRINT_REBOOT`. Checked 2026-11-20:
  `rustc --print target-spec-json`; ESP-IDF `components/esp_system/Kconfig`.

- `nvs_flash_init_partition` returns `ESP_OK` for a partition already
  initialised, taking no second reference, so the one deinit that `esp-idf-svc`
  0.53.0 does on drop succeeds after an init of our own; its
  `EspNvsPartition::<NvsCustom>::take` erases a partition that init refuses
  with `ESP_ERR_NVS_NO_FREE_PAGES` or `ESP_ERR_NVS_NEW_VERSION_FOUND`
  (`src/nvs.rs:144-151`). Checked 2026-12-31: ESP-IDF v5.5.6
  `components/nvs_flash/src/nvs_partition_manager.cpp:41-43`.

### ESP-Hosted

- **Versions & solver:** Waveshare pins `esp_wifi_remote` 0.14.* and
  `esp_hosted` 1.4.* for ESP-IDF < 6.0. `idf-component-manager` 2.2.2 crashes
  with `MissingKconfigError` solving `esp_hosted`; 2.4.11 and 2.5.2 resolve to
  `esp_hosted` 1.4.7 and `esp_wifi_remote` 0.14.5 (ESP-IDF 5.5 allows
  `>=2.2,<=2.5.2`). Checked 2026-11-14: Waveshare `04_wifistation`,
  `espidf.constraints.v5.5.txt`.
- **Reset, RPC timeout, and memory:** `esp_hosted` 1.4.7 pulses C6 reset
  (GPIO 54) on boot (`transport_drv_reconfigure` / `reset_slave`), calls
  `esp_restart` itself when C6 stops answering over SDIO
  (`hosted_restart_host`), gives synchronous RPCs a 5 s timeout, and allocates
  DMA buffers in internal RAM and general buffers via `malloc`. STA TX draws
  zero-copy internal DMA buffers (`os_wrapper.h:105`) from
  `chan_arr[ESP_STA_IF]->memp` (`transport_drv.c:238`, `sdio_drv.c:392-398`),
  whose freelist grows up to peak concurrency (bounded by the 20-entry SDIO TX
  queue, `CONFIG_ESP_HOSTED_SDIO_TX_Q_SIZE=20`, plus the buffer being written
  and one per blocked sender) without shrinking (`mempool.c:133-146`). STA RX
  copies frames into `malloc` buffers and frees the SDIO buffer before handing
  them to lwIP (`sdio_drv.c:976-981`), so lwIP out-of-order queues do not pin
  SDIO DMA buffers. Checked 2026-11-15, 2026-11-27, 2026-11-29, and 2026-12-30:
  `esp_hosted` 1.4.7 `transport_drv.c`, `sdio_drv.c`, `mempool.c`,
  `os_wrapper.c`, `os_wrapper.h`, `rpc_wrap.c:58`, `rpc_core.c:782`.
- **Observed C6 Wi-Fi failure quirks:** on the board, boots that associate
  without getting a DHCP address never recover on that boot (even after 60 s or
  disconnect/rejoin); roughly 1 in 10 boots fails association with
  `wifi_err_reason_t` 202 (`AUTH_FAIL`) and recovers after a P4/C6 software
  reset; occasional boots hang inside `BlockingWifi::start` after
  `"system_api: 1 mac type is incorrect (not found)"` and recover on reset.
  Checked 2026-11-27 and 2026-11-29: board console.

### esp-hal & embassy-net-esp-hosted

- `esp-hal` supports no ESP32-P4 below v3.0 (`esp_config.yml`
  `min-chip-revision = 300`; issues #5968 and #6179 closed as not planned) and
  marks `sdmmc`, `ethernet`, and `psram` unstable on P4 (1.2.0-rc.0).
  `embassy-net-esp-hosted` 0.3.0's SDIO transport requires the C6 in packet
  mode rather than ESP-Hosted-MCU's default streaming mode and has no P4
  example (`esp-generate #353`). Checked 2026-11-14: crate docs, repos, and
  issues.

### LDK & RGS

- **Pinned fork (`amackillop/rust-lightning`, branch `wallet-0.3`, rev
  `43cd6cb25`):** based on v0.3-rc5 with LSPS2/splicing patches plus Tender
  firmware's graph sizing, boxed gossip announcements/updates, `compact-graph`
  feature, in-place `IndexedMap::clear` / `NetworkGraph::clear`,
  `GraphSyncBounds` / `GraphSyncBoundError` with read-only pre-validation and
  per-entry containment, `BackgroundProcessorOptions::persist_network_graph`,
  32-bit atomic mutex fallbacks (`lightning-net-tokio`, `FilesystemStore`),
  splice broadcast on monitor update, output-sweeper updates (`SweepFeePolicy`,
  `SweepFeePercent`, `SweepHoldReason`, `OutputSweeper::{with_fee_policy,
  tracked_spendable_outputs_with_holds}`, pure `plan_sweep_step`, and
  external-spend `Filter` registration and confirmation fix), open bump claims
  on `ChannelMonitor`, static `to_remote` sweep support, and the scorer's
  success probability in `f32`. `std` changes hash seeding, lock types, and
  clock access, not graph layout. Checked 2026-11-14, 2026-12-15, 2026-12-23,
  2026-12-31, 2027-01-01, and 2027-01-02: fork git history and source.
- **Graph layout, sizing, and mainnet measurements:** upstream mainnet reserves
  63,000 channels / 20,000 nodes (60,000 in 0.2.8; 162 MB empty on desktop, 151
  MB OOM abort on board). With `compact-graph` on `riscv32imafc-esp-espidf`,
  `ChannelInfo` is 208 B (align 8) vs 384 B (align 128) without; `NodeInfo` is
  20 B (align 4). `hashbrown` 0.13.2 reserves power-of-two buckets at 7/8 load
  beside exact-capacity key `Vec`s: a 5,000-node / 25,000-channel graph grows
  key vectors past 5,000/25,000 and tables past 7,168/28,672 (next channel
  table = 65,536 × 217 B = 14.2 MB contiguous); `NetworkGraph::read` reserves
  115% of stored counts (~24,900 channels triggers 65,536 buckets on restart).
  On a mainnet RGS snapshot (1.50 MB, 3,998 nodes, 23,905 channels) with 256 KB
  L2 cache, the board uses 8.52 MB PSRAM for the graph, peaks at 10.2 MB during
  sync (snapshot included), peaks at 0.97 MB per route, and routes in 674 ms
  median (random payers) / 50 ms (best-connected node) / 2,773 ms worst failed
  (PSRAM vs flash differs by 1–4%). Reference public graph size (mempool.space):
  22,680 channels (2026-10-21), 40,436 (2026-03-09), 73,068 (2023-03). Checked
  2026-11-15, 2026-11-17, 2026-12-22, and 2026-12-24: `routing/gossip.rs`,
  `util/indexed_map.rs`, `hashbrown` 0.13.2, board measurements, mempool.space.
- **RGS bounds & mutinynet:** `lightning-rapid-gossip-sync` treats the server
  as semi-trusted (omission or OOM bloat), backdates applied updates by 1 week,
  refuses snapshots > 2 weeks old when given time (`SystemTime::now()`),
  refuses > 200,000 nodes (`MAX_NODE_COUNT`), and caps channels at 630,000
  (`MAX_CHANNEL_COUNT`, checking updates only after applying announcements).
  LDK `std` rejects updates > 2 weeks old via unchecked `SystemTime`
  subtraction and > 1 day in future. Mutinynet is a signet (`Network::Signet`,
  BIP 325 shared genesis `00000008819873e9...`); `rgs.mutinynet.com` stalled at
  2026-11-11. Checked 2026-11-17 and 2026-11-19: `lightning-rapid-gossip-sync`
  `lib.rs`, `processing.rs`; `routing/gossip.rs`; BIP 325.
- **Keys, peer handling, and persistence:** `KeysManager::new` keys its
  ChaCha20 stream from seed + start time, which must be unique per instance.
  `PeerManager::do_handle_message_without_peer_lock` has a 166,176 B stack
  frame on the device target. `ChainMonitor::new_async_beta` defers monitor
  writes until after `ChannelManager` persists; `InProgress` freezes the
  channel and is documented beta ("in rare cases, using this feature may lead
  to funds loss"). Failed monitor writes stall the channel until restart;
  failed `ChannelManager` or shutdown graph/scorer writes panic the background
  processor. Every 100th update writes a full monitor and issues 101 lazy
  removals; the background processor awaits event handlers before calling
  `PeerManager::process_events` and emits `PaymentClaimed` once the preimage
  monitor update completes. Checked 2026-11-19, 2026-11-20, and 2026-12-23:
  `sign/mod.rs`, `chain/mod.rs`, `util/persist.rs`,
  `lightning-background-processor/src/lib.rs`, `just frames`.
- **Stale state, force-close, delays, and sweeping:** `to_self_delay` defaults
  to `BREAKDOWN_TIMEOUT = 144` and peer acceptance caps at
  `MAX_LOCAL_BREAKDOWN_TIMEOUT = 2,016` (matching `lnd`). On reconnect, a valid
  revocation proof for a higher `next_revocation_number` triggers a panic
  without sending `error`; a missing-channel LDK peer sends an invalid
  `channel_reestablish` + `error`, prompting close unless a funding spend is
  confirmed. Load compares `ChannelManager` against monitors (force-closing if
  manager is behind; refusing load if monitor is behind). Force-close triggers:
  `CLTV_CLAIM_BUFFER = 36` blocks (claimed received HTLC),
  `LATENCY_GRACE_PERIOD_BLOCKS = 3` blocks (sent HTLC). Zero-fee commitments
  emit `BumpTransactionEvent::ChannelClose` roughly every 30 s, funded from
  confirmed unspent coins (including locked ones) in a <= 1,000 vB
  (`TRUC_CHILD_MAX_WEIGHT`) CPFP child; bumps add 25% up to 5× current estimate
  without lowering; `handle_htlc_resolution` funds HTLC claims the same way.
  Own commitment outputs release after max(`ANTI_REORG_DELAY = 6`, peer delay).
  `OutputSweeper` (`43cd6cb25`) applies static non-TLV `SweepFeePolicy`
  (`max_feerate_sat_per_1000_weight`, `max_fee_percent` 1..=99) via pure
  `plan_sweep_step`, skipping `get_change_destination_script()` and leaving
  `dirty = false` when no batch is selected (avoiding 30 s KV write churn while
  still persisting `best_block`, confirmations, and pruning), capping live
  `PendingFirstConfirmation` RBF bumps at `max_feerate_sat_per_1000_weight`,
  registering watched outputs with `Filter` at intake, and handling external
  spends of `PendingInitialBroadcast` outputs without panicking. Closed
  monitors are archived 4,032 blocks after resolution. Checked 2026-12-18,
  2026-12-23, and 2027-01-02: `channel.rs`, `channelmanager.rs`,
  `channelmonitor.rs`, `onchaintx.rs`, `package.rs`, `bump_transaction/mod.rs`,
  `util/sweep.rs`, `util/config.rs`.

### `tender-ldk-engine` (extracted from `ldk-node`)

- **Pinned engine (`sats-accepted/tender`, rev `c51a0c7`, on
  `amackillop/rust-lightning` `43cd6cb25`):**
  carries Tender firmware's graph sizing, `persist_network_graph = false`
  RAM-only mode, `RgsLimits` / `RgsSyncStatus` with in-place full-snapshot
  fallback on over-cap deltas, the VSS lease fence, conditional
  per-key versions and freshness check, 32-bit `VssStore` and RGS counters,
  close-fee bumping, `SweepConfig` via `NodeBuilder::set_sweep_config` and
  `PendingSweepBalance::PendingBroadcast { hold, .. }`,
  `Config::our_to_self_delay`, configurable RGS timeout
  (upstream `RGS_SYNC_TIMEOUT_SECS = 5` s; mainnet snapshot takes 9–68 s over
  the internet vs 1.5–1.9 s on LAN; `RGS_SNAPSHOT_MAX_SIZE = 15 MiB`; hourly
  sync; `IgnoringMessageHandler` for peer gossip), Esplora response limits and
  raw walk, fail-stop guards, input-owner tracking, sequential lazy
  `VssStore` removals, `VssStore` sharing the caller-supplied Tokio runtime
  (`VssRuntime::Handle`, `VssStoreDropGuard`, async `FreshnessCell`), direct
  async `EventSink` replacing `EventQueue`, atomic `BatchKVStore` multi-key
  commits, `ZeroFeeCommitmentsPolicy::RequiredForInbound` with an
  LSP-only inbound channel allowlist, and `static_remote_sweeps` persistence
  for static `to_remote` outputs. `NodeEntropy` prints `"NODE ENTROPY"` for `Debug` and
  `Display`. Fee estimates are capped at 2,000 sat/vB. `submitpackage` is
  checked at start when zero-fee commitments are enabled. LSPS2 client skips
  offers or leases whose `max_client_to_self_delay` is below
  `our_to_self_delay` and fails with `LiquidityToSelfDelayTooHigh` (dev LSP cap
  is 1,440). Checked 2027-01-02: fork source and `git log`.
- **Fail-stop & shutdown:** the first unknown-outcome write (payment store or
  input-owner/lock/mark writes during splice, discard, close, startup sweep, or
  post-sync task) sets a session-wide `FailStop`, refuses further payment/lock
  mutations, invokes the handler on the failing thread (possibly holding locks
  or in `Drop`), and spawns an async fail-stop task (`spawn_fail_stop_task`,
  awaited by `wait_fail_stop_done`). `Node::stop_async` returns `NotRunning`
  immediately once fail-stopped; `Wallet::shut_down` awaits
  `wait_fail_stop_done` and reports whether all node background tasks joined
  (`quiescent`). Normal `stop_async` waits up to
  `BACKGROUND_TASK_SHUTDOWN_TIMEOUT_SECS = 5` for cancellable tasks
  (`abort_cancellable_background_tasks_async`) and per other background task,
  `PERSISTER_TASK_SHUTDOWN_TIMEOUT_SECS = 30` for
  persister tasks, and `LDK_EVENT_HANDLER_SHUTDOWN_TIMEOUT_SECS = 30` for LDK's
  background processor (aborting it if exceeded).
  The remote store's lease fences a stale session's writes.
  Direct `EventSink` delivers events asynchronously without `EventQueue` VSS
  round-trips or `event_handled` `block_in_place`. Checked 2027-01-02:
  `src/fail_stop.rs`, `src/lib.rs`, `src/runtime.rs`, `src/event.rs`,
  `src/wallet/owned_locks.rs`.
- **Input-owner records:** read at build (`input_owners` +
  `input_owners_written` mark). Transient read failure yields
  `BuildError::ReadFailed` (no `#[source]`, details logged). Missing record
  beside mark, or `InvalidData`/decode failure, rebuilds with `Unattributed`
  owners (retired only at 6-block spend; still usable for force-close fees;
  unreadable by pre-`0624eff` builds; ignored by pre-`45974b5` builds, which
  unlock unlisted coins). Missing monitor keeps signed rounds locked
  indefinitely. Checked 2026-12-23 and 2026-12-24: `src/builder.rs`,
  `src/wallet/input_owners.rs`, `src/wallet/owned_locks.rs`.
- **Caller runtime, batching, and lazy removals (`VssStore` vs `SqliteStore`):**
  `VssStore::new_async` (`open_async`) runs on the caller-supplied Tokio
  runtime (`VssRuntime::Handle`) and shares the caller's blocking pool
  for VSS DNS lookups. `VssStore::write_batch` commits multi-key `BatchKVStore`
  updates in one `PutObjectRequest` and one `FreshnessCell::write`. `VssStore`
  sends lazy removals sequentially on a dedicated client/connection (3 attempts
  at ~0.5 s and 1.5 s backoff, then logs error; stale updates skipped on
  reload). `SqliteStore` ignores `lazy` and blocks synchronously per removal
  (causing multi-second LSP stalls on every 100th channel update). Checked
  2027-01-02: `src/io/vss_store.rs`, `src/io/freshness.rs`,
  `src/io/sqlite_store/mod.rs`.

### Tender

- **Pinned rev (`sats-accepted/tender`, rev `c51a0c7`, with vendored
  `tender-ldk-engine`):** configures `trusted_peers_0conf`,
  `inbound_splice_min_depth = 0`, `outbound_splice_min_depth = 1`,
  `contribute_only_to_own_splices = true`, `per_channel_reserve_sats = 0`,
  `trusted_peers_no_reserve` empty (`ldk-node` skips `ChannelClose` CPFP bumps
  for any peer on that list, `src/event.rs`, so it must stay empty),
  `enable_zero_fee_commitments = true`,
  `zero_fee_commitments_policy = RequiredForInbound` (requiring zero-fee
  commitments for inbound channels and stopping keyed-anchor offers on
  outbound opens), `inbound_channel_peer_allowlist = Some(lsp)`,
  `ToSelfDelay::default() = 1,440`, `MaxActivityEntries::default() = 10,000`
  (overridden to `1,000` by `crates/runtime`), and fee
  defaults (`MaxLiquidityFee` 2% / `total: None`, `MaxSpliceInFeeRate` 25
  sat/vB, `MaxOnchainSendFeeRate` 15 sat/vB, `MaxCloseFeeRate` 25 sat/vB with
  `allow_close_fee_above_limit` true, `MaxSpliceInFeeShare` 30%,
  `MaxSweepFeeRate` 25 sat/vB floored at 253 sat/kWu, `MaxSweepFeeShare` 30%,
  `max_routing_fee` `None` -> 1% + 50 sat, default on-chain send priority
  `Medium` targeting 6 blocks, custom on-chain send rates in `sat/kvB` down to
  `100 sat/kvB` / `0.1 sat/vB`). `Wallet::start_with_vss` opens the
  store via `open_async` on the caller runtime, leases it, runs `build_and_start`
  in `spawn_blocking`, and releases the lease when a stop or a failed start leaves
  nothing that can write; a session is freshness-proven only if it created the
  store or matched a record (`specs/05-vss-lease.md`,
  `specs/06-freshness.md`).
  `Mnemonic::vss_store_id` derives 64 lowercase hex chars via HMAC-SHA256 keyed
  by `m/877'`. Store schema is version 6 (in-place upgrade from 1–5 without
  altering older records; older builds refuse schema 6; refuses LDK keys without
  `tender` namespace). Open-invoice records are v2 when capacity was bought and
  v1 otherwise (pre-`1efadb0` skips v2 with a warning). Activity feed is
  persisted before event ack, reconciled after syncs, and indexed in background
  at start. `Wallet::balance()` lists `tender/splice_ins` from VSS;
  `Wallet::status()` is local; `Wallet::invoice` and `Wallet::payment` await
  async store lookups directly (`inbound_payment_by_hash_async`,
  `payment_record_async`, using zero blocking threads; `Wallet::invoice` may
  remove a dangling `inbound_hash_index` entry, which is not money state and
  stays ordered by per-key versions); `Wallet::blocking` (`status`,
  `new_address`, `lock_report`) clones `Arc<Node>` rather than `Arc<Wallet>` so
  cancelling the future never blocks `Arc::try_unwrap(wallet)`. `Wallet::stop`
  finishes the current event, awaits `Node::stop_async`, and reports loop
  errors and quiescence via `StopError` (`StopError::is_quiescent()`,
  `NotQuiescent`, `Node { quiescent, .. }`); startup repair silently deletes
  orphaned open-invoice records. `receive` waits up to 10 s for a splice-in to
  start before spawning its buy.
  Checked 2027-01-02:
  `crates/node`, `crates/core`, `specs/00-overview.md`, `specs/03-balance.md`,
  `specs/04-store.md`, `specs/05-vss-lease.md`, `specs/06-freshness.md`.

### VSS & vss-client-ng

- `ldk-node`'s `VssStore` uses VSS signature auth (isolates by public key
  without gating new identities), encrypts values and obfuscates keys. It
  leases the store (renewing every 10 s, draining writes for up to 200 s before
  a release), writes each key on condition of its version, seals that version
  into the value, and keeps a manifest of money-state keys that it checks
  against the async freshness cell. A lost lease calls the host's callback,
  then panics. A server without the lease routes is refused.
- `SigsAuthProvider::get_headers` ignores the request payload (`_request`), and
  `vss-server` rejects tokens > 24 hours from its clock.
- `VssStore` retries with backoff `10 ms × (2^n − 1)` up to 180 s total backoff
  (~13 retries / 164 s) with a 10 s per-request timeout (~5 min worst case);
  conflict, invalid-request, missing-key, version-mismatch, lease-held,
  lease-epoch-mismatch, and response-too-large errors are not retried.
  `VssStore::open_async` spawns its setup task on the caller runtime (the sync
  `VssStore::new` fallback retains `std::thread::scope` at
  `src/io/vss_store.rs:222`).
- `vss-client-ng` 0.6.0 (`amackillop/vss-client`, rev `e724f4f`) sends requests
  through `bitreq`, retrying headerless proxy 429 and 500/502/503/504 responses
  and accepting 16 MiB response bodies unless told otherwise (`src/client.rs`).
  Checked 2027-01-02 (all four bullets above): `vss-client-ng`, `vss-server`
  `4063706` (token age), `tender-ldk-engine` `src/io/vss_store.rs`,
  `src/io/vss_lease.rs`.

### Esplora, BDK & HTTP clients

- **Pinned forks:** `amackillop/bdk` (`esplora-raw-walk`, rev `1028b3f`, on
  `bdk_esplora` 0.22.3) and `amackillop/rust-esplora-client` (`bounds-0.12` rev
  `1dcd91d` on 0.12.3/`reqwest`, `bounds-0.13` rev `6ad2278` on
  0.13.0/`bitreq`). Root `Cargo.toml` mirrors `ldk-node`'s `[patch.crates-io]`
  entries because Cargo ignores transitive `[patch]` tables. Checked
  2026-12-17: fork repos and Cargo Book.
- **Sync schedules, timeouts, and retries:** `ldk-node` uses `esplora-client`
  0.12.3 (`reqwest`) for on-chain wallet, fees, and broadcasts, and 0.13.0
  (`bitreq`) for LDK sync; both run async on tokio sockets (DNS via
  `spawn_blocking`). `per_request_timeout_secs = 10` covers DNS, connect,
  write, and full response. Startup: fee update (10 s) then Lightning sync
  (30 s). Background loop: on-chain sync every 80 s (60 s timeout), Lightning
  sync every 30 s, fee update every 10 min. Both retry only HTTP 429/500/503 up
  to 6 times (256 ms doubling = 16,128 ms total, never POST). Full scan runs
  only when `latest_onchain_wallet_sync_timestamp` is absent (`full_scan_stop_gap = 20`,
  25 txs/page, unbounded pages, fails whole sync on first script error via
  `try_collect`, checks no Merkle proofs). LDK sync checks Merkle proofs
  against server headers and fetches `/tx/:txid/raw` in up to 10 rounds.
  Checked 2026-12-15 and 2026-12-17: `ldk-node`, `bdk_esplora`,
  `esplora-client`, `rust-lightning` `lightning-transaction-sync`.
- **Response limits, raw walk, and `TxGraph` sizing:** upstream `reqwest`
  0.12.28 / `hyper` 1.13.1 cap headers at 417,792 B / 100 fields with an
  unbounded body; `bitreq` 0.3.8 caps headers+trailers at 256 KiB and body at
  1 GiB. The forks enforce raw body, non-raw body, redirect (`0`), error body
  (`512 B`), and streaming `HistoryReader` prevout bounds (rejecting scripts >
  10,000 B; `max_history_prevout_bytes` = 44 B + script;
  `max_history_page_prevout_bytes` = 64 B `(OutPoint, TxOut)` slots incl.
  growth + scripts -> `Prevouts::Dropped` -> fee 0 + warning). Under Bitcoin
  Core v29/v32.1 policy (400,000 WU max standard tx, 3,600 B max standard P2WSH
  script) and BIP 54 (2,500 legacy sigops/tx), a single standard P2WSH tx can
  expand to ~6.9 MB in `electrs` JSON (4M WU consensus tx -> ~70.8 MB JSON vs
  <= 4 MB raw; derived, not taken from a running `electrs`), a standard tx
  counts <= ~230 KB of prevouts, and a ~2,395-input standard P2WSH tx uses ~344–463 KB in a history page (~11 per 4 MiB page) and
  >= ~0.46 MB in `bdk_wallet`'s persistent `TxGraph` (~40 or fewer fill PSRAM;
  inferred). Checked 2026-12-15 and 2026-12-16: forks, `bdk_chain` 0.23.4,
  Bitcoin Core v29.0/v32.1, `electrs` `a5e1bd6`.
- **`bitreq` bare-LF header bug:** `bitreq` 0.3.8 (and 0.4.4) allows a header
  line 1 byte short of the remaining header budget, then subtracts `len + 2`
  for CRLF; a bare-LF line at that exact length wraps `usize` to `usize::MAX`
  in release builds (without `overflow-checks`), lifting the header limit for
  LDK Esplora sync, `vss-client-ng` and the `yadio.io` fetch (inferred). Checked 2026-12-15:
  `bitreq` 0.3.8 `src/response.rs:514-516,624-626,669-695`.
- **`bitreq` blocking requests:** `Request::send` runs `Connection::new` (DNS
  through `to_socket_addrs`, TCP `connect_timeout`,
  `rustls_stream::wrap_stream`) on the calling thread, so the request timeout
  does not bound DNS. `Connection::send` runs the request write (and with it the
  TLS handshake), status and header read and redirects (none here:
  `with_max_redirects(0)`) under `enforce_timeout`, on a thread from
  `std::thread::spawn`, which panics if it cannot start; a timed-out request
  leaves that thread unjoined. TLS takes `rustls`'s process-wide provider through
  `ClientConfig::builder()` and trusts `webpki-roots`. This build turns on both
  `ring` and `aws-lc-rs`, so the builder panics until one is installed
  (inferred), which `ldk-node` does as it builds a node (`src/builder.rs:1754`,
  rev `a68c67c`). Checked 2026-12-31: `bitreq` 0.3.8 `src/request.rs:296-304`,
  `src/connection.rs:715-769,819-839,948-978`,
  `src/connection/rustls_stream.rs:36-50`.
- **Blockstream `electrs` (`a5e1bd6`):** accepts request bodies <= 1,000,000 B
  (30 s) and headers (10 s); returns <= 50 unconfirmed + 25 confirmed on page 1
  and 25 confirmed on subsequent `/txs/chain/:last_seen` pages (unconfirmed >
  50 never reach the wallet; inferred). Defaults: 500 UTXOs (`utxos-limit`),
  ~100,000 history rows (`history-scan-limit`), 503 on other lookup failures.
  Checked 2026-12-15: `electrs` `src/rest.rs`, `src/config.rs`,
  `src/new_index/schema.rs`.

### aws-lc-rs & AWS-LC

- **Pinned `espidf` forks (`amackillop/aws-lc-rs` `de09f685` on 0.48.0,
  `amackillop/aws-lc` `478e5e296` on v5.16.0):** upstream passes `-pthread`
  (rejected by `riscv32-esp-elf-gcc` 14.2.0), falls back to `/dev/urandom`
  (absent on ESP-IDF), includes missing socket/tty headers, and has six
  `int32_t` (`long`) pointer mismatches rejected by GCC 14. The forks drop
  `-pthread`, define `OPENSSL_NO_SOCK`, `OPENSSL_NO_TTY`, and `ESP_PLATFORM`
  (selecting `OPENSSL_RAND_GETENTROPY` -> ESP-IDF `getentropy` in <= 256 B
  chunks from `esp_fill_random`), and fix the six declarations. Checked
  2026-12-15: fork sources, ESP-IDF v5.5.6 `getentropy.c`, archive symbols.
- **Jitter entropy:** unless `AWS_LC_SYS_NO_JITTER_ENTROPY` is set, AWS-LC
  builds CPU jitter entropy, adding ~4.1 s to the first TLS handshake per
  thread (tripping the task watchdog) and ~19 KB of image size; without it, the
  first handshake seeds from `getentropy` (SAR ADC) in ~170 ms. Checked
  2026-12-15: board harness and `aws-lc-sys` 0.48.0 `builder/main.rs`.

### ring

- `ring` 0.17.14 C code detects 32-bit targets via `__ILP32__`, which
  `riscv32-esp-elf-gcc` 14.2 does not define, requiring `-D__ILP32__`. Checked
  2026-11-17: `ring` `include/ring-core/target.h`, `riscv32-esp-elf-gcc -dM -E`.

### secp256k1

- `secp256k1` 0.29.100 forwards `lowmemory` to `secp256k1-sys` 0.10.1
  (`ECMULT_WINDOW_SIZE` 15 -> 4, `ECMULT_GEN_PREC_BITS` 4 -> 2), shrinking
  `pre_g`, `pre_g_128`, and `ecmult_gen_prec_table` from 1,088 KiB (1,114,112
  B) to 33 KiB (saving ~1.08 MB flash and PSRAM). Under `-Os` on the P4 at 360
  MHz, warm signing measured ~1.6–1.7× slower and warm verification ~1.25–1.3×
  slower; cold from flash, signing was ~12% faster and verification ~1.15×
  slower; in PSRAM, full tables saved ~64 ms on a received payment. Checked
  2026-12-07 and 2026-12-24: `secp256k1-sys` 0.10.1 `build.rs:34` and board
  benchmarks.

### bip39

- `bip39` 3.0.0's `Error` and `Display` carry word indices or counts only,
  never mnemonic words. Checked 2026-11-20: `bip39` 3.0.0 `src/lib.rs`.

### tokio & Rust std

- **tokio 1.54.1:** blocking pool capacity is `max_blocking_threads + workers`
  with FIFO queueing; `block_in_place` hands the worker core to a blocking
  thread; idle blocking threads exit after 10 s (`KEEP_ALIVE`); `on_thread_unpark`
  runs on workers only, `on_thread_start` on both, `on_thread_stop` on exit;
  OS thread-spawn failure (`ENOMEM` on ESP-IDF) panics (only `WouldBlock` is
  handled). Dropping a runtime blocks indefinitely on blocking tasks;
  `shutdown_timeout` shuts the time driver down first (polling a timer after
  panics) and leaks tasks past its timeout. Task destructors finish before
  `JoinHandle` completion is observed. `Notify::notified` is fused
  (`Acquire`/`AcqRel`/`SeqCst`). `Runtime::block_on` auto-boxes futures only
  above `BOX_FUTURE_THRESHOLD = 16,384 B`. Checked 2026-11-30, 2026-12-22,
  2026-12-23, and 2026-12-25: `tokio` 1.54.1 source.
- **Rust `std` on ESP-IDF (`nightly-2026-10-19`):** `RwLock` is a queue lock
  without priority inheritance; `Mutex` wraps a FreeRTOS mutex (with priority
  inheritance). Unsized `std::thread::spawn` uses
  `CONFIG_PTHREAD_TASK_STACK_SIZE_DEFAULT` (3,072 B) over `esp_pthread_cfg_t`
  unless `RUST_MIN_STACK` is set (read once at first unsized spawn). `Condvar`
  timed waits use `CLOCK_REALTIME` (`gettimeofday`; `pthread_condattr_setclock`
  is unsupported), so backward SNTP jumps extend `shutdown_timeout`. Building
  `std` with `optimize_for_size` replaces `ipnsort` with `heapsort`, forces
  per-digit division loops in integer decimal formatting, and disables SWAR
  UTF-8 char counting and fast slice rotation. Checked 2026-11-24, 2026-11-30,
  2026-12-22, and 2026-12-29: pinned `std` source
  (`core/src/slice/sort/unstable/mod.rs:39`, `core/src/fmt/num.rs:136-175`,
  `core/src/str/count.rs:28`, `core/src/slice/rotate.rs:23`) and ESP-IDF v5.5.6
  `pthread_cond_var.c`.

### Protocol specifications (BOLT, bLIP, BIP)

- **BOLT 1 (`error`):** a receiver "MUST fail the channel referred to by
  `channel_id`." Checked 2026-12-23 via `bkb`.
- **BOLT 2 (`open_channel`, `accept_channel`, `update_fee`, Message
  Retransmission):**
  - `to_self_delay` sets the CSV delay on the peer's `to_local` output.
  - Receiver fails a channel if `option_zeroconf` is set and it does not trust
    the sender; with `option_zeroconf`, `accept_channel` MUST set
    `minimum_depth = 0`.
  - With `zero_fee_commitments`, `feerate_per_kw` MUST be `0` and nodes MUST
    NOT send `update_fee`.
  - Channel reserve (1% suggested) keeps each side with funds at risk against
    revoked broadcasts.
  - If `next_revocation_number` exceeds expected and
    `your_last_per_commitment_secret` is valid for `next_revocation_number - 1`,
    the receiver "MUST NOT broadcast its commitment transaction. SHOULD send an
    `error` to request the peer to fail the channel." Checked 2026-11-29,
    2026-12-18, and 2026-12-21 via `bkb`.
- **BOLT 3 (Commitment Transaction, `to_local`, `shared_anchor`):** version is
  3 with `zero_fee_commitments` (else 2); `shared_anchor` uses standard P2A
  script `OP_1 <0x4e73>` (240 sat dust limit), spendable by anyone for CPFP;
  `to_local` is CSV-timelocked (`nSequence = to_self_delay`) for its owner and
  immediately spendable by the peer with the revocation key. Checked 2026-11-29
  and 2026-12-21 via `bkb`.
- **BOLT 5 (Revoked Close, Requirements, Failing a Channel, HTLC Output
  Handling):** peer can claim all funds of a broadcast revoked commitment via
  its revocation private key; node MUST monitor all non-irrevocably-resolved
  outputs; a current node that cannot close otherwise MUST broadcast its last
  commitment; recipient must claim an offered HTLC before `cltv_expiry` timeout
  and offerer must time out an outgoing HTLC on-chain before failing back an
  incoming HTLC. Checked 2026-11-20, 2026-11-29, and 2026-12-23 via `bkb`.
- **BOLT 9 (Features):** bits `40/41` `zero_fee_commitments` (requires
  `option_channel_type`), `50/51` `option_zeroconf` (requires
  `option_scid_alias`). Checked 2026-12-21 via `bkb`.
- **bLIP 52 (LSPS2):** `max_client_to_self_delay` caps the client's
  `to_self_delay` (MUST negotiate `<=`); `client_trusts_lsp = true` requires
  trusting the LSP to confirm funding; client MAY reject non-zero client
  channel reserves. Checked 2026-12-18 and 2026-12-21 via `bkb`.
- **BIP 32 & BIP 54:** BIP 32 hardened child derivation (`i >= 2^31`) uses
  `HMAC-SHA512(c_par, 0x00 || ser_256(k_par) || ser_32(i))`. BIP 54 invalidates
  transactions whose total legacy sigops strictly exceed 2,500 (Bitcoin Core
  30.0+ refuses them in block templates). Checked 2026-12-16 and 2026-12-21 via
  `bkb`.

### Toolchain & build tools

- **Rust nightly (`nightly-2026-10-19`):** newer nightlies fail to build `std`
  for ESP-IDF after `libc` 0.2.191 renamed `stat` fields. Checked 2026-11-14:
  `esp-rs/esp-idf ci.yml`.
- **LLVM `-Zemit-stack-sizes` (LLVM 23.1.4):** emits a non-loaded section
  without changing generated instructions or the flashed image; omits C/C++/asm
  and functions with dynamic stack frames. Checked 2026-12-23: LLVM
  `AsmPrinter.cpp` (`emitStackSizeSection`) and binary diff.
- **`espflash` v4.4.0:** overwrites bootloader header byte 3 to `0x40` (40 MHz)
  even when `bootloader.bin` carries `0x4f` (80 MHz), unless `--flash-freq
  80mhz` is passed to `flash` and `save-image`. Checked 2026-12-17:
  `espflash save-image` output and `--help`.

## Open questions

- **Graph growth & mainnet hardware verification:** device-side bounds are
  settled at `CONFIG_SPIRAM_XIP_FROM_PSRAM=n`, RAM-only graph
  (`persist_network_graph = false`), pre-reserved capacities of 28,673 channels
  (65,536 buckets) / 8,000 nodes (16,384 buckets), and `RgsLimits` of 28,671
  channels / 7,167 nodes / 4 MiB snapshot / 512 B feature vectors / 4 node
  addresses (keeping `hashbrown` 0.13.2 below half capacity so arbitrary churn
  rehashes in place). Mainnet shipping still requires (a) server-side RGS
  pruning (`<= 26,000` channels in `rapid-gossip-sync-server`), (b) raising
  `rgs_timeout` from its 5 s default for mainnet snapshots (measured 9–68 s
  over the internet; with a RAM-only graph every reboot downloads fresh), and
  (c) on-device ESP32-P4 PSRAM measurement of cold RGS sync, concurrent camera
  + routing peak, and largest contiguous free block under `XIP=n`.
- **Routing latency & priority 0:** mainnet routes take 0.05–0.7 s median (up
  to 2.8 s failed) at full CPU; latency at FreeRTOS priority 0 (sharing a core
  with the idle task) and from the LSP's graph position is unmeasured, as is
  whether hot graph data can live in internal RAM. Settled by profiling routes
  from the LSP's node at priority 0.
- **Scorer memory:** LDK's probabilistic scorer starts empty and its memory
  after payment history is unmeasured. Settled by measuring after a run of
  payments.
- **Activity feed & concurrent Esplora memory:** the PSRAM and VSS-call cost of
  Tender's activity feed (pruning trigger 1,000 entries on the till, indexed at
  startup; pending or unpriced rows and restored larger stores can still exceed
  1,000 entries until folded) and worst-case concurrent Esplora responses beside
  a mainnet graph are unmeasured. Settled by measuring both on the board.
- **Blocking-pool sizing & `bitreq` header wrap:** the pool's allowance for the
  send path, the activity-page read and the shared quote lane is untested on device;
  `bitreq` 0.3.8's bare-LF header-budget wrap remains unmitigated for LDK sync,
  VSS and the exchange rate fetch. Settled by a board run under a VSS stall, and by fixing or replacing
  `bitreq`'s header-budget arithmetic.
- **Rate fetcher's memory:** the stacks of the rate thread and of `bitreq`'s
  timeout thread, and the internal RAM low point with a fetch running beside
  the camera, are unmeasured. Settled by a board run.
- **Force-close on device:** unilateral force-close (zero-fee commitment + CPFP
  child via `submitpackage`) is tested only in Tender's host regtest suite, not
  on the board. Settled by a regtest hardware run.
- **Untested board failure paths:** Esplora stall and closed-port startup,
  lwIP DNS give-up time, and startup with a damaged input-owners record have
  not been exercised on the board (and Tender firmware has no test for a damaged owner
  record). Settled by targeted regtest/fault hardware runs.
- **Snapshot download:** 9–68 s over the internet without TCP window scaling
  (which requires `CONFIG_SPIRAM_TRY_ALLOCATE_WIFI_LWIP`). Settled if snapshot
  frequency makes download time matter.
- **Chain source on mainnet:** moving from developer plain-HTTP Esplora to a
  public TLS endpoint leaves open whether to trust one server (which can hide
  revoked commitments or HTLC deadlines) or cross-check, plus unmeasured
  polling bandwidth. Settled once public services are chosen.
- **VSS on mainnet:** TLS in place of plain HTTP (removing network-level
  24-hour token replay). Settled once public services are chosen.
- **Wallet state on mainnet:** `bdk_wallet` keeps every history transaction and
  prevout in full (~40 large transactions paying the node fill PSRAM). Settled
  by a wallet that retains only txid, fee, and its own outputs.
- **Time:** wall-clock source for invoice expiry and startup (SNTP vs block
  headers).
- **Backups and recovery:** whether a watchtower watches channels while the
  board is offline, given VSS holds the only state copy.
- **Fused hardware qualification:** hardware end-to-end verification of the
  fused release profile (spec 04, spec 07) waits on a dedicated sacrificial
  ESP32-P4 board so developer boards are never fused.
- **Changing the VSS URL:** whether a tool that lets users write the config
  partition may change the VSS URL of a seeded board, and what warns or stops
  them. Settled before such a tool offers it.
- **QIO app on a DIO bootloader (card update):** card updates do not overwrite
  `bootloader.bin` (spec 04), so an already-flashed board updated from microSD
  runs a QIO-built app under its older DIO bootloader. Cache reads stay in DIO
  while `esp_flash` still enables QIO via a 16-bit WRSR
  (`spi_flash_chip_generic.c:558-567,831-899`), asserting at startup if the QE
  write fails (`startup_funcs.c:117-118`). Untested on hardware (settled by
  testing a card update on a board whose flash QE bit is cleared).
