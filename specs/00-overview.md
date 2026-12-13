# Spec 00: Overview

## Motivation

A non-custodial Lightning node that runs on a microcontroller: the keys, the
signing and the channel state live on a device small enough to carry, and it
pays an invoice without a phone or a server holding funds for it. The node is
ldk-node on LDK, in Rust.

The first board is the Waveshare ESP32-P4-WIFI6-Touch-LCD-3.5: an ESP32-P4
with 32 MB of PSRAM, 16 MB of flash, a microSD slot and an ESP32-C6 for
Wi-Fi. The layout leaves room for other chip families, each under
`platforms/`.

The node manages its channels and signs for itself, persists channel state on
the device, reaches Lightning peers over Wi-Fi, takes chain data from a remote
source, and recovers from a crash at any point. It computes its own routes
over the public graph, which a Rapid Gossip Sync (RGS) server delivers.

**Rejected: no_std on esp-hal.** Pure Rust on a stable toolchain, and the
simplest build. esp-hal does not support the board's chip revision (v1.3).
On a v3 chip, Wi-Fi through the C6 would rest on embassy-net-esp-hosted over
esp-hal's SDMMC driver, which esp-hal marks unstable and which has no public
example on a P4. ESP-IDF's ESP-Hosted is what the board's factory firmware
uses, and it joins a network from Rust.

**Rejected: upstream LDK's network graph.** Upstream LDK sizes its graph for
63,000 channels and 20,000 nodes on mainnet (60,000 channels in 0.2.8), and
every channel entry holds its announcement and both updates inline, which RGS
never fills: with 0.2.8 an empty graph took 162 MB on the desktop, and the
board aborted allocating 151 MB of it. Emlit builds LDK from a fork
(branch `emlit-0.3-rc4` of https://github.com/amackillop/rust-lightning, on
LDK's 0.3 branch past v0.3-rc4 with LSPS2 and splicing patches not yet
upstream, the base that branch `wallet-0.3` of
https://github.com/amackillop/ldk-server builds on (Evidence)) that lets the
caller size the graph, boxes those messages and the node announcement, and
drops the x86-64 cache-line alignment of the graph's entries under a
`compact-graph` feature, which the firmware turns on.
The graph is then 8 MB empty on the board. The fork also counts
lightning-net-tokio's connections with a mutex on targets without 64-bit
atomics, such as the board's.

**Rejected: plain LDK as the node's base.** Plain LDK leaves the integration
to the caller: persistence order, event handling, sweeping, the on-chain
wallet and the LSP client, where an integrator's mistake loses funds. ldk-node
is that integration, with a BDK wallet and an LSPS client. Copying its
patterns into plain LDK would freeze them, and every later fix to them would
have to be found and ported by hand; a fork with a few patches takes them by
rebase, as the rust-lightning fork does. Plain LDK would give one TLS stack
instead of two, no tokio and a smaller image. How much smaller is not
measured: LDK's `lightning` crate is 4.8 MB of ldk-node's image, and a
plain-LDK node would link most of it too, as the routing-only firmware on
LDK 0.3-rc3, before 67fc4ca, linked little of it (inferred). Emlit builds
ldk-node from a fork (branch
`emlit-call-timeout` of https://github.com/amackillop/ldk-node, on that LDK)
that lets the caller size the graph and set the RGS download timeout, numbers
VssStore's writes with a mutex on targets without 64-bit atomics, and ends each
Electrum call by its per-request timeout.
Its Electrum client, electrum-client, comes from a fork too (branch
`emlit-bounds` of https://github.com/amackillop/rust-electrum-client, on
0.25.2): upstream's ring-only TLS feature also turns on rustls's aws-lc-rs
provider, whose C does not build for the device, and its SOCKS code calls
`readv` and `writev`, which the libc crate does not declare for ESP-IDF. The
fork also caps the length of a server's line and gives each call one deadline
across its retries (Boundaries, Failure Modes).

**Rejected: seeding a software DRBG once and turning the ADC source off.**
ESP-IDF suggests it for an application that cannot keep the source on. LDK
already works that way, from the seed and its start time, but TLS (rustls with
ring, and mbedTLS), BDK and ldk-node's own key generation read the system RNG,
so a DRBG would have to replace that RNG for all of them (inferred from how
they are built, not traced call by call). Keeping the ADC source on costs the
ADC and an ADC running for as long as the node does; its power draw is not
measured.

**Rejected for development: state on the device.** A store on the SD card or
in flash needs a filesystem mounted under ldk-node's filesystem store, and
its wear and the stalls its writes cause measured (Open Questions, Storage on
mainnet). VSS (lightningdevkit/vss-server) is a store ldk-node already
speaks, and one the node would want as a backup anyway. Off the device, the
node's state survives a reset and a lost board alike, as long as the seed
does and no second board runs on it (Boundaries).

**Rejected: forcing the core to no_std on ESP-IDF.** The device has std, and
LDK's std build changes no graph data layout, so a no_std core would save
nothing and would make desktop and device measurements incomparable.

## Behavior

- No log, panic message, `Debug` impl or console output carries the node's
  keys.
- The node's keys come from a BIP 39 seed set up on the device's screen,
  generated there or typed in, and kept in NVS (spec 03), so every boot of a
  board is the same node. An image built without a VSS URL, an Electrum URL
  or an RGS URL does not start the node.
- State that an outgoing message depends on is durable before the message
  leaves the device.
- On mutinynet the node keeps all its state, graph and scorer included, in a
  VSS server on the developer's network, and none on the device besides its
  seed. A channel
  monitor update goes to the server only after the ChannelManager state
  written before it, and is durable once the server acknowledges it; until
  then LDK keeps the channel frozen and sends nothing that depends on the
  update.
- The node sets every channel peer a `to_self_delay` of 2016 blocks, about
  two weeks, where LDK's default is 144, about a day: after a revoked
  commitment confirms, the node has that long to come online and take the
  peer's output (Boundaries). An offline board is the normal case, and
  nothing else watches for the node. 2016 is the most an LDK peer accepts by
  default, a limit LDK says lnd shares (Evidence).
- The device reaches the network through the C6, on 2.4 GHz Wi-Fi only, with
  credentials entered on its screen and kept in NVS (spec 02).
- The firmware runs on chip revision v1.x; an image for v3.x is a separate
  build.
- The graph syncs only once the wall clock is set. LDK with std checks each
  channel update's age against the system clock, subtracting two weeks from
  it; with the clock near 1970 that subtraction wraps in a build without
  overflow checks, rejecting every update as stale, and panics in one with
  them.
- A snapshot applies no channel updates once it is more than about a week old:
  RGS backdates each update a week before LDK checks its age. Told the time,
  as ldk-node's sync tells it, RGS refuses a snapshot more than two weeks old
  outright.
- The firmware switches the RNG's SAR ADC noise source back on as it starts,
  before anything random is drawn (TLS, the wallet), and keeps it on
  while the node runs. Nothing else uses the ADC.
- The node starts only once the wall clock is set. LDK keys the random stream
  behind every handshake key and signing nonce with the seed and the node's
  start time, which must differ on every start.
- Flash holds emlit's partition table: NVS, the node's slot, and an updater
  app that rewrites it from the microSD card (spec 04).
- Every Rust allocation comes from PSRAM. ESP-IDF's C components keep their
  own placement, which prefers internal RAM for small allocations.

## Boundaries

Owns: keys and signing, channel state, peer connections, route computation.

Does not own: the Bitcoin chain. During development chain data comes from a
Fulcrum server the developer runs on mutinynet, over the Electrum protocol on
plain TCP, as VSS is reached over plain HTTP. During development it does not
own durable storage either: a VSS server holds the node's state, which the node
encrypts with keys derived from its seed.

Assumes: ESP-IDF and FreeRTOS underneath, the C6 running ESP-Hosted slave
firmware, a 2.4 GHz network in reach. An RGS server supplies the graph and is
semi-trusted: it can omit channels, so routes fail, or bloat the graph until
the device runs out of memory. On mutinynet, the development network, it is one
the developer runs, as mutinynet's public one has stopped updating. The node
reaches it over plain HTTP, so anyone on the network between the two can do
the same.

During development the VSS server is reachable whenever the node runs, and
it and the network between them are trusted with the node's state. The
server sees no contents, but it does see ciphertext and its sizes, the
timing, the store id, a public key derived from the seed, and obfuscated keys
that are the same on every write, so which keys are rewritten and how often.
Requests go over plain HTTP, and VSS's signature-auth token covers neither
the request nor a nonce, so anyone on the network who sees one request can
replay its token for a day, deleting keys or putting back a value seen
earlier. A channel monitor served back older, by the server or by such a
replay, is a revoked state, and the peer can take the whole channel for it
being broadcast; that the node would broadcast it is inferred. One board runs
on a seed at a time: VssStore writes every key unconditionally, the last
write winning, so two boards on one seed overwrite each other's channel
monitors (inferred to end the same way).

During development the Fulcrum server and the network between them are trusted
with chain data. Requests and answers go unencrypted. The node checks that a
transaction the server reports confirmed sits in a block header the server
supplied, but not those headers themselves, and nothing makes the server report
everything, so the server, or anyone on that network, can hide or delay a
transaction, its confirmation or a block, and can drop what the node
broadcasts. A revoked commitment the peer broadcasts is such a transaction: the
node can take the peer's output of it at once, but once that output's delay
runs out, the `to_self_delay` the node set for its peer (Behavior) counted
from the commitment's confirmation, the peer can spend it first. A hidden
block or confirmation also costs HTLCs: one the node was offered and holds
the preimage for must be claimed on-chain before the peer can time it out at
its `cltv_expiry`, and one the node offered must be timed out on-chain before it
can fail back the incoming HTLC it forwarded, which must happen before that one
expires (Evidence; the last deadline inferred). The server also learns, tied to
the node's network address, every script the node watches (each address the
wallet has revealed, on a full scan the ones past those on each of its two
keychains, until 20 unused in a row, up to 24 of those, and each channel's
outputs), every transaction it fetches, and every transaction it broadcasts, as
the node's own. The client reads each of the server's lines whole, up to 8 MiB
with its newline; a longer one fails the call like a read error, and the client
reconnects while the call has retries and time left (Evidence). 8 MiB holds a
transaction at the 4 MB consensus limit as hex, but not the history of a script
with more than about 80,000 transactions, so anyone who pays that many times
to an address the node watches stops its syncs (inferred). The server, or
anyone on that network, can still make the board read and parse a line of
8 MiB; whether PSRAM holds one beside a graph larger than mutinynet's is not
measured (Evidence).

LDK's Electrum sync watches by script, as the protocol looks transactions up
by script hash: it finds a registered output's spend among the transactions in
that output's script history, and a registered transaction's confirmation in
the history of one of its outputs' scripts, an OP_RETURN one, which a server
may not index, only if it has no other. LDK's 0.3 branch calls that sync
"known to be buggy when used with Lightning" and builds it only behind the
`buggy_electrum_sync` cfg, which the firmware sets, as ldk-node's
`chain-electrum` uses it (Evidence). A spend or confirmation it misses costs the
node what one the server hides does (inferred).

## Failure Modes

To be written as each mechanism gets its own spec. The rule every one of them
inherits: a reset can come at any instruction, and the node must come back
without losing what it signed.

During development the node needs the VSS server to run and to start, and a
wall clock within a day of the server's, as every request signs the time. A
write that still fails after the client's retries, up to about five minutes
of them, does one of three things. A monitor write is not tried again, and
its channel stays frozen until the node restarts. A ChannelManager write, or
a graph or scorer write as the node stops, panics ldk-node's background
processor, which aborts the firmware and reboots the board. Any other graph
or scorer write is only logged. Building the node reads its state from VSS,
so while the server is down the node cannot start: the build fails once the
client's retries run out, and the firmware logs the error, shows it as the
halt (spec 01), drops Wi-Fi, as nothing uses it once the node has halted, and
waits for a reset or for a person to ask for setup (spec 02).

Starting the node connects to the Electrum server once, with no retry, then
updates its fee estimates and syncs the Lightning wallet. A refused or reset
connect fails the start at once and an unanswered one after 10 s, and a first
fee update or Lightning wallet sync that fails or times out fails it too; the
firmware then halts as above (Evidence). ldk-node gives up on such a call at
its timeout, and the call ends soon after: it starts no retry, and no backoff
that would end, past 10 s after its request (`per_request_timeout_secs`), so
over plain TCP it returns when the socket wait under way ends, within about
20 s of its request, or 30 s if a write stalls, unless it waited on another
call's reconnect first (Evidence). A call whose answer takes
longer than 10 s to arrive, a large batch on a slow link among them, fails
however honest the server, as an Esplora request does at the same timeout. The
halt waits for the call: against a server that answered nothing after
`server.version`, the halt showed 220 ms after a start that failed on its fee
update (Evidence). Once the node runs, a sync or fee update that fails is
logged and runs again at its next interval, unless a silent server holds all
four of tokio's blocking threads with calls ldk-node has given up on, each for
10 to 30 s, which stalls the whole node until one returns (Evidence;
inferred).

A boot whose station fails to start or has not reported started 15 s after the
start call returns, fails to connect or has not associated 15 s after the
connect call returns, or has no address 20 s after it associates, restarts the
board, which resets the C6 with it (Evidence). 20 s is twice the longest wait
for DHCP measured on a boot that joined. A boot with no stored credentials,
with a stored request for setup, or whose credentials have never joined and
fail to associate opens the setup screen instead (spec 02).

A boot never hangs, except while it waits for a person on a setup screen,
where the deadline does not run and which ends in a restart, or in a halt if
the screen stops (specs 02 and 03).
One whose node is not running 480 s after the firmware started, before the
screen comes up, restarts the board the same way, whatever step it is stuck in,
or halts if it is stuck before it has read its count.
480 s is longer than a boot takes that halts on a VSS it cannot reach: about
60 s for the Wi-Fi bounds above with ESP-Hosted's 5 s on each of their calls to
the C6, at most 30 s for the clock, and the node's first request to VSS, whose
retries run out after up to about five minutes (Evidence). One that halts on an
Electrum server that accepts and then stalls takes at most about 90 s after the
build: the start fails within about 60 s, and the halt waits for the calls
ldk-node gave up on, each done within about 30 s of its request (Evidence). A
server that answers each request just inside its timeout holds the halt about
10 s for each request an abandoned sync still makes (inferred), and a host
name's lookup holds the boot without bound. The node's
build makes several requests in turn, so a VSS that stops answering partway
through can outlast the deadline, and so can a slow build followed by a
stalling Electrum server; the boot then restarts as a late one. Once a boot has
halted, by the deadline or otherwise, it takes no further step but a person's
request for setup (spec 02) and shows no second halt, only logging it: a stuck
step that returns after the halt goes no further, and a node that starts as the
halt comes is stopped again. A halt by the deadline leaves Wi-Fi up until the
stuck step returns, as that step holds it.

Both restart at most three times in a row, counted together in NVS, then halt
as above, saying so, and leave the count as stored. The count carries only
across software restarts, the board's own and those ESP-Hosted's host takes
when the C6 stops answering over SDIO (Evidence): any other reset, by hand, by
power or by a panic, starts it over, and a boot whose node runs clears it, as
do Join on the setup screen (spec 02), Acknowledge and Import (spec 03), and
Update (spec 04). If
the count's NVS namespace cannot be opened, the boot halts with why, as its
Wi-Fi credentials are kept there too (spec 02). If the count cannot be read,
the boot logs why and boots without restarts, halting where it would have
restarted; if a restart cannot be recorded, the boot halts, with that error
and the failure's. A restart comes before the node runs, so a passing Wi-Fi
fault never restarts a running node. Once the node runs, a dropped link is
rejoined without a restart.

## Constraints

- Chip revision v1.3. ESP-IDF v5.5.6, like v6.0, builds v3.x images by
  default: a v1.x image needs `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y`, and a
  minimum revision of v0.1 or v1.0 keeps the flash at 80 MHz, which v0.0 caps
  at 40 MHz.
- 768 KB of HP L2 memory and 32 MB of PSRAM; a firmware with Wi-Fi has about
  600 KiB of internal heap.
- 16 MiB of flash. With ldk-node the image is about 11.7 MB, more than two app
  slots in 16 MiB can hold. secp256k1's precomputed tables are built small,
  1 MB less flash for signing about 1.6 to 1.7 times and verifying about 1.25
  to 1.3 times slower when they are in cache; when they are not, signing is
  about 12% faster and verifying 1.15 times slower.
- The sync needs about 10.2 MB of PSRAM, the 1.5 MB snapshot included, for a
  graph sized for 5,000 nodes and 25,000 channels. Once the snapshot is freed,
  the graph and routing over it take under 9.5 MB.
- A found route takes about 0.7 s at the median; the slowest of a
  1,000-payment sample, a failed one, took 2.6 s. Routing back to back starves
  an idle task, which the task watchdog expects to run within 5 s.
- Once the node has started, the thread calling into it runs at FreeRTOS's
  idle priority, 0, as do tokio's workers from their next unpark and the
  blocking threads tokio starts from then on. A busy one
  shares its core with the idle task the task watchdog watches, and every
  task above 0 outranks it. Until then they run at ESP-IDF's pthread
  default, 5, as at 0 the node takes 3 to 7 s longer to build and start.
  ldk-node's own threads, VssStore's runtime among them, stay at 5, as does
  a blocking thread tokio started before, until its next unpark as a
  worker or its exit. Each thread lowers itself: ESP-IDF's pthread spawn
  configuration cannot carry priority 0. A thread at 5 waiting on one at 0,
  on a std `RwLock` it holds or for a tokio task's result, waits as long as
  tasks above 0 keep both cores busy.
- Wi-Fi is 2.4 GHz only, through ESP-Hosted over SDIO.
- Rust nightly, pinned, only to build std for `riscv32imafc-esp-espidf`.
- Threads that run ldk-node keep their stacks in PSRAM: about 100 KB for the
  thread calling into it, and 256 KiB for each tokio worker and blocking
  thread, as LDK's peer handler needs more than 96 KiB handling gossip. A
  thread a dependency spawns without a size gets 256 KiB too, from
  `RUST_MIN_STACK`, which the firmware sets as it starts; ESP-IDF would give
  it 3 KiB. That stack is in PSRAM only when the spawning thread carries the
  inherited PSRAM configuration, as ldk-node's threads do; spawned from an
  ESP-IDF task, or from main before main takes that configuration, it would
  take 256 KiB of internal RAM. The UI's thread is the one main spawns
  before that on purpose, with a 16 KiB stack in internal RAM (spec 01). A
  thread with its stack in PSRAM must not call ESP-IDF's SPI flash API, to
  read, write or erase: ESP-IDF asserts that a task disabling the cache for a
  flash operation has its stack in internal RAM.
- ldk-node needs ESP-IDF's eventfd VFS registered, for tokio's I/O driver, and
  ring's C code needs `-D__ILP32__` for the device.

## Evidence

- esp-hal supports no ESP32-P4 below v3.0. Checked 2026-11-14: esp-hal
  README, chip table, "Revisions below v3.0 are not supported";
  `esp_config.yml` sets `min-chip-revision` 300 for esp32p4; esp-hal #5968 and
  #6179 closed as not planned for v1.3 boards.
- The board's chip is ESP32-P4 v1.3, 16 MB flash, 40 MHz crystal, secure boot
  and flash encryption off. Checked 2026-11-14: `just board-info`.
- The ROM is `esp32p4-eco2-20240710`; the factory firmware was built
  2026-03-20 with ESP-IDF v5.5.2. Checked 2026-11-14: the factory image's boot
  log.
- From ESP-IDF v6.0 the P4's default revision is v3.0, and a v1.x build needs
  `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y`. Checked 2026-11-14: ESP-IDF v6.0
  release notes, "Default revision of ESP32-P4 is changed to v3.0" (also in
  v6.0-rc1).
- v1.x and v3.x need separate images, and v3 needs board changes (pin 54 to
  VDD_HP_1, DCDC parts). Checked 2026-11-14: Espressif's "ESP32-P4 Chip
  Revision v3.x User Guide", §2.1.1.
- The board has 32 MB of PSRAM in the chip package, 16 MB of NOR flash and
  768 KB of HP L2 memory. Checked 2026-11-14: Waveshare's product docs.
- With PSRAM off, the Wi-Fi firmware's heap starts at about 597 KiB
  (157 + 18 + 384 + 31 + 7 KiB). Checked 2026-11-14: `heap_init` in the boot
  log.
- esp-hal 1.2 lists `sdmmc`, `ethernet` and `psram` among the P4's unstable
  modules. Checked 2026-11-14: esp-hal 1.2.0-rc.0 docs for esp32p4.
- embassy-net-esp-hosted's examples are for an nRF52840 over SPI, and P4 radio
  support through it is an open issue. Checked 2026-11-14: the crate's README;
  esp-generate #353, open.
- ESP-IDF v5.5.2 builds v1.x images unless told otherwise: an sdkconfig with no
  revision settings comes out with `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y` and
  revisions v0.1 to v1.99. Checked 2026-11-14: the generated sdkconfig of a
  build with no revision defaults.
- ESP-IDF v5.5.6 defaults `CONFIG_ESP32P4_SELECTS_REV_LESS_V3` to n and the
  minimum revision to v3.1. With only `_SELECTS_REV_LESS_V3=y` set, the v3.1
  default is hidden and Kconfig takes v0.0, which caps the flash at 40 MHz;
  `CONFIG_ESP32P4_REV_MIN_1=y` keeps v5.5.2's v0.1 and 80 MHz. Checked
  2026-12-11: ESP-IDF v5.5.6
  `components/esp_hw_support/port/esp32p4/Kconfig.hw_support:4-15`,
  `components/spi_flash/esp32p4/Kconfig.flash_freq:3-12`; a v5.5.6 build
  with only `_SELECTS_REV_LESS_V3=y` generated `CONFIG_ESP32P4_REV_MIN_0=y`
  and `CONFIG_ESPTOOLPY_FLASHFREQ="40m"`, and with `_REV_MIN_1=y` added
  `CONFIG_ESP32P4_REV_MIN_FULL=1` and `"80m"`, for the node and the updater.
- esp-hal's SDMMC driver implements `sdio::MmcBus`, and embassy-net-esp-hosted
  0.3.0 has an SDIO transport over it that needs the C6 in packet mode, not
  ESP-Hosted-MCU's default streaming mode. Checked 2026-11-14:
  `esp-hal/src/sdmmc/mod.rs`, `embassy-net-esp-hosted/src/iface/sdio.rs`.
- esp-idf-svc's Wi-Fi works on the P4 through esp_wifi_remote. Checked
  2026-11-14: esp-idf-svc CHANGELOG, 0.52.0, "esp32p4: This chip has no radio,
  but can use wifi via esp_wifi_remote."
- Waveshare's example pins esp_wifi_remote 0.14.* and esp_hosted 1.4.* for
  ESP-IDF < 6.0, and states "The ESP32-C6 supports 2.4 GHz Wi-Fi 6". Checked
  2026-11-14: Waveshare's ESP-IDF page and `examples/esp-idf/04_wifistation`.
- The P4 and C6 link over 4-bit SDIO at 40 MHz on CLK 18, CMD 19, D0–D3
  14–17, with the C6's reset on GPIO 54. Checked 2026-11-14: the firmware's
  boot log (esp_hosted defaults).
- The factory firmware runs ESP-Hosted's host over SDIO with esp_wifi_remote.
  Checked 2026-11-14: its boot log ("ESP Hosted : Host chip_ip[18]",
  "add_esp_wifi_remote_channels").
- A 5 GHz-only network fails to join with `wifi_err_reason_t` 201,
  `NO_AP_FOUND`; a 2.4 GHz network joins and answers ping. Checked
  2026-11-14 on the board.
- ESP-IDF's lwIP resends a DHCP discover 0.25, 0.5, 1, 2 and 4 s apart,
  then every 4 s, until an offer comes. esp-idf-svc's
  `BlockingWifi::wait_netif_up` only waits, for 15 s, and stops nothing;
  `BlockingWifi::connect` waits 15 s for the association. Checked
  2026-11-27: ESP-IDF v5.5.2 `components/lwip/port/include/lwipopts.h:395`;
  esp-idf-svc 0.53.0 `src/wifi.rs:2698`, `:2769` and `:2848`.
- Boots that associate but get no address from DHCP get none for the rest of
  the boot: waiting 60 s, and a disconnect and rejoin 20 s in, did not recover
  one (spec 01, Evidence, for what set them off). Boots that joined had an
  address within 10 s of associating; in 12 boots of a draft of the restarting
  image that waited 15 s, 1.7 to 2.3 s, and none needed a restart. Separately,
  about one boot in ten fails to associate, with `wifi_err_reason_t` 202
  (AUTH_FAIL), with and without the UI. At each boot ESP-Hosted's host pulses
  the C6's reset line before bringing up the transport, so a restart of the P4
  restarts the C6: after each software reset the console shows "Reset slave
  using GPIO[54]" and the station associates again. With every join made to
  fail, the board restarted three times, logging "1 of 3" to "3 of 3", and
  halted on the fourth boot; a reset by `just monitor` after the halt, with
  the count left at 3 in NVS, counted from "1 of 3" again, and so did one
  after the second restart in a draft, the console reading `POWERON` for those
  resets and `SW_CPU_RESET` for the board's own. In one of those runs a boot
  failed to associate on its own, and the boot after its restart associated.
  ESP-Hosted's host also calls `esp_restart` itself when the C6 stops
  answering over SDIO. Checked 2026-11-27: `just flash`, `just monitor`, the
  forced failure in a build not committed; esp_hosted 1.4.7
  `host/drivers/transport/transport_drv.c` (`transport_drv_reconfigure`,
  `reset_slave`), `host/port/src/os_wrapper.c` (`hosted_restart_host`) and
  `host/drivers/transport/sdio/sdio_drv.c` (its three callers).
- In 2 of about 48 boots the console stopped after "system_api: 1 mac type is
  incorrect (not found)" and printed nothing more, where boots that join log
  `esp_wifi_remote_connect` 0.2 s later; a reset brought the next boot up.
  Between the two the firmware sets the station's configuration and starts it.
  esp-idf-svc's `BlockingWifi::start` waits for the station to report started
  with no bound, and ESP-Hosted's host gives each synchronous RPC, the start
  among them, 5 s to answer, so the hang is that wait (inferred). Either the
  started event never came from the C6, or it came and the wait missed it: the
  event loop's handler wakes the wait without holding the lock the wait checks
  under, so a wakeup between the check and the wait is lost (inferred; not told
  apart). esp-idf-svc's timed waits restart their timeout on every Wi-Fi event,
  so they bound nothing while events keep coming. On boots that join, the
  station already reports started when the start returns: a build that gave it
  no time at all still joined. With the firmware's own check of the station's
  started flag made always false, the board restarted three times, logging "the
  station did not report started within 15s", and halted on the fourth boot; so
  did a build whose check for an address was made always false, logging "no
  address from DHCP within 20s", each of its boots having associated. Checked
  2026-11-28 and 2026-11-29: `just run`, `just monitor`, those builds, not
  committed; esp-idf-svc 0.53.0 `src/wifi.rs:2757`, `src/eventloop.rs:861` and
  `src/private/waitable.rs:87`; esp_hosted 1.4.7
  `host/drivers/rpc/wrap/rpc_wrap.c:58` and
  `host/drivers/rpc/core/rpc_core.c:782`.
- A flash write, an NVS one among them, turns the caches off, and ESP-IDF first
  asserts that the calling task's stack is in internal DRAM, so a thread with
  its stack in PSRAM, as the node's, cannot write NVS. A draft that cleared the
  boot's restart count from the node's thread failed that assert as the node
  started, on every boot. Checked 2026-11-29: `just monitor`; ESP-IDF v5.5.2
  `components/spi_flash/cache_utils.c:56` and `:127`.
- Newer nightlies cannot build std for ESP-IDF after libc 0.2.191 renamed the
  `stat` fields; esp-rs pins nightly-2026-10-19. Checked 2026-11-14:
  esp-rs/esp-idf `ci.yml`.
- idf-component-manager 2.2.2 crashes with `MissingKconfigError` solving
  esp_hosted; 2.4.11 and 2.5.2 solve to esp_hosted 1.4.7 and esp_wifi_remote
  0.14.5. ESP-IDF 5.5 allows `>=2.2,<=2.5.2`. Checked 2026-11-14: runs in the
  dev shell; `espidf.constraints.v5.5.txt`.
- LDK's `std` feature changes the hash seed source, the lock type and clock
  access, not the graph's data layout. Checked 2026-11-14: rust-lightning
  66a73662b, `util/hash_tables.rs`, `sync/`, `routing/gossip.rs`.
- LDK 0.2.8's `NetworkGraph::new` reserves for 60,000 channels and 20,000
  nodes (`CHAN_COUNT_ESTIMATE`, `NODE_COUNT_ESTIMATE`); v0.3-rc3 reserves for
  63,000 channels and 20,000 nodes on mainnet, and nothing on other networks.
  Checked 2026-11-14 and 2026-11-17: `routing/gossip.rs`.
- With upstream LDK 0.2.8, `ChannelInfo` is 1,024 B on x86-64 and an empty
  graph is 162,260,496 B; the board logs "memory allocation of 151126020 bytes
  failed" and reboots in a loop. Checked 2026-11-14: `just bench-graph` at
  dbb3f43, before the fork; 2026-11-15: `just run` with the
  `[patch.crates-io]` entry for the fork removed.
- With the fork at a9724a1, `ChannelInfo` is 208 B and `NodeInfo` 20 B on the
  board. Checked 2026-11-17: the boot log of `just run`.
- On RGS snapshot sha256
  b2aa79a12bd1a797532d06ecdd133b79cfcad7d71b90e002b46ed322df6abbef (1,535,161
  B, 4,156 nodes, 24,391 channels), with the fork on v0.3-rc3, the board's
  PSRAM holds 7,953,956 B for the empty graph, and 563,016 B more after a 1.80
  s sync that peaks 703,896 B above its start. The scorer allocates nothing
  until it learns. Of 1,000 sampled payments the board routes 745, as the
  desktop does; found routes take 694 ms at the median and 1.16 s at the 95th
  percentile, and the slowest route, a failed one, 2.61 s. A route's PSRAM
  peak is 933,824 B, so the graph and the worst route take 9,450,796 B. On the
  desktop, found routes take about 2.56 ms at the median and 4.65 ms at the
  95th percentile, moving a few percent between runs. Checked 2026-11-17: one
  run of `just run`, and `just bench-graph`.
- On that snapshot the desktop finds the same 745 routes with the fork on
  0.2.8, at about 2.07 ms at the median and 4.84 ms at the 95th percentile:
  0.3 routes about 23% slower at the median and slightly faster at the 95th
  percentile. Why is not measured. Checked 2026-11-17: `just bench-graph` at
  df805c4 and on v0.3-rc3, two runs each.
- During the sync the workload holds about 10.2 MB of PSRAM above what was in
  use before the download: the snapshot as downloaded (free PSRAM fell
  1,540,396 B across the download), the empty graph, and the sync's peak above
  its start. Checked 2026-11-17: `just run`, summed from its readings.
- The P4 runs at 360 MHz with 128 KB of L2 cache in front of 200 MHz PSRAM.
  That cache misses on the graph account for most of the 270-fold gap to the
  desktop is inferred, not measured. Checked 2026-11-15: the build's sdkconfig
  (`ESP_DEFAULT_CPU_FREQ_MHZ`, `CACHE_L2_CACHE_SIZE`, `SPIRAM_SPEED`).
- The task watchdog fires when an idle task it watches has not run for 5 s,
  and watches both cores' idle tasks. Routing back to back with them watched,
  it printed register dumps naming CPU 0's idle task. Checked 2026-11-15: the
  build's sdkconfig (`ESP_TASK_WDT_TIMEOUT_S`,
  `ESP_TASK_WDT_CHECK_IDLE_TASK_CPU0`, `_CPU1`); `just run` before the
  workload stopped the watching.
- LDK with std rejects a channel update "older than two weeks old" by
  `SystemTime`, through a subtraction without saturation, before it checks for
  one "more than a day in the future"; RGS backdates the timestamp it applies
  by a week. Checked 2026-11-17: LDK v0.3-rc3 (the fork at a9724a1)
  `routing/gossip.rs`; lightning-rapid-gossip-sync 0.3.0-rc3 `processing.rs`.
- RGS calls its server semi-trusted: it "can DoS the client either by omitting
  data which leads to pathfinding failure or by bloating the graph such that it
  leads to eventual OOM". Checked 2026-11-17: lightning-rapid-gossip-sync
  0.3.0-rc3, `lib.rs`.
- RGS refuses a snapshot that lists more than 200,000 nodes before applying
  any of it, and skips channel announcements past 630,000 channels: ten times
  LDK's estimates. It checks the count of channel updates against 630,000 only
  after applying the announcements, which stay in the graph. Given the current
  time, it also refuses a snapshot more than two weeks old; its std
  `update_network_graph`, which ldk-node calls, passes `SystemTime::now()`.
  emlit's desktop benchmark passes no time; ldk-node refuses a snapshot over
  15 MiB (`RGS_SNAPSHOT_MAX_SIZE`). Checked 2026-11-17:
  lightning-rapid-gossip-sync 0.3.0-rc3 `processing.rs` (`MAX_NODE_COUNT`,
  `MAX_CHANNEL_COUNT`, `STALE_RGS_UPDATE_AGE_LIMIT_SECS`); `sync` in
  `crates/routing/src/lib.rs`; ldk-node c9ead4e `src/config.rs`,
  `src/gossip.rs`.
- mempool.space counted 22,680 public channels on 2026-10-21, 40,436 on
  2026-03-09 and 73,068 in March 2023. Checked 2026-11-15: mempool.space's
  Lightning statistics API.
- On the desktop, a graph built with `with_capacity(0, 0)` and the boxing
  patch peaks at 27.2 MB during the sync against the 20.4 MB it keeps: a
  growing table or vector holds its old and new copies at once. Each of the
  graph's maps is a hashbrown table, which reserves a power of two of buckets
  and fills seven eighths of them, beside a vector of its keys reserved for
  exactly the capacity. Sized for 5,000 nodes and 25,000 channels, the key
  vectors first grow past 5,000 nodes or 25,000 channels and the tables past
  7,168 nodes or 28,672 channels. Checked 2026-11-14: `just bench-graph` with
  the capacity edited; 2026-11-17: hashbrown 0.13.2 (the version Cargo.lock
  resolves) `capacity_to_buckets`, LDK v0.3-rc3 `util/indexed_map.rs`.
- ESP-IDF's malloc prefers internal RAM for allocations of up to 16 KiB and
  PSRAM for larger ones, falling back to the other when the preferred one is
  full. With `CONFIG_SPIRAM_TRY_ALLOCATE_WIFI_LWIP` off, lwIP allocates with
  plain `malloc`, and ESP-Hosted's host takes its general buffers with plain
  `malloc` and its DMA buffers from internal RAM, so they keep that placement
  while Rust's allocations go to PSRAM. lwIP's window scaling depends on that
  option. Checked 2026-11-15: the build's sdkconfig
  (`SPIRAM_MALLOC_ALWAYSINTERNAL` 16384); ESP-IDF v5.5.2
  `components/heap/heap_caps.c`, `components/lwip/port/include/lwipopts.h` and
  `components/lwip/Kconfig` (`LWIP_WND_SCALE`); esp_hosted 1.4.7
  `host/port/include/os_wrapper.h` (`MALLOC`, `MEM_ALLOC`).
- esp-idf-sys does not build a custom partition table from
  `sdkconfig.defaults`: it asks for the CSV to be passed to `espflash flash
  --partition-table`. The board's bootloader then lists the CSV's partitions:
  nvs at 0x9000, 0x6000 long, and factory at 0x10000, 0xD00000 long. Checked
  2026-11-19: esp-idf-sys 0.38.1 `README.md`, Known limitations; the board's
  boot log under `just monitor`.
- The board downloads the snapshot in 9.0 to 68 s from
  rapidsync.lightningdevkit.org with lwIP's TCP window at 65,535 B, and in 1.5
  to 1.9 s with `SNAPSHOT_URL` pointed at a plain HTTP server on the LAN. That
  the internet path accounts for the spread is inferred. Checked 2026-11-15:
  `just run`.

- On the board, ldk-node builds in 1.17 s, starts in 3.6 s, syncs RGS in 18.2
  s and its wallet over Esplora in 3.0 s. Internal RAM falls at worst to 385
  KB free from 515 KB at the start, and 17 FreeRTOS tasks run. With an
  in-memory store, PSRAM in use is 15.0 MB of 32 MB after both syncs and 20.7
  MB at its lowest free point, between the wallet sync and the end of
  stopping; that the node's persisting of its graph and scorer on stopping
  causes it is inferred. The thread calling into ldk-node uses about 93 KB of
  its stack; a 64 KiB stack overflowed in `block_on` during BDK's wallet
  setup. Measured with a throwaway firmware not in the repo: ldk-node at
  4a7459f with `RGS_SYNC_TIMEOUT_SECS` raised to 120, default features off and
  `chain-esplora` on; rust-lightning at 1a42e0b with the connection-counter
  change; a 1-worker tokio runtime with at most 4 blocking threads, 96 KiB
  stacks for the worker and blocking threads and a 160 KiB caller stack, all
  in PSRAM; a 15 MB app partition. Checked 2026-11-17: its console.
- With those stacks in internal RAM the same node fails starting a tokio
  blocking thread for a DNS lookup: "OS can't spawn worker thread: Not enough
  space", with about 133 KB free. The blocking and worker threads' stack use
  was not measured. ESP-IDF's pthread takes a stack's memory from
  `esp_pthread_cfg_t.stack_alloc_caps`, inherited by child threads when
  `inherit_cfg` is set; `FREERTOS_TASK_CREATE_ALLOW_EXT_MEM` defaults to on
  for the P4, for tasks "where the stack is never accessed while the cache is
  disabled", and the flash code asserts
  `esp_task_stack_is_sane_cache_disabled` before disabling it. Checked
  2026-11-17: the console; ESP-IDF v5.5.2 `components/pthread/pthread.c`,
  `components/freertos/Kconfig`, `components/spi_flash/cache_utils.c`.
- That image is 12,146,192 B. Of its symbols, `lightning` is 4.8 MB, `core`
  and `alloc` 1.3 MB, secp256k1's precomputed tables 1.1 MB, ldk-node 0.6 MB,
  miniscript and BDK about 0.6 MB, hashbrown 0.4 MB, tokio 0.2 MB,
  lightning-liquidity 0.2 MB, and rustls, ring, reqwest and hyper about 0.3 MB
  together. The rest is other crates and ESP-IDF's C code, not broken down,
  and about 0.7 MB that no symbol covers. Checked 2026-11-17: `just flash` of
  that firmware; symbol sizes from `riscv32-esp-elf-nm`.
- ldk-node gives an RGS download 5 s (`RGS_SYNC_TIMEOUT_SECS`) and retries an
  hour later; the board's full snapshot takes 9 to 68 s, so the first sync
  fails until the timeout is raised. Checked 2026-11-17: ldk-node c9ead4e
  `src/config.rs`, `src/gossip.rs`; the console.
- ring 0.17.14's C code identifies a 32-bit target by `__ILP32__`, which the
  ESP RISC-V GCC 14.2 does not define, and stops with "Unknown target CPU";
  upstream lightning-net-tokio counts connections with an `AtomicU64`, which
  the target lacks. Checked 2026-11-17: ring `include/ring-core/target.h`;
  `riscv32-esp-elf-gcc -dM -E`; the build.
- On espidf, mio's waker is an eventfd, created with `eventfd(0, 0)`, so
  tokio's I/O driver needs ESP-IDF's eventfd VFS, which esp-idf-svc registers
  with `MountedEventfs::mount`. Checked 2026-11-17: mio 1.2.5
  `src/sys/unix/waker/eventfd.rs`; esp-idf-svc 0.53.0 `src/io.rs`.
- The P4's RNG mixes thermal noise from the SAR ADC, the RC_FAST_CLK
  oscillator's jitter and a BUF_CHAIN count. "When using the random number
  generator, make sure at least either the SAR ADC or RC_FAST_CLK is enabled.
  Otherwise, pseudo-random numbers will be returned", and "to ensure maximum
  entropy, it's recommended to always enable an ADC source as well"; it should
  be read at most at 1 MHz. Checked 2026-11-19: ESP32-P4 TRM v1.0, §36.3 and
  §36.4.
- ESP-IDF v5.5.2's bootloader enables the SAR ADC source at start and disables
  it before running the application, on every target, logging "Enabling RNG
  early entropy source..." and "Disabling RNG early entropy source...". On the
  P4 its `bootloader_random_disable` also turns off what its
  `bootloader_random_enable` turned on with `trng_ll_enable`, which it calls
  only when the image's minimum supported revision is v3.0 or later; that this
  is BUF_CHAIN (the TRM's RNG_SAMPLE_ENABLE) is inferred from the register
  names. ESP-IDF's documentation says a P4, having no RF, keeps the ADC source
  on at application start, which the code does not do. The secondary source,
  RC_FAST_CLK, "is always enabled in ESP-IDF", but "it is currently only
  guaranteed that true random numbers are produced when the main entropy
  source is also enabled"; and the bootloader's entropy does not carry over,
  as "the internal hardware RNG state is not large enough to provide a
  continuous stream of true random numbers". `esp_random` paces its reads,
  tested on the P4 at about 75 kHz of bytes. Checked 2026-11-19:
  `components/bootloader_support/src/esp32p4/bootloader_esp32p4.c`,
  `bootloader_init.c`, `bootloader_utility.c`, `bootloader_random_esp32p4.c`,
  `components/hal/platform_port/include/hal/config.h`,
  `components/esp_hw_support/hw_random.c`,
  `docs/en/api-reference/system/random.rst`; 2026-11-17: both log lines on the
  board's console.
- In the application `bootloader_random_enable` writes `HP_SYS_CLKRST` without
  ESP-IDF's RCC lock: the ADC's reset bit in `HP_RST_EN2` and its APB clock gate
  in `SOC_CLK_CTRL2`, registers whose other bits belong to other peripherals and
  which ESP-IDF's LL header says are "shared registers, so this function must be
  used in an atomic way", and the ADC's clock source in `PERI_CLK_CTRL22`, which
  it shares with LEDC and RMT, whose LL writers of it also require the lock.
  When main runs, ESP-IDF's own tasks already run on both cores: the IPC tasks,
  `esp_timer`, the FreeRTOS timer task and the idle tasks. Between
  `periph_rcc_enter` and `periph_rcc_exit` the call holds the RCC lock, a
  FreeRTOS critical section that masks interrupts on its core for the whole
  call, analog I2C writes included, though ESP-IDF asks that what runs under it
  be "as short as possible". The two functions sit in a private header, "not
  intended to be used directly by the developers", and the one lock they take
  serves both bus clocks and resets, which ESP-IDF "may want to split ... into
  two spin locks in the future". The locks the call takes itself, the RCC lock
  again for the analog I2C master's clock and the regi2c lock, nest on one core.
  It takes the RCC lock before the regi2c lock. A search of ESP-IDF's sources
  found the regi2c lock held on the P4 only in `regi2c_ctrl.c`,
  `rtc_clk_mpll_configure` and `clk_ll_cpll_set_config`, none of which takes the
  RCC lock under it; the PHY component's `phy_i2c_enter_critical`, which also
  takes the regi2c lock, is not built for the P4. Checked 2026-12-12:
  ESP-IDF v5.5.2
  `components/bootloader_support/src/bootloader_random_esp32p4.c:27` to `:41`;
  `components/hal/esp32p4/include/hal/adc_ll.h:225` to `:229`, `:544` to
  `:561`; `components/soc/esp32p4/register/hw_ver1/soc/hp_sys_clkrst_struct.h`
  `:428` to `:535`, `:1709` to `:1745`, `:2429` to `:2489`;
  `components/esp_hw_support/include/esp_private/periph_ctrl.h:24`, `:50`,
  `:56` to `:62`; `components/esp_hw_support/periph_ctrl.c:18` to `:26`;
  `components/esp_hw_support/include/spinlock.h:104`;
  `components/freertos/FreeRTOS-Kernel/portable/riscv/port.c:530` to `:542`;
  `components/hal/esp32p4/include/hal/ledc_ll.h:84`, `:118`;
  `components/hal/esp32p4/include/hal/rmt_ll.h:120`;
  `components/esp_hw_support/include/esp_private/regi2c_ctrl.h:43`;
  `components/esp_hw_support/regi2c_ctrl.c:50`, `:98`;
  `components/esp_hw_support/port/esp32p4/rtc_clk.c:662` to `:681`;
  `components/hal/esp32p4/include/hal/clk_tree_ll.h:422`;
  `components/esp_phy/CMakeLists.txt:7`;
  `components/esp_phy/src/phy_override.c:51` to `:53`;
  `components/esp_system/esp_ipc.c:104`;
  `components/esp_timer/src/esp_timer.c:565`;
  `components/freertos/FreeRTOS-Kernel/tasks.c:2395`; the build's `sdkconfig`.
  The same in ESP-IDF v5.5.6, with two changes. In the application the call's
  ADC reset takes the RCC lock itself, through `sar_periph_ctrl_adc_reset` and
  `ADC_BUS_CLK_ATOMIC`, which is `PERIPH_RCC_ATOMIC` on the P4, nested on one
  core like the analog I2C master's clock; its clock writes take no lock of
  their own. `rtc_clk_mpll_configure` now calls `clk_ll_mpll_set_config_v1`
  under the regi2c lock, which takes no RCC lock. The regi2c lock is still
  taken only in `regi2c_ctrl.c`, `rtc_clk.c`, `clk_tree_ll.h` and
  `phy_override.c`. Checked 2026-12-12: ESP-IDF v5.5.6
  `components/bootloader_support/src/bootloader_random_esp32p4.c:28` to `:47`;
  `components/esp_hw_support/port/esp32p4/sar_periph_ctrl.c:127` to `:132`;
  `components/esp_hw_support/include/esp_private/adc_share_hw_ctrl.h:30` to
  `:32`; `adc_ll.h:224` to `:228`, `:543` to `:560`; `periph_ctrl.h:25`, `:51`,
  `:57` to `:63`; `periph_ctrl.c:19` to `:27`; `port.c:532` to `:544`;
  `ledc_ll.h:86`, `:120`; `rtc_clk.c:657` to `:684`; `clk_tree_ll.h:422`,
  `:475` to `:497`; `esp_timer.c:654`; the other cited lines unchanged.
- LDK's KeysManager draws its random bytes from a ChaCha20 stream keyed with a
  hash of its start time and seed, and its start time "must absolutely,
  without a doubt, be unique to this instance"; ldk-node passes
  `SystemTime::now()` when it builds the node. Checked 2026-11-19:
  rust-lightning v0.3-rc3 `lightning/src/sign/mod.rs` (`KeysManager::new`,
  `RandomBytes`); ldk-node c9ead4e `src/builder.rs`.

- mutinynet is a signet, and "the genesis block is the same for all signet
  networks", so ldk-node runs on it as `Network::Signet`; mutinynet's block 0
  is 00000008819873e925422c1ff0f99f7cc9bbb232af63a077a480a3633bee1ef6. Checked
  2026-11-19: BIP 325, Genesis Block and Message Start;
  https://mutinynet.com/api/block-height/0.
- mutinynet's public RGS server (https://rgs.mutinynet.com/snapshot) serves a
  snapshot whose latest timestamp is 2026-11-11, so after RGS's one-week
  backdate every update is more than two weeks old and the node's graph stays
  empty. Its Esplora answers, and its explorer counts 944 channels and 379
  nodes. Checked 2026-11-19: the snapshot's header; the board's console;
  https://mutinynet.com/api/v1/lightning/statistics/latest.
- The developer's mutinynet RGS server runs
  lightningdevkit/rapid-gossip-sync-server 3980d6e with PR #109 and writes a
  new snapshot every three hours, by its operator's account. It serves RGS
  version 2 snapshots at `/snapshot/v2/<timestamp>`, `0` for the full graph.
  Its full snapshot of 2026-12-02 09:00 UTC is 21,143 B, carries signet's
  chain hash, the genesis block above, and lists 154 channel announcements and
  85 nodes, 58 of them at the ends of those channels, against the explorer's
  378 nodes and 941 channels that day. Checked 2026-12-02: the snapshot over
  the LAN, its header and counts decoded by hand after
  lightning-rapid-gossip-sync 0.3.0-rc3 `processing.rs`;
  https://mutinynet.com/api/v1/lightning/statistics/latest.
- ldk-node asks its RGS server for `<url>/<timestamp>`, the timestamp of the
  last snapshot it applied, 0 for a graph that has none, as it starts and then
  hourly, giving each download 5 s and up to 15 MiB; a failed sync is logged
  and waits for the next hour. Under RGS it hands its peers' gossip to an
  `IgnoringMessageHandler`, so no peer adds to the graph. Checked 2026-12-02:
  ldk-node 6c0cd1a `src/gossip.rs` (`update_rgs_snapshot`), `src/lib.rs` (the
  RGS sync task), `src/config.rs`, `src/builder.rs` (`msg_handler`).
- On a fresh VSS store the node syncs that snapshot in 0.69 s as it starts and
  holds 58 nodes and 154 channels, and logs no RGS error in 14 minutes. On the
  store that held the gossip-built graph, 269 nodes and 690 channels, the same
  snapshot syncs in 0.58 s and adds one channel. ldk-node reconnects the peers
  it kept, so a former gossip peer connects again. Checked 2026-12-02:
  `just run`, the board's console, the first run with the store id changed in
  a local build.
- On mutinynet with gossip from two peers (the explorer's best-connected
  clearnet nodes), the node, its graph sized for 1,000 nodes and 5,000
  channels, starts 17 to 20 s after boot and holds 263 to 265 nodes and 671 to
  673 channels within 150 s across four runs. PSRAM in use is about 6.5 to 6.7
  MB, and internal RAM falls at worst to 293 to 321 KB free during the gossip
  catch-up. In that catch-up the task watchdog fires three to five times in
  the first minute, naming CPU 0's idle task in one run and CPU 1's in others,
  with the node's tokio thread running on that core, and not after; that
  verifying the gossip's signatures is what keeps the core busy is inferred.
  With 96 KiB tokio stacks, LDK's peer handler overflowed one, with a single
  frame of over 40 KB. Checked 2026-11-19: the board's console.
- On a fresh VSS store, with the node's threads at priority 5, the gossip
  catch-up trips the task watchdog six times in each of two runs, every 5 s
  from 29.6 to 54.6 s after boot, each naming CPU 0's idle task with tokio's
  worker running on CPU 0, and the graph holds its final 260 nodes and 669
  channels 31 to 41 s after the node starts; ldk-node builds in 3.1 and 3.05 s
  and starts in 3.2 and 3.7 s. With them at 0 from their start, it trips none
  in two runs of 330 and 365 s, the graph takes 52 to 73 s, and ldk-node
  builds in 5.4 and 6.9 s and starts in 4.8 and 6.5 s. With the calling thread
  lowered only after the start and tokio's still at 0 from theirs, in one run,
  it trips none in 490 s, builds in 3.4 s and starts in 6.75 s. With tokio's
  threads lowered only after it too, it trips none in two runs of 628 and
  515 s, builds in 2.98 and 3.11 s and starts in 2.92 and 4.71 s, 20.5 and
  25.0 s after boot, holds 260 nodes and 672 channels 62 to 72 s after the
  start in the run that logged its graph every 10 s, and internal RAM falls at
  worst to 341,243 B free. The screen's spinner and UI looked smooth at 5 and
  at 0 from the start. ESP-IDF's idle task, given its turn, halts its core
  until the next interrupt, and does not yield within its tick; that a busy
  thread at 0 therefore gets about half its core, as the catch-up's doubling
  fits, is inferred. Routing at 0 is unmeasured. Checked 2026-11-30:
  `just run`, the board's console, with the store id changed in local builds.
- ESP-IDF v5.5.2's FreeRTOS time-slices ready tasks of equal priority on each
  core, best effort, as a core skips a task pinned to the other. Its
  `pthread_create` takes a configured priority of 0 as unset and uses
  `CONFIG_PTHREAD_TASK_PRIO_DEFAULT`, 5; esp-idf-hal's
  `ThreadSpawnConfiguration::set` panics on a priority below 1;
  `vTaskPrioritySet` takes 0, and changes nothing when the base priority is
  already the one asked for. std's `RwLock` on ESP-IDF is its queue lock,
  without priority inheritance; its `Mutex` is a pthread mutex, a FreeRTOS
  mutex, which has it. tokio calls `on_thread_unpark` on its workers only, and
  `on_thread_start` on its blocking threads too. Checked 2026-11-30: ESP-IDF
  v5.5.2 `components/freertos/config/include/freertos/FreeRTOSConfig.h:94`
  (`configUSE_TIME_SLICING`),
  `components/freertos/FreeRTOS-Kernel/tasks.c:3373` (core 0),
  `components/freertos/esp_additions/freertos_tasks_c_additions.h:105`
  (core 1), `docs/en/api-reference/system/freertos_idf.rst` (Best Effort Round
  Robin), `components/esp_system/freertos_hooks.c:57`
  (`esp_cpu_wait_for_intr`, without `CONFIG_PM_ENABLE`), `FreeRTOSConfig.h:96`
  (`configIDLE_SHOULD_YIELD` 0), `components/pthread/pthread.c:336`;
  esp-idf-hal 0.47.0 `src/task.rs:451`; ESP-IDF v5.5.2 `tasks.c`
  (`vTaskPrioritySet`) and `components/pthread/pthread.c:650`
  (`xSemaphoreCreateMutex`); std on the pinned nightly
  `library/std/src/sys/sync/rwlock/mod.rs:19`,
  `library/std/src/sys/sync/mutex/mod.rs`; tokio 1.54.1
  `src/runtime/scheduler/multi_thread/worker.rs:864`,
  `src/runtime/blocking/pool.rs:758`.
- std on ESP-IDF sets no stack size for a thread spawned without one unless
  `RUST_MIN_STACK` names one, read once at the first such spawn, but it still
  initializes the thread's attributes, and ESP-IDF takes the attributes' size,
  `CONFIG_PTHREAD_TASK_STACK_SIZE_DEFAULT` (3072 B in emlit's build), over
  the esp_pthread configuration's. VssStore's schema setup thread, spawned
  that way, overflowed it ("Stack protection fault"). Checked 2026-11-24: Rust
  std `sys/thread/unix.rs`, `thread/lifecycle.rs` (nightly 2026-10-19);
  ESP-IDF v5.5.2 `components/pthread/pthread.c`; the build's sdkconfig; the
  board's console.
- On VSS over the developer's network, one run each: the image is
  12,402,432 B, 91% of the factory slot. On an empty store the node starts
  21.2 s after boot, and the gossip catch-up trips the task watchdog six times
  in four minutes, against three to five times in the first minute on the
  in-memory store; internal RAM falls to 299,267 B free and PSRAM to 23.9 MB
  free. Rebooted onto that store, it starts 22.9 s after boot with the same
  node id and a graph of 265 nodes and 678 channels read back from VSS,
  finishes its wallet sync 3.5 s later, and does not trip the watchdog in two
  minutes. LDK still asks its first five peers of each boot for two weeks of
  gossip, so that the restored graph makes the catch-up cheap, as duplicates,
  is inferred. Checked 2026-11-24: `just flash`; the board's console; LDK
  `lightning/src/routing/gossip.rs` (fork 3c64e4b).
- With the VSS server stopped, the build failed about 165 s after it began,
  with `KVStoreSetupFailed`, and the firmware returned from `app_main` and did
  not reset in the next 3.9 minutes. 165 s is close to the 164 s of summed
  backoff, so each attempt was refused rather than timed out, which is
  inferred. Checked 2026-11-24: `just monitor`; the board's console.
- Upstream VssStore numbers its writes from an `AtomicU64`, which
  `riscv32imafc-esp-espidf` lacks; the ldk-node fork's bd9ed91 uses a
  `Mutex<u64>` instead only where `target_has_atomic = "64"` does not hold,
  as the rust-lightning fork's 3ec4cc1 does for lightning-net-tokio.
  Checked 2026-11-29: ldk-node `src/io/vss_store.rs` (fork bd9ed91);
  rust-lightning `lightning-net-tokio/src/lib.rs` (fork 3ec4cc1); rustc
  1.101.0-nightly b6eeb93c9 `--print cfg --target riscv32imafc-esp-espidf`;
  `just check`, which lints the firmware for the device.
- ldk-node's `build_with_vss_store` authenticates with VSS's signature
  scheme, which vss-server applies when no JWT key is configured; that scheme
  "isolates storage by public key, but does not decide who may create a new
  storage identity". Checked 2026-11-20: ldk-node `src/builder.rs` (fork
  349779e); vss-server `docs/getting-started.md` (4063706).
- ldk-node's VssStore encrypts each value and obfuscates each key with keys
  derived from the node's seed. Checked 2026-11-20: ldk-node
  `src/io/vss_store.rs` (fork 349779e).
- ldk-node persists channel monitors through LDK's asynchronous persister
  (`ChainMonitor::new_async_beta`), whatever the store, with writes deferred
  (ldk-node `src/builder.rs`, fork 349779e):
  LDK's background processor flushes the queued monitor writes after it
  persists the ChannelManager. A monitor update in
  progress "will 'freeze' a channel, preventing us from revoking old states or
  submitting a new commitment transaction to the counterparty", and the
  feature is beta: "in rare cases, *using this feature may lead to funds
  loss*". Checked 2026-11-20: LDK
  `lightning/src/chain/mod.rs`, `ChannelMonitorUpdateStatus::InProgress`,
  `lightning-background-processor/src/lib.rs` (fork 3c64e4b).
- VssStore retries a failed request with backoff of 10 ms times 2^n - 1
  while the summed backoff stays within 180 s, so about 13 retries over
  164 s; its 100-attempt cap never binds. Each request times out after 10 s,
  so an unreachable server fails a write after up to about five minutes
  (computed from the policy). Conflict, invalid-request, missing-key and
  version-mismatch errors are not retried. Checked 2026-11-20: ldk-node
  `src/io/vss_store.rs` (fork 349779e); vss-client-ng 0.6.0
  `src/util/retry.rs`, `src/client.rs`.
- bip39 3.0.0's errors carry a word's position from 0, a word count or a bit
  count, never a word; ldk-node's `NodeEntropy` prints as "NODE ENTROPY"
  through both `Debug` and `Display`. Checked 2026-11-20: bip39 3.0.0
  `src/lib.rs`, `Error` and its `Display`; ldk-node `src/entropy.rs` (fork
  349779e).
- VssStore writes every key with version -1, VSS's unconditional put. Checked
  2026-11-20: ldk-node `src/io/vss_store.rs` (fork 349779e).
- VSS's signature auth signs a timestamp and the public key, ignoring the
  request (`SigsAuthProvider::get_headers` takes `_request`), and vss-server
  rejects a token whose time is more than 24 hours from its own: "Time is too
  far from now". Checked 2026-11-20: vss-client-ng 0.6.0
  `src/headers/sigs_auth.rs`; vss-server `auth-impls/src/signature.rs`
  (4063706).
- BOLT 5, Revoked Transaction Close Handling: "If any node tries to cheat by
  broadcasting an outdated commitment transaction (any previous commitment
  transaction besides the most current one), the other node in the channel
  can use its revocation private key to claim all the funds from the
  channel's original funding transaction". Checked 2026-11-20: bkb, BOLT 5.
- A monitor write that fails logs "The node will now likely stall as this
  channel will not be able to make progress"; a failed ChannelManager write
  ends ldk-node's background processor in `panic!("Failed to process
  events")`, as do a failed graph or scorer write at shutdown; earlier ones
  are logged. The device target's panic strategy is abort, and ESP-IDF's
  default panic handler prints and reboots (`ESP_SYSTEM_PANIC_PRINT_REBOOT`).
  Checked 2026-11-20: LDK `lightning/src/util/persist.rs` (fork 3c64e4b);
  ldk-node `src/lib.rs` (fork 349779e); `rustc --print target-spec-json`;
  ESP-IDF v5.5.2 `components/esp_system/Kconfig`.
- electrum-client 0.25.2's `rustls-ring` feature lists `rustls/ring` and its
  siblings without `?`, which also turns on the crate's own `rustls` feature
  and with it `rustls/default`, so aws-lc-rs; aws-lc-sys 0.47.0 does not build
  for the device ("riscv32-esp-elf-gcc: error: unrecognized command-line option
  '-pthread'"). Upstream PR #220, for issue #219, writes them as `rustls?/ring`
  and so on; both are open, and the fork carries the PR's commit as a1b38c5.
  electrum-client's SOCKS code calls `libc::readv` and `libc::writev` on every
  unix target, and libc 0.2.191 declares neither for espidf, though ESP-IDF
  v5.5.2 declares both and lwIP implements them for sockets; the fork's 3715872
  sends and receives through one buffer on espidf instead. Neither feature can
  be dropped without patching a dependency: bdk_electrum and
  lightning-transaction-sync ask for `proxy` unconditionally, and ldk-node's
  `chain-electrum` asks for `proxy` and `use-rustls-ring` itself and turns on
  the features of the other two that pass TLS over ring on to it.
  Checked 2026-11-29: `just build`; `cargo tree -e features -i aws-lc-rs` for
  the device; electrum-client 0.25.2 `Cargo.toml`, `src/socks/writev.rs`;
  bitcoindevkit/rust-electrum-client #219 and #220; libc 0.2.191
  `src/unix/newlib/espidf/`; ESP-IDF v5.5.2
  `components/newlib/platform_include/sys/uio.h`,
  `components/lwip/lwip/src/include/lwip/sockets.h`; ldk-node `Cargo.toml`
  (fork 6c0cd1a); bdk_electrum 0.24.1 `Cargo.toml`; rust-lightning
  `lightning-transaction-sync/Cargo.toml` (fork 3ec4cc1).
- LDK sets a peer's `to_self_delay` to `our_to_self_delay` on channels it
  opens and accepts, by default
  `BREAKDOWN_TIMEOUT` = `6 * 24` blocks, and by default refuses a channel
  whose peer asks it for more than `MAX_LOCAL_BREAKDOWN_TIMEOUT` =
  `2 * 6 * 24 * 7` blocks, which "matches the maximum required amount in lnd
  as of March 2021". ldk-node changes neither and offers no setting for them.
  Checked 2026-12-03: rust-lightning `lightning/src/ln/channel.rs:4157`,
  `:4633`, `lightning/src/ln/channelmanager.rs:3209`, `:3212`,
  `lightning/src/util/config.rs:265`, `:409` (fork 3ec4cc1); ldk-node
  `src/config.rs:564` to `:585` (fork 6c0cd1a).
- BOLT 2, The `open_channel` Message: "`to_self_delay` is the number of blocks
  that the other node's to-self outputs must be delayed, using
  `OP_CHECKSEQUENCEVERIFY` delays; this is how long it will have to wait in
  case of breakdown before redeeming its own funds". BOLT 3, `to_local` Output:
  it "must be timelocked using `OP_CHECKSEQUENCEVERIFY`. It can be claimed,
  without delay, by the other party if they know the revocation private key",
  and its owner spends it "with `nSequence` field set to `to_self_delay` (which
  can only be valid after that duration has passed)". BOLT 5, Requirements: a
  node "MUST monitor the blockchain for transactions that spend any output that
  is NOT *irrevocably resolved*". BOLT 5, HTLC Output Handling: an HTLC output
  "has *timed out* once the height of the latest block is equal to or greater
  than the HTLC `cltv_expiry`" (Local Commitment sections; the Remote
  Commitment ones say "depth of the latest block"); of a remote offer, "it's
  the remote node's responsibility to spend the HTLC output once it's timed
  out"; and, in the Local Offers Rationale, where an output can be both claimed
  and timed out, "it is the responsibility of the recipient to spend it before
  this occurs", and "The local HTLC-timeout transaction needs to be used to
  time out the HTLC (to prevent the remote node fulfilling it and claiming the
  funds) before the local node can back-fail any corresponding incoming HTLC".
  Checked 2026-11-29: bkb, BOLT 2, BOLT 3 and BOLT 5.
- Electrum clients look a script up by its script hash, the SHA-256 of its
  scriptPubKey. BDK's incremental sync asks for the history of every script the
  wallet has revealed; a full scan also walks past them, on each of the
  wallet's two keychains (external and internal), until 20
  (`full_scan_stop_gap` by default) unused ones in a row. It asks in batches of
  5 (`BDK_ELECTRUM_CLIENT_BATCH_SIZE`), checking the gap script by script only
  once a batch has been answered, so up to 24 unrevealed scripts per keychain
  reach the server. LDK's Electrum sync asks for the scripts of the outputs and
  transactions LDK registers, then fetches those transactions. Both check a
  confirmed transaction's Merkle proof against the header the server sends;
  neither checks the header itself, and that nothing else the node runs does is
  inferred. That the server, indexing every script with history, can map such a
  hash back to its address is inferred. Checked 2026-11-29: Electrum protocol
  docs `docs/protocol-basics.rst`, Script Hashes (spesmilo/electrum-protocol
  b3db795b3e); bdk_electrum 0.24.1 `src/bdk_electrum_client.rs` (`full_scan`,
  `populate_with_spks`, `batch_script_get_history`, `validate_merkle_proof`);
  ldk-node `src/wallet/mod.rs` (`get_full_scan_request`), `src/builder.rs`,
  `src/chain/electrum.rs`, `src/config.rs` (fork 6c0cd1a); rust-lightning
  `lightning-transaction-sync/src/electrum.rs` (fork 3ec4cc1).
- LDK's Electrum sync asks for the history of each registered output's script
  (`batch_script_get_history`), fetches each confirmed transaction in it, and
  takes one as the output's spend if an input spends that output; for a
  registered transaction it asks for the history of one of its outputs'
  scripts, preferring a registered one, never an OP_RETURN one if another
  exists. The crate's docs say the protocol "is not well-suited to LDK's
  syncing needs, and this client is known to be buggy when used with
  Lightning", so `ElectrumSyncClient` compiles only with
  `--cfg buggy_electrum_sync`; ldk-node imports it for `chain-electrum` and
  does not build without it. Cargo does not merge `build.rustflags` into
  `target.<triple>.rustflags`, so the cfg sits in the device target's list.
  Checked 2026-12-04: rust-lightning `lightning-transaction-sync/src/lib.rs`,
  `src/electrum.rs` (`get_confirmed_transactions`) (fork 4298881); e5af5480c,
  merged to the 0.3 branch after v0.3-rc4 by rust-lightning #5700, for #5693;
  ldk-node `src/chain/electrum.rs` (fork 36a5ed4); `cargo check` of that
  ldk-node without the cfg: "unresolved import
  `lightning_transaction_sync::ElectrumSyncClient`"; the Cargo Book,
  Configuration, `build.rustflags` ("four mutually exclusive sources of extra
  flags").
- Branch `emlit-0.3-rc4` of the rust-lightning fork is six commits on
  1040fee89, and of the ldk-node fork four commits and a pin on ed9f725.
  1040fee89 is v0.3-rc4-86; 39 of its commits are not on LDK's 0.3 branch,
  all LSPS2 and splicing changes by their subjects. The six carry the older
  branch's patches: 9404f68, db387a2, 53ab073, 1a42e0b, 3c64e4b and 3ec4cc1
  of `emlit-0.3` are 0aa38f7, 52c7358, cbb5c59, 7d45946, 3c463db and
  4298881; 4a7459f, a0e4867, c622b2c and bd9ed91 of the ldk-node fork's
  `emlit` are ff56886, 12f0852, 4ffb27f and 36a5ed4. Branch `wallet-0.3` of
  the ldk-server fork pins ldk-node ed9f725, which pins rust-lightning
  1040fee89, and patches rust-lightning to that rev too. Checked 2026-12-04:
  ldk-server 86a22ab `ldk-server/Cargo.toml`, `Cargo.toml` (`[patch]`);
  ldk-node ed9f725 `Cargo.toml`; `git describe` and `git rev-list` of both
  forks, against LDK's 0.3 branch at 576c9eed5.
- On the rc4 forks, with the seed set up on the screen (spec 03), the image is
  12,738,928 B of the 13,631,488 B factory slot. Without the seed setup its
  ELF's loaded sections are 492,820 B larger than with the forks on v0.3-rc3
  (rust-lightning 3ec4cc1, ldk-node 6c0cd1a), 474,948 B of it code; which
  crates grew is not broken down. With the seed from NVS the node starts on
  the VSS store it used before, with the same node id and on-chain balance,
  and its wallet syncs again within two minutes. Checked 2026-12-04:
  `just run` of 13288cd on forks 4298881 and 36a5ed4, one boot; `readelf -S`
  of b144b55 built on each pair of forks.
- ldk-node builds the node without contacting the Electrum server. Starting it
  connects through electrum-client's `Client::from_config`, which tries once,
  so a refused connection fails the start at once and an unanswered one after
  the connect timeout of 10 s (`SyncTimeoutsConfig::per_request_timeout_secs`
  by default). The start then waits for the first fee update, at most 10 s, and
  the first Lightning wallet sync, at most 30 s
  (`SyncTimeoutsConfig::fee_rate_cache_update_timeout_secs` and
  `lightning_wallet_sync_timeout_secs` by default), and fails if either does;
  with the connect and its `server.version` read, a server that accepts and
  then stalls holds the start for at most about 60 s. A later call gets up to
  four attempts (`ELECTRUM_CLIENT_NUM_RETRIES` is 3), each reconnect counting
  as one, within one deadline 10 s after it starts: the ldk-node fork sets
  electrum-client's `call_timeout` to `per_request_timeout_secs`. After a
  failure the client sleeps 2, 4 and 8 s between reconnects, but starts no
  retry once the deadline has passed and no sleep that would end past it.
  Every read that would wait on the socket checks the deadline, and so does a
  call waiting for another call's read, so a server that keeps sending other
  lines, notifications among them, holds a call only to its deadline. Each
  write and each read waits at most the same 10 s, and so does a connect to one
  address (a host name with several splits it among them), so the operation
  under way at the deadline ends within 10 s of it. A silent server holds a
  call for 10 s, its read. A call that fails at once reconnects after 2 s and,
  if that fails at once too, after 4 more; a connect begun just before the
  deadline holds the call for about 20 s in all, the handshake's read then
  failing on the deadline. A write that stalls adds up to 10 s, and so, for a
  host name, does its lookup, which no timeout bounds; a call queued on the
  client's lock behind another call's reconnect waits for that reconnect. A
  call that the deadline stops fails with `AllAttemptsErrored`, including one
  whose answer is still arriving. These bounds are for plain TCP: over TLS a
  read can outlast the socket timeout: rustls reads from the socket until a
  whole record decrypts, so a server that sends a byte every few seconds holds
  it (inferred, not traced). These durations
  are computed from the code, with std's socket timeouts taken to hold on
  ESP-IDF's lwIP; the board measured the first connect and the fee update's
  call (next item). A
  background sync or fee update that fails is logged and runs again at its next
  interval: 30 s for the Lightning wallet, 80 s on-chain, 10 minutes for fees.
  Checked 2026-11-29: ldk-node `src/chain/electrum.rs`, `src/chain/mod.rs`,
  `src/lib.rs` (`start_inner`), `src/config.rs` (fork 6c0cd1a); electrum-client
  0.25.2 `src/client.rs` (`impl_inner_call`, `ClientType::from_config`),
  `src/raw_client.rs` (`connect_with_total_timeout`, `_reader_thread`). Checked
  2026-12-04: electrum-client fork 7d38b81 `src/client.rs` (`impl_inner_call`),
  `src/raw_client.rs` (`_reader_thread`, `recv`), `src/deadline.rs`,
  `src/config.rs` (`ConfigBuilder::call_timeout`); ldk-node fork 734a590
  `src/chain/electrum.rs` (`ElectrumRuntimeClient::new`).
- On the board, with its state in VSS and its chain from the developer's
  Fulcrum, the node takes 430 ms from ldk-node's "Starting up" to "Startup
  complete", its first fee update 174 ms and its first Lightning wallet sync 29
  ms. Six incremental on-chain syncs, 80 s apart, took 2,186 to 2,701 ms. On an
  image whose threads stayed at priority 5, the first two took 1,717 and 1,607
  ms; that priority 0 costs the difference is inferred from one boot of each.
  Over mutinynet's public Esplora, at priority 5 on the throwaway firmware
  above, one took 3.0 s; the runs differ in server, network path and firmware
  as well as in protocol, so the gap is not the protocol's alone (inferred).
  Built for an address nothing answers (192.0.2.1, TEST-NET-1), the start
  failed when the connect timed out 10.0 s after it began, and the firmware
  halted 80 ms later. Built for a closed port on the board's loopback, the
  connect failed within 10 ms with os error 104 (`ConnectionReset`), and the
  firmware halted 90 ms later.
  Against a server that accepts, answers `server.version` and then answers
  nothing, the fee update's read timed out 10.0 s after the request, which lwIP
  reports as os error 11 (`WouldBlock`), and the start failed on the fee
  update's timeout 10.05 s after it. On electrum-client 3715872, without a
  deadline, the abandoned call reconnected three times, each reconnect
  answered and its read timed out, and it returned 54.4 s after the request;
  the firmware halted then, 44.4 s after the start failed, as dropping a tokio
  runtime blocks "indefinitely for spawned blocking tasks" (tokio 1.54.1
  `src/runtime/runtime.rs`, `shutdown_background`). The durations
  are ldk-node's own debug lines, raised to info for the measurement, and the
  console's timestamps. The image is 12,152,976 B of the 13,631,488 B factory
  slot. Checked 2026-11-30: `just run`, one boot. The failing boots and the
  stall, one boot each, ran on images that also kept the threads at 5 and
  differed in log and error text; they fail before the start returns, and
  nothing is lowered until it has. Checked 2026-11-29: `just run`, with
  `EMLIT_ELECTRUM_URL` set in the environment for the two failing connects; the
  stalling server was a script on Fulcrum's port in its place.
- On the forks with the deadline (electrum-client 7d38b81, ldk-node 734a590)
  the node starts on its VSS store with the stored seed and its wallet syncs
  again, 40,000 sat on-chain, with no Electrum errors; the image is
  12,756,288 B of the 13,631,488 B factory slot. Synced, on mutinynet's
  graph of 269 nodes and 693 channels, free PSRAM fell as low as 24,637,720 B,
  and at the last reading the largest free block was 25,690,112 B. Against
  the stalling server above, a script on another port of the development
  machine, the fee update's batch read failed with os error 11 10.06 s after
  the connect began (about 10.03 s after the script logged the request, across
  the two clocks), ldk-node's timeout fired 10 ms later, the call stopped at
  once, its first backoff ending past its deadline, and the firmware halted
  220 ms after the start failed. Checked 2026-12-04: `just run`, one boot
  each, the stalling one built with `EMLIT_ELECTRUM_URL` set in the
  environment.
- At 4daa211, with `compact-graph`, and on the same tree with the feature
  dropped from the firmware's `lightning` entry, on a VSS store whose graph
  RGS keeps at 59 nodes and 151 channels, one boot each: free PSRAM reads
  27,364,652 B with the feature and 27,706,304 B without just after the node
  starts, and from the next report, 2 minutes on, outside its dips,
  27,555,584 to 27,560,376 B with it and 27,472,700 to 27,474,732 B without.
  It dips to as low as 22,117,200 and 21,865,972 B, 5.4 and 5.6 MB below
  those levels; what holds it is not traced. Those lows are below the
  24,637,720 B of the 2026-12-04 run above on a larger graph, from an older
  build; what accounts for the difference is not measured. Internal RAM falls
  at worst to 366,843 and 362,843 B free, and the image is 11,678,640 and
  11,671,168 B of the 13,631,488 B factory slot. A graph read back from the
  store is sized for 115% of its stored channels and nodes, and ldk-node
  reserves the capacity the firmware sets, 1,000 nodes and 5,000 channels,
  only for a new graph, so these runs do not measure the feature on a graph
  sized for 5,000 channels. Checked 2026-12-12: `just monitor` with the
  feature, for 10.5 minutes, and `just run` without, for 8.5, the board's
  console; ldk-node fork 734a590 `src/builder.rs` (`network_graph_res`), LDK
  fork 4298881 `lightning/src/routing/gossip.rs` (`NetworkGraph::read`).
- electrum-client's fork reads each server line through `Read::take` and fails
  with `Error::LineTooLong` once it reaches `MAX_LINE_BYTES`, 2^23 bytes with
  the newline, without one; the error reaches every waiting call like a read
  error, and the line's first 8 MiB are dropped, so the next read takes the
  rest of it as a line, which fails to parse. A line's buffer is freed when
  the next read on its connection begins, so it stays allocated while the
  connection is idle, as does a line the deadline cut short. Batch
  calls go out as separate lines, so each response is its own line. The
  largest response electrum-client's methods ask for is
  `blockchain.transaction.get`; a transaction is at most 4 MB, "times 2 for
  hex-encoding", and servers "SHOULD pad messages to bucketed lengths (e.g.
  powers of 2, with a min size)", which 2^23 leaves 388,608 bytes for. ElectrumX
  defaults `MAX_SEND` to 8,100,000 bytes so that such a transaction "could
  still be served". Fulcrum's `max_buffer` (8,000,000 by default) bounds only
  its send backlog and "does *not* limit the size of transaction histories",
  which `max_history` caps at 125,000 entries, about 100 bytes each, so a
  script with more than about 80,000 entries fails against it. Every Rust
  allocation is in PSRAM (Behavior), the line buffer among them. The fork's
  tests run against a fake server on a loopback `TcpListener`:
  `line_of_max_line_bytes_is_read`, `endless_line_fails_at_max_line_bytes`,
  `line_past_max_line_bytes_is_dropped_and_reading_goes_on`,
  `line_is_freed_once_the_next_is_read`,
  `silent_server_fails_the_call_by_its_deadline_with_retries_left`,
  `notifications_do_not_hold_the_call_past_its_deadline`,
  `reader_past_its_deadline_hands_off_to_a_call_with_time_left` and
  `silent_server_without_call_timeout_retries_as_before`. Checked 2026-12-04:
  electrum-client fork f70d38e and 7d38b81, `cargo test --all-features`;
  Electrum protocol docs `docs/protocol-basics.rst` (spesmilo/electrum-protocol
  b3db795b3e); ElectrumX `docs/environment.rst`, `MAX_SEND` (spesmilo/electrumx
  b267f3c5ff); Fulcrum `doc/fulcrum-example-config.conf`, `max_buffer` and
  `max_history` (cculianu/Fulcrum 02e22da923).
- electrum-client 0.25.2 asks for protocol 1.4 to 1.6, and "the server should
  use the highest protocol version both support". Fulcrum v2.1.0 and v2.1.4
  serve 1.4 to 1.6, and v2.0.0 serves 1.4 to 1.5.3. Observed on the developer's
  server, which runs v2.1.4: it answered `server.version("emlit-check", ["1.4",
  "1.6"])` with `["Fulcrum 2.1.4", "1.6"]`, and `server.features` with
  mutinynet's block 0 as `genesis_hash` and `broadcast_package` true. ldk-node
  needs 1.6 only for zero-fee commitments: when its config enables them, off by
  default, or when the node already has a channel that uses them, its start
  fails on a server below 1.6. Checked 2026-11-29: electrum-client 0.25.2
  `src/raw_client.rs` (`PROTOCOL_VERSION_MIN`, `PROTOCOL_VERSION_MAX`);
  Electrum protocol docs `docs/protocol-methods.rst`, server.version
  (b3db795b3e); Fulcrum `src/ServerMisc.h` at v2.1.0 and v2.1.4,
  `src/ServerMisc.cpp` at v2.0.0; those two requests, sent from the development
  machine; ldk-node `src/chain/electrum.rs`
  (`BROADCAST_PACKAGE_MIN_PROTOCOL_VERSION`), `src/lib.rs` (`start_inner`),
  `src/config.rs` (fork 6c0cd1a).
- ldk-node runs a full scan only on an on-chain sync with no
  `latest_onchain_wallet_sync_timestamp` in the node's stored metrics, or with
  `force_wallet_full_scan` set, over Esplora and Electrum alike; a node that
  synced over Esplora has the timestamp, so its first sync over Electrum is
  incremental. The wallet's stored state, its descriptors, network, local
  chain, transaction graph, indexer and address pool, names blocks and
  transactions, not the source that served them; that nothing else ldk-node
  or LDK stores depends on the source is inferred from the store's keys.
  Checked 2026-11-29: ldk-node `src/chain/electrum.rs`
  (`sync_onchain_wallet_inner`), `src/chain/esplora.rs`, `src/io/mod.rs`
  (fork 6c0cd1a).
- The first connection runs on the thread that starts the node; every Electrum
  call after it runs on the node's tokio runtime through `spawn_blocking`, and
  a timeout that gives up on one leaves its thread running until the call
  returns. The fee update and each broadcast give up after 10 s, the Lightning
  wallet sync after 30 s and the on-chain sync after 60 s. VssStore's requests
  run on a runtime of its own (`StoreRuntime`, with as many blocking threads as
  its two workers), so Electrum calls cannot take its threads. One loop runs
  the background on-chain sync, Lightning wallet sync and fee update, each to
  its end or its timeout before the next; broadcasts run apart from it. LDK's
  Electrum sync holds a lock for its whole run, so a sync started while an
  abandoned one runs waits on its thread. ldk-node's `Runtime::block_on` enters
  `block_in_place`, which hands the worker it is called on to a new thread from
  the same blocking pool, and a task spawned on a full pool waits in its queue.
  Inferred, not measured: a server that answers within those timeouts leaves no
  call abandoned, so the pool holds only calls in progress, and a `block_on` on
  a worker that makes Electrum calls takes one thread for the handoff and one
  for each call. One that answers each request within 10 s but finishes a sync
  past its timeout, or a silent one, which holds each call for 10 to 30 s,
  leaves the fee update, the Lightning wallet sync and every broadcast
  abandoned at each try, and the on-chain sync too once it queues behind one of
  those or its connects are slow enough to pass its 60 s, so abandoned calls
  can fill the pool. A `block_on` on the node's one worker then queues its
  handoff, and every task on the node's runtime, peer messages and events among
  them, waits until one of those calls returns. Checked 2026-11-29: ldk-node
  `src/chain/electrum.rs`, `src/chain/mod.rs` (`start_tx_based_sync_loop`),
  `src/config.rs` (`SyncTimeoutsConfig`), `src/lib.rs` (`start_inner`),
  `src/runtime.rs` (`block_on`, `StoreRuntime`), `src/io/vss_store.rs` (fork
  6c0cd1a); rust-lightning `lightning-transaction-sync/src/electrum.rs`
  (`sync`, fork 3ec4cc1); tokio 1.54.1
  `src/runtime/scheduler/multi_thread/worker.rs` (`block_in_place`),
  `src/runtime/blocking/pool.rs` (`spawn_task`), `src/task/blocking.rs` ("tasks
  spawned using `spawn_blocking` cannot be aborted").
- secp256k1-sys's `lowmemory` feature takes ECMULT_WINDOW_SIZE from 15 to 4 and
  ECMULT_GEN_PREC_BITS from 4 to 2, and the image links one secp256k1, 0.29.100,
  which forwards it. Its tables `pre_g`, `pre_g_128` and `ecmult_gen_prec_table`
  go from 524,288, 524,288 and 65,536 B to 256, 256 and 32,768 B, and the ELF's
  loaded sections fall by 1,083,486 B, from 12,756,170 to 11,672,684 B,
  1,080,832 B of it those tables and 2,654 B of Rust code across crates, as LTO
  inlined differently; secp256k1-sys's code is unchanged. On the board, at 360
  MHz with the 128 KiB L2 cache, in µs per call, default then `lowmemory`, warm
  (256 calls back to back) and cold (each call alone after reading 512 KiB of
  PSRAM, so tables and code come from flash again): ECDSA sign 3,299 to 5,379
  warm, 14,343 to 12,561 cold; ECDSA verify 4,839 to 6,029 and 7,337 to 8,408;
  Schnorr sign 2,924 to 5,022 and 13,936 to 12,134; Schnorr verify 4,728 to
  6,135 and 9,080 to 10,331; public key from secret key 2,843 to 4,943 and
  11,296 to 9,590; BIP 32 normal child of an xpriv 6,515 to 10,232 and 22,469 to
  22,200, of an xpub 3,756 to 4,929 and 13,402 to 14,363; ECDH 5,443 both ways
  and 9,496 to 9,468. Cold, signing is faster, as it reads the whole generator
  table and the table halves. Each figure is the median of 4 boots, whose spread
  is under 0.3%; the calls ran on a thread with its stack in PSRAM before the
  node started, on BOLT 8's test vector keys and BIP 32's test vector 1, timed
  by std's `Instant`, each primitive after one untimed call, its inputs and
  outputs behind `black_box`. espflash's sizes of the two images with the
  harness were 12,773,792 and 11,690,400 B. ldk-node's "Starting up" to "Startup
  complete" took 440 to 460 ms default and 400 to 470 ms with `lowmemory`, and
  the first Lightning wallet sync 31 to 51 and 33 to 63 ms, 4 boots each, with
  no peer connected. Inferred, not traced: for one HTLC sent and fulfilled, the
  node signs 3 commitment and HTLC signatures, about 6 signing operations as LDK
  grinds for low r (secp256k1 0.29.100 `src/ecdsa/mod.rs:352`, "In average, this
  function will perform two signing operations"), verifies 3 (BOLT 2,
  "Committing Updates So Far: `commitment_signed`", receiving node) and derives
  at least 16 public keys from secret keys (`revoke_and_ack`'s points and LDK
  4298881 `ln/channel_keys.rs:181`), which costs a payment about 50 ms more warm
  and saves about 35 ms cold, more of either if LDK derives more keys. Checked
  2026-12-07: `just size`, `riscv32-esp-elf-nm`, `cargo tree -e features -i
  secp256k1-sys`; secp256k1-sys 0.10.1 `build.rs:34`; `just run` and `just
  monitor` of a harness, not committed, built as above.

## Open Questions

- **Graph growth:** the node's mutinynet graph is sized for 1,000 nodes and
  5,000 channels; on mainnet a graph sized for 5,000 nodes and 25,000
  channels, as the routing measurements used, sits 609 channels above today's
  network. Past that its key vectors grow, and past about 7,200 nodes or
  28,700 channels its tables grow by copying, holding old and new at once. The
  bounds RGS has are loose. ldk-node accepts a 15 MiB snapshot, about ten
  times today's network from an honest server, and a hostile one can
  encode an announcement in a few bytes, so RGS's 630,000 channels, about 26
  times today's, bind first (inferred from the format). That either would
  exhaust PSRAM is inferred. Settled by a bound on the graph, chosen with a
  measured peak at two to three times today's network.
- **Routing latency:** is 0.7 s at the median, 2.6 s at worst, fast enough for
  paying, and can hot graph data live in internal RAM? Settled by profiling
  where a route spends its time.
- **Scorer:** LDK's default probabilistic scorer is empty until it learns from
  payments, and its memory with history is unmeasured. Settled by measuring it
  after it has scored a run of payments.
- **Snapshot download:** 9 to 68 s over the internet. Window scaling needs
  lwIP's buffers in PSRAM (`CONFIG_SPIRAM_TRY_ALLOCATE_WIFI_LWIP`). Settled if
  the node fetches snapshots often enough for it to matter.
- **Chain source on mainnet:** a public Electrum endpoint over TLS, in place of
  the developer's server on plain TCP; whether to trust that one server, which
  can hide a revoked commitment or let an HTLC deadline pass (Boundaries), or
  check what it says against others; whether LDK's Electrum sync, which LDK
  calls buggy for Lightning (Boundaries), is good enough to hold funds; and
  what Electrum's polling costs the device in bandwidth, against Esplora's,
  neither of them measured. Settled once the services are public.
- **Storage on mainnet:** channel state on the microSD card (for flash wear),
  in wear-levelled flash, or in VSS behind a copy on the device, as LDK
  anticipates for remote backups. VSS alone, as in development, is unsafe for
  real funds: without the network the node stalls or cannot start, and the
  server can roll it back (Boundaries). Settled by write rate per payment
  and card reliability.
- **Time:** where the node gets wall-clock time for invoice expiry (SNTP or
  block headers).
- **Backups and recovery:** on mainnet, VSS behind the copy on the device
  (Storage on mainnet), or a watchtower.
- **Provisioning:** how the VSS URL, the Electrum URL and the RGS URL reach
  the device; the seed is set up and the Wi-Fi credentials entered on its
  screen (specs 02 and 03). In NVS the seed sits in plain text while flash
  encryption is off, as the Wi-Fi password does, and anyone who reads the
  flash holds the node's keys and its VSS store.
- **Partition table and updates:** spec 04.
