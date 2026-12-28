# Spec 00: Overview

## Motivation

Emlit is a non-custodial Lightning node that runs on a microcontroller. The
keys and the signing live on a device small enough to carry. The device pays an
invoice without a phone or a server that holds funds for it. The node is
Tender's library (`tender-node`, https://github.com/sats-accepted/tender) over
ldk-node and LDK, in Rust.

The first board is the Waveshare ESP32-P4-WIFI6-Touch-LCD-3.5. It has an
ESP32-P4 with 32 MB of PSRAM, 16 MB of flash, a microSD slot, and an ESP32-C6
for Wi-Fi. The layout leaves room for other chip families, each under
`platforms/`.

The node manages its channels and signs for itself. It persists channel state
to a VSS server, reaches Lightning peers over Wi-Fi, takes chain data from a
remote source, and recovers from a crash at any point. It computes its own
routes over the public graph, which a Rapid Gossip Sync (RGS) server delivers.

**Rejected: no_std on esp-hal.** This is pure Rust on a stable toolchain, and
the simplest build. But esp-hal does not support the board's chip revision
(v1.3). On a v3 chip, Wi-Fi through the C6 would rest on embassy-net-esp-hosted
over esp-hal's SDMMC driver. esp-hal marks that driver unstable, and it has no
public example on a P4. The board's factory firmware uses ESP-IDF's ESP-Hosted,
and ESP-Hosted joins a network from Rust.

**Rejected: upstream LDK's network graph.** Upstream LDK sizes its graph for
63,000 channels and 20,000 nodes on mainnet (60,000 channels in 0.2.8). Every
channel entry holds its announcement and both updates inline, and RGS never
fills them. With 0.2.8, an empty graph took 162 MB on the desktop, and the
board aborted while it allocated 151 MB of it. Emlit builds LDK from a fork
(branch `wallet-0.3` of https://github.com/amackillop/rust-lightning, on
v0.3-rc5 with LSPS2 and splicing patches not yet upstream (Evidence)). The fork
lets the caller size the graph, and it boxes those messages and the node
announcement. Under a `compact-graph` feature, it also drops the x86-64
cache-line alignment of the graph's entries. The firmware turns the feature on
through `tender-node`'s feature of that name. The graph is then 8 MB empty on
the board. On targets without 64-bit atomics, such as the board's, the fork
also counts lightning-net-tokio's connections with a mutex.

**Rejected: plain LDK as the node's base.** Plain LDK leaves the integration to
the caller: persistence order, event handling, sweeping, the on-chain wallet,
and the LSP client. An integrator's mistake there loses funds. ldk-node is that
integration, with a BDK wallet and an LSPS client. A copy of its patterns in
plain LDK would freeze them, and someone would have to find and port every
later fix by hand. A fork with a few patches takes those fixes by rebase, as
the rust-lightning fork does. Plain LDK would need no tokio and would make a smaller image. How much smaller
is not measured. LDK's `lightning` crate is 4.8 MB of ldk-node's image, and a
full plain-LDK node would link most of it too, whereas the routing-only
firmware on LDK 0.3-rc3 (before 67fc4ca) linked little of it (inferred). Emlit builds ldk-node from a fork (branch `wallet-0.3` of
https://github.com/amackillop/ldk-node, on that LDK). The fork lets the caller
size the graph, set the RGS download timeout, and bound what its Esplora
clients read. It also numbers VssStore's writes and counts RGS syncs without
64-bit atomics. ldk-node's TLS is rustls over aws-lc-rs, whose C also comes
from forks: aws-lc-sys from branch `espidf` of
https://github.com/amackillop/aws-lc-rs, on 0.48.0, with AWS-LC from branch
`espidf` of https://github.com/amackillop/aws-lc, on v5.16.0. Upstream passes
`-pthread`, which ESP-IDF's GCC rejects. It falls back to `/dev/urandom` for
entropy, which ESP-IDF does not have. It also includes socket and terminal
headers that ESP-IDF's toolchain does not ship. The forks take entropy from
ESP-IDF's `getentropy` and build without sockets or terminals (Evidence).

**Rejected: emlit's own integration over ldk-node.** Tender drains and records
ldk-node's events. It carries the one-LSP policy that emlit shares: zero-conf
opens and splices, zero-fee commitments, no anchor fee reserve, one balance,
and spending fee limits. Because that policy stays in Tender, emlit does not
maintain a second copy of the same persistence and event-handling rules.

**Rejected: seeding a software DRBG once and turning the ADC source off.**
ESP-IDF suggests this for an application that cannot keep the source on. LDK
already works that way, from the seed and its start time. But TLS (rustls with
aws-lc-rs), BDK, and ldk-node's own key generation read the system RNG, so a
DRBG would have to replace that RNG for all of them (inferred from how they are
built, not traced call by call). Keeping the ADC source on reserves the ADC
for the RNG and keeps it running for as long as the node runs. Its power draw
is not measured.

**Rejected: state on the device.** The node keeps its state only in VSS
(lightningdevkit/vss-server), on every network, so that it can also run where
there is no local storage at all, such as a serverless host. ldk-node already
speaks to a VSS store. Because the state is off the device, it survives a reset
and a lost board alike, as long as the seed survives and no second board runs
on it. The cost is that the node trusts the server for availability and
freshness (Boundaries). That trust can be reduced later. A store on the SD card
or in flash would also need a filesystem mounted under ldk-node's filesystem
store, and measurements of its wear and of the stalls its writes cause.

**Rejected: forcing the core to no_std on ESP-IDF.** The device has std, and
LDK's std build changes no graph data layout. A no_std core would save nothing
and would make desktop and device measurements incomparable.

## Behavior

- No log, panic message, `Debug` impl, or console output carries the node's
  keys.
- The node's keys come from a BIP 39 seed. It is set up on the device's screen,
  either generated there or typed in, and kept in NVS (spec 03), so every boot
  of a board is the same node. An image does not start the node if it was built
  without a VSS URL, an Esplora URL, an RGS URL, an LSP node id, or an LSP
  address, or with an unparseable Esplora URL, RGS URL, LSP node id, or LSP
  address.
- To send Lightning payments, the device scans BOLT 11 and BIP 321 payment QR
  codes with its camera (specs 01 and 06).
- The node sets Tender's default fee limits: `max_liquidity_fee` at 2%
  proportional (no total cap), `max_onchain_fee_rate` at 25 sat/vB,
  `max_splice_in_fee_share` at 30%, and `max_routing_fee` unset (which defaults
  to 1% + 50 sat). Once a channel exists, Tender automatically splices
  confirmed on-chain deposits into it, so `max_onchain_fee_rate` and
  `max_splice_in_fee_share` spend funds without a tap. While an invoice
  recorded as needing bought capacity is unpaid and unexpired, a deposit waits,
  at most until its newest coin has about 6 confirmations. None of these limits
  applies to the fee of a force-close that the node makes itself, or to the
  fees of its claims on that close's payments (Failure Modes).
- State that an outgoing message depends on is durable before the message
  leaves the device.
- The node keeps all its state, graph and scorer included, in a VSS server, and
  keeps none on the device besides its seed. On mutinynet, the server is on the
  developer's network. A channel monitor update goes to the server only after
  the ChannelManager state written before it. The update is durable once the
  server acknowledges it. Until then, LDK keeps the channel frozen and sends
  nothing that depends on the update.
- The node sets every channel peer a `to_self_delay` of 1440 blocks, about ten
  days (LDK's default is 144, about a day). After a revoked commitment
  confirms, the node has those 1440 blocks to come online and take the peer's
  output (Boundaries). An offline board is the normal case, and nothing else watches
  for the node. An LSPS2 LSP caps the delay a client may set
  (`max_client_to_self_delay`), and ldk-node's client skips every offer whose
  cap is below its own delay. The development LSP caps it at 1440, so with a
  longer delay the node would never get its first channel, the one the LSP
  opens just in time (Evidence). The most an LDK peer accepts is 2016, whatever
  its settings. LDK says lnd shares this limit (Evidence).
- The device reaches the network through the C6, on 2.4 GHz Wi-Fi only, with
  credentials entered on its screen and kept in NVS (spec 02).
- The firmware runs on chip revision v1.x. An image for v3.x is a separate
  build.
- The graph syncs only once the wall clock is set. LDK with std checks each
  channel update's age against the system clock and subtracts two weeks from
  it. With the clock near 1970, that subtraction wraps in a build without
  overflow checks, so LDK rejects every update as stale. In a build with
  overflow checks, it panics.
- A snapshot that is more than about a week old applies no channel updates,
  because RGS backdates each update a week before LDK checks its age. When told
  the time, as ldk-node's sync tells it, RGS refuses a snapshot more than two
  weeks old outright.
- As the firmware starts, before anything random is drawn (TLS, the wallet), it
  switches the RNG's SAR ADC noise source back on. It keeps the source on while
  the node runs. Nothing else uses the ADC.
- The node starts only once the wall clock is set. LDK keys the random stream
  behind every handshake key and signing nonce with the seed and the node's
  start time, so the start time must differ on every start.
- Flash holds emlit's partition table: NVS, the node's slot, and an updater app
  that rewrites the slot from the microSD card (spec 04).
- The images built from the node's package run their code from PSRAM. At boot,
  ESP-IDF copies the code and its constants there from flash. The updater runs
  from flash (spec 04).
- Every Rust allocation comes from PSRAM. ESP-IDF's C components keep their own
  placement, which prefers internal RAM for small allocations.
- With each status line, every 2 minutes while the node runs, it logs the heap
  counters. On one line, it also logs the least free stack and the stack's size
  of the main task, the node's thread, tokio's threads (one figure, the least
  among them), and the UI's thread.

## Boundaries

Owns: keys and signing, channel state, peer connections, route computation.

Does not own: the Bitcoin chain. During development, chain data comes from an
Esplora server that the developer runs on mutinynet (Blockstream's electrs),
over plain HTTP, as VSS is. The node does not own durable storage either. A VSS
server holds the node's state, which the node encrypts with keys derived from
its seed.

Assumes: ESP-IDF and FreeRTOS underneath, the C6 running ESP-Hosted slave
firmware, and a 2.4 GHz network in reach. An RGS server supplies the graph and
is semi-trusted. It can omit channels, so that routes fail, or bloat the graph
until the device runs out of memory. On mutinynet, the development network, the
developer runs this server, because mutinynet's public one has stopped
updating. The node reaches it over plain HTTP, so anyone on the network between
the two can do the same things.

Tender trusts the configured LSP for zero-confirmation opens and inbound
splices (`trusted_peers_0conf`, `inbound_splice_min_depth = 0`), risking a
double-spent unconfirmed funding transaction. With zero-fee commitments (which
require `submitpackage`), it keeps no on-chain anchor fee reserve
(`per_channel_reserve_sats = 0`). Without a reserve, the node can have too few
coins to send a force-close of its own. It then relies on the LSP to publish
its commitment (Failure Modes; Evidence). Outbound splices wait for one
confirmation (`outbound_splice_min_depth = 1`), and the wallet contributes only
to its own splices (`contribute_only_to_own_splices = true`). Separately, emlit
assumes that the LSP imposes no channel reserve on the node
(`disable_client_reserve`).

On every network, the node trusts the VSS server with its state, for
availability and for freshness. Without the server, the node cannot start.
While the node runs, a write that the server does not acknowledge freezes a
channel or reboots the board (Failure Modes). The server sees no contents. It
does see the ciphertext and its sizes, the timing, the store id, a public key
derived from the seed, and obfuscated keys that are the same on every write. So
it sees which keys are rewritten and how often. Nothing that VssStore stores
dates a value. So the server, or anyone who restores an old backup of it, can
serve back a consistent older set of the node's state, and a node that keeps no
state of its own cannot tell it from the current one (Evidence). The oldest
such set is an empty store, from which the node starts as a new one with no
channels (inferred). A channel monitor served back older is a revoked state. If
it is broadcast, the peer can take the whole channel. An honest peer proves
that the node is stale when they reconnect, and LDK then panics instead of
broadcasting, unless the node closes the channel first (Failure Modes). A
server that colludes with the peer can withhold that proof. The peer can then
take the channel once the node broadcasts the revoked commitment (inferred).
During development, the network between the node and the server is trusted as
much as the server. Requests go over plain HTTP, and VSS's signature-auth token
covers neither the request nor a nonce. Anyone on the network who sees one
request can therefore replay its token for a day, to delete keys or put back a
value seen earlier. One board runs on a seed at a time. VssStore writes every
key unconditionally, and the last write wins, so two boards on one seed
overwrite each other's channel monitors (inferred to end the same way). The VSS
store id is derived from the seed by `Mnemonic::vss_store_id` (HMAC-SHA256
keyed by the `m/877'` private key, 64 lowercase hex characters). After
`VssStore` checks `vss_schema_version`, Tender checks
`tender / "" / schema_version` and refuses a store that holds LDK keys without
a `tender` namespace.

During development, the Esplora server, and the network between it and the
node, are trusted with chain data. Requests and answers go unencrypted. LDK's
sync checks, by its Merkle proof, that a transaction the server reports
confirmed sits in a block header the server supplied, but it does not check
those headers themselves. The on-chain wallet's sync takes the server's word
for a confirmation (Evidence). Nothing makes the server report everything. So
the server, or anyone on that network, can hide or delay a transaction, its
confirmation, or a block, and can drop what the node broadcasts.

A revoked commitment that the peer broadcasts is such a transaction. The node
can take the peer's output of it at once. But once that output's delay runs out
(the `to_self_delay` the node set for its peer (Behavior), counted from the
commitment's confirmation), the peer can spend the output first. A hidden block
or confirmation also costs HTLCs. An HTLC that the node was offered, and holds
the preimage for, must be claimed on-chain before the peer can time it out at
its `cltv_expiry`. An HTLC that the node offered must be timed out on-chain
before the node can fail back the incoming HTLC it forwarded, and that must
happen before the incoming one expires (Evidence; the last deadline inferred).

The server also learns, tied to the node's network address:

- every script that the on-chain wallet watches (each address it has revealed,
  and on a full scan the ones past those on each of its two keychains, until 20
  unused in a row),
- every transaction and output that LDK registers, each channel's among them,
- every transaction that the node fetches, and
- every transaction that it broadcasts, as the node's own (Evidence).

The node limits each response it reads: a raw transaction to 4 MiB, above the
4,000,000-byte consensus maximum, and any other answer it reads whole (JSON,
hex, or text) to 1 MiB, far above the few kilobytes those answers take
(inferred). It follows no redirect and keeps at most 512 B of an error's body.
The on-chain wallet takes no transaction from Esplora's JSON, whose size has no
consensus bound: one standard-relay transaction prints as about 6.9 MB
(Evidence). The wallet reads a script's history pages as they arrive. Of each
transaction, it keeps only its id, its status, and the outputs its inputs spend
(its prevouts). It fetches each transaction it lacks raw.

One transaction's prevouts may count at most 1 MiB, at 44 bytes and the script
for each. Past that, the page fails, and with it every on-chain wallet sync
from then on, because the sync stops at the first script that fails. A standard
transaction counts at most about 230 KB, so only a non-standard transaction
passes the limit, and only a miner who takes such transactions puts one on
chain (Evidence; inferred). The prevouts that one page keeps may hold at most 4
MiB of memory. A transaction whose prevouts would pass that is kept without
them, and the wallet cannot tell its fee. The node logs the transaction's txid
as a warning and records its fee as 0. About 11 of the standard-relay
transactions with the most inputs, about 1.1 million vB in one page, use up
most of that 4 MiB (Evidence; inferred).

The wallet makes one request at a time, because each walk in flight holds its
own page's prevouts and the transactions it has fetched (inferred). LDK's sync,
the fee update, and broadcasts run beside it, each under the same response
limits. Whether PSRAM holds their worst case together, beside a graph larger
than mutinynet's, is not measured. The wallet reads a script's history page
after page with no limit on pages. A limit would let anyone stop its sync with
enough small payments to one address, about a thousand for 40 pages (inferred).
Channel monitoring does not depend on the wallet's sync, because LDK's sync
fetches transactions raw (Evidence).

What the wallet keeps has no bound. It holds every transaction that its
scripts' histories list, with the prevouts it was given, until the sync ends,
and then keeps them in memory and in its store. About 40 or fewer of the
standard-relay transactions with the most inputs that pay the node's addresses,
about 4 million vB, would fill PSRAM. The wallet would then fail on every load
(Evidence; inferred, not measured). The wallet never sees a script's
unconfirmed transactions past the server's first 50. One malformed header line
can lift the limit on response headers of LDK's sync and of VSS's client
(Evidence; inferred).

## Failure Modes

To be written as each mechanism gets its own spec. Every one of them inherits
this rule: a reset can come at any instruction, and the node must come back
without losing what it signed.

The node needs the VSS server to run and to start. It also needs a wall clock
within a day of the server's, because every request signs the time. A write
that still fails after the client's retries, up to about five minutes of them,
does one of three things:

- A monitor write is not tried again, and its channel stays frozen until the
  node restarts.
- A ChannelManager write, or a graph or scorer write as the node stops, panics
  ldk-node's background processor, which aborts the firmware and reboots the
  board.
- Any other graph or scorer write is only logged.

`VssStore` reads `vss_schema_version` from VSS first. Then Tender reads its
`tender` schema key and builds ldk-node. While the server is down, `VssStore`
setup (or a later read) fails once the client's retries run out. The firmware
logs the error, shows it as the halt (spec 01), drops Wi-Fi, which the node no
longer needs, and waits for a reset or for a person to ask for setup (spec 02).
Work that the halt left running (below) then fails on its sockets (inferred).

If Tender's event loop ends (`Wallet::events_ended()`), the firmware halts with
that cause, then stops the wallet cleanly (`Wallet::stop()`).

If the first balance read fails (once `VssStore`'s retries run out) or a local
`status()` read fails (runtime shut down), the firmware halts with that cause,
then stops the wallet cleanly (`Wallet::stop()`). A balance read may fail
without the firmware having taken its result when the node stops. That failure
is logged once the reader has stopped.

A write to the node's payment store, or a write that records which of the
on-chain wallet's coins are locked and for what, may fail or be abandoned. Its
outcome is then unknown, and ldk-node fail-stops. It refuses every later send,
splice, and change to those locks, stops itself, and calls the firmware's
handler once, in the thread whose write failed. That thread may hold a payment
lock or the lock on the lock records, or be in a `Drop` (Evidence). Lock
records change as a deposit is spliced in, and can change as the node starts
and after an on-chain sync, so a node that never sends can fail-stop too.

The handler only keeps the cause and wakes the boot deadline's thread, the
node's thread, and its in-flight wallet calls, without taking the boot phase's
lock. It does not log, block, or call the wallet, because a log line there
would hold ldk-node's lock through the console's. The node's thread checks for
the fail-stop before its other checks, about once a second, and before and
after it asks the wallet for an address, so it answers no request after it has
seen one. That wake cancels in-flight wallet start, lock report, status read,
follower join, and address calls. Their blocking tasks are detached on the
runtime, which the fail-stop leaves running, so a slow status read or address
VSS write does not delay the halt or answer a request after it (Evidence).
While the firmware waits for the first balance, the boot deadline's thread
wakes at once to show the halt screen, and the node's thread checks the cell
within 1 s to stop the wallet. It halts with the fail-stop and logs its cause,
whatever else it sees stop. It also logs any replaced reason that finished on
the same poll. A call cancelled mid-flight loses its own error, and an
abandoned start is logged as such. A start that fails after a fail-stop halts
with the fail-stop too.

`Wallet::stop` then lets Tender's event loop finish the event it is on, as for
any stop, and answers that the node is not running. ldk-node's own stop runs on
a thread of its own, detached, and nothing reports its end (Evidence). That
stop still needs the runtime. Shutting the runtime down would cancel LDK's
background processor, and the stop panics on the cancelled task, which resets
the board. So after a fail-stop, the firmware leaves the runtime running
instead of dropping it (Evidence). A fail-stop that the runtime's own shutdown
raises comes too late for that, and it finds ldk-node's stop sequence already
run, so it waits on nothing (inferred). ldk-node's stop also abandons a lock
write that is still retrying: one from a background task once 5 s pass in which
none of those tasks ends, and one from handling an LDK event 30 s after that.
So stopping a node whose VSS is down can raise a fail-stop. The halt already
shown stands, only ldk-node logs the cause, and the runtime is left running if
the cause is set by the time the wallet has stopped. If the cause is set later,
it comes too late, as above (inferred).

The firmware builds the node once a boot, so nothing builds again on that store
before a reset. A reset builds afresh from the store. That recovers only if no
write that the stopped session sent commits after the new one starts. ldk-node
requires the server to fence an old session's writes, and VSS writes are
unconditional (Evidence), so this rests on the same unguarded rule as one board
per seed (inferred). The halt does not restart the board, so a store that
fail-stops at every start halts every boot and never loops.

The boot deadline shares the fail-stop cell and checks it before it fails a
boot as late. A fail-stop recorded before the deadline commits halts the boot
on the fail-stop, with no restart and no duplicate halt log. A fail-stop
recorded before the boot accepts the node as running refuses to transition to
running or clear the restart count (once running is committed, the deadline
still clears the count). Only a fail-stop recorded after the deadline has
already committed loses to it: the board restarts if restarts remain, or logs
after the deadline's halt if they are spent.

The node reads the record of who holds each locked coin, and the mark that the
record was ever written, as it starts. If either read still fails after
`VssStore`'s retries, the start fails and the firmware halts, as for the reads
above. The halt says that the store could not be read. Only ldk-node's log line
names the record. A reset tries again.

A record that was deleted, or that does not decode, does not stop the start.
ldk-node rebuilds it from the wallet's locks. Every locked coin stays locked,
and deposits are spliced in again from that start. A coin that no splice LDK
lists accounts for is then held, because the reason it was locked is lost. No
deposit uses it, though a force-close can still spend it for its fees. It is
freed only once a transaction that spends it is 6 blocks deep, which for some
coins never happens. A coin that a listed splice does account for becomes held
too if that splice ends without spending it. After a start that rebuilt the
record, and after every start while a coin is held, the firmware logs one
warning, with why the record was rebuilt and the number and the worth of the
coins held. A coin that becomes held while the node runs is first in the next
start's warning. It shows on the status screen from the next balance read. The
screen names the held satoshis as set aside and still yours but unusable for
now, without suppressing the `uncounted` warning (spec 01, Screens; Evidence;
inferred).

A store that a firmware recording who holds each locked coin has written must
not go back to a firmware that does not record it. Nothing on the board
prevents this. Spec 04's floor compares versions, and the last firmware without
the record has the same version as the first with it, so flashing an earlier
build over USB is enough. The older ldk-node never reads the record. As it
starts, it unlocks each locked coin that no splice LDK still lists refers to.
As it runs, it unlocks the coins of a splice that LDK discards and those with a
confirmed spend. So it can unlock a coin that a splice this node signed still
spends, count it as spendable, and spend it again (Evidence; inferred).

A store that a firmware with Tender d859ff4 has started on must not go back to
an earlier Tender either. Here the older build refuses. The start moves the
store from schema 1 to schema 5 by writing its `schema_version`, and changes no
record. A build on schema 1 halts on it and names both versions (Evidence). As
above, flashing an earlier build over USB is enough to meet this.

A firmware that records owners again reads the record as it was left. It drops
the owners whose coins are spent for good or whose transaction can no longer
confirm, adds each splice LDK lists with its transaction, locks every coin an
owner still lists, and unlocks the rest. An out-of-date record of a splice can
therefore keep a coin locked too long but frees none. If a channel closed and
LDK archived its monitor in between, nothing shows that a splice of it can no
longer confirm, and a coin of that splice that nothing spends stays locked for
good. A splice that the older firmware signed and LDK no longer lists gets no
owner, and its coins are unlocked (Evidence; inferred). This paragraph and the
one above are for a wallet that opens no channel itself, as Tender's does not.

emlit must never delete the record or its mark. Without the record alone, a
start holds coins it could have used, some for good. Without both, it takes the
store for one that never had a record, and has only the splices LDK lists to
tell it which coins to keep locked.

A firmware that records owners, but on an ldk-node before 0624eff, cannot
decode a record with a held coin. It keeps every lock and splices no deposit
in, and leaves the record for a newer firmware to read (Evidence; inferred).

The open record of an invoice says whether the invoice needed bought capacity.
A firmware that does not know that mark skips a record that has it. So Tender
raises no expiry for the invoice there, and the record stays until the invoice
is paid or a newer firmware ends it. An invoice made by such a firmware has no
mark, so after an update no deposit waits for it, and a payment to it can fail
while a splice is on its way. Neither changes whether the node can claim a
payment that arrives (Evidence).

A running node halts in one order. The halt shows at once and is reported once.
From then on, main answers every request from the screen as halted, except
those for setup (spec 02) and for an update (spec 04). It routes send refusals
through the retained send answer slot (spec 01), so that a waiting send screen
is never left spinning. None of these requests reaches the node.

The node then drains any in-flight receive, send, and QR parse within one
shared 60 s deadline (`HALT_DRAIN`). It logs each one that finishes in time and
abandons any that outlast the deadline. A fee estimate and an activity page
read record nothing, so both are aborted instead, with the followers below. An
in-flight send is never aborted on Back or on a new scan, because Tender runs
hand-over on a blocking thread, and aborting it would detach an unfollowed
payment. Tender's detached blocking task may still hand over a send that was
abandoned at halt, with no firmware task following or logging it. LDK and VSS
hold the payment record and channel state. If the send was handed over, the
payment settles to the payee or fails back (off-chain or on-chain). The next
boot's balance reflects the settled outcome (or shows an unresolved send as
`outgoing` in pending until it is resolved). Duplicate protection refuses a
second payment only while the first is pending or succeeded. A failed or
never-recorded payment can be paid again if the invoice is scanned again. If
hand-over did not occur, the wallet keeps the funds.

The half of an abandoned receive that Tender detached may still record an
invoice after that, which the firmware does not log. A receive can take about
70 s with no write failing, so a halt soon after the request can abandon one.
If the receive was still waiting for a splice-in to start, nothing is bought.
An abandoned invoice that is still recorded, and that needed bought capacity,
makes a deposit wait like any other. An invoice recorded just as the receive is
given up is logged as recorded. If only the first of Tender's two writes lands,
the open record is left without its invoice, and Tender removes it at its next
start. No invoice is shown on the screen once the node halts, though ldk-node
logs each invoice it makes on the board's console (spec 01).

The node then stops every task that holds the wallet, including the invoice
follower and the send follower (`follow_send`), and waits for each to end,
because `Wallet::stop` needs the wallet to itself. At shutdown, `follow_send`
is stopped with unconditional abort-and-join (`unfollow`, not a
fail-stop-skipping wait), so `Arc<Wallet>` is always released, even when
fail-stop is already set. While the node is running, a newer QR parse or send
cancels any running send follower to free the single follower slot (the
cancellation wait stops on fail-stop instead). So an earlier send that is superseded before it settles may
go unlogged on the console, while LDK still settles or fails it and balance
reads update the balance. A lookup that Tender detached from one of these tasks
may still run, but it polls no timer of the node's runtime (Evidence).

The node then stops the wallet (`Wallet::stop`), and drops its runtime, unless
the node fail-stopped (above) or abandoned a receive, send, or parse. The half
of an abandoned invoice, send, or parse that Tender detached keeps running on
the runtime, so the runtime and its threads stay in memory
(`core::mem::forget`) until the next reset. Dropping the runtime would shut its
time driver down, and ldk-node's half, which polls a tokio timer after that,
would panic and reset the board (Evidence; inferred). tokio drops a task still
spawned on a dropped runtime at the task's next yield, and gives what runs on
its blocking threads at most 10 s (Evidence). A host name's lookup that
outlives that is left running and logged.

Stopping the tasks and the wallet can wait for a blocking thread. Tender
acknowledges each event with ldk-node's synchronous `event_handled`, whose
`block_on` hands the node's one worker to a blocking thread. `Wallet::stop`
also runs ldk-node's stop on one (Evidence). While lookups hold all 23, the
hand-off and the stop queue behind them in order. They also queue behind
lookups queued earlier, which a dropped request does not take off the queue.
The wait then lasts until `event_handled` returns or enough threads are free,
with each host name's lookup ending within lwIP's give-up time (below;
inferred). From the halt to the node being stopped takes at most 70 s, beyond
`Wallet::stop` and that wait.

`Wallet::stop` is not bounded. Tender first lets its event loop finish the
event it is on, VSS writes included. ldk-node then waits without a limit for
its cancellable tasks to wind down, then up to 5 s for each other background
task in turn, and up to 30 s for LDK's background processor, its final writes
included. Tender's loop runs until `Wallet::stop` tells it to stop, so a Tender
write can still fail after the firmware's last read of `events_ended()`, on an
event or on an invoice's expiry. `Wallet::stop` returns the error the loop
ended on: alone if the node itself stopped, or else with the node's own
failure. The firmware logs it, saying in the first case that the wallet
stopped, and does not show it. A loop whose end halted the node is logged that
way too, after the halt. An event not marked handled replays at the next start
(Evidence). Tokio's 10 s blocking-thread shutdown timeout is timed with std's
`Condvar` timed waits, which ESP-IDF measures on the board's wall clock, so a
backward SNTP correction made as one of them begins lengthens it by the
correction (Evidence; inferred).

A node that started on state older than a channel's latest learns this from an
honest peer when they reconnect. The peer's `channel_reestablish` carries a
revocation secret that proves the node's state is old. LDK then logs that it
has fallen behind and panics instead of broadcasting its commitment, as BOLT 2
requires (Evidence). The panic aborts the firmware and reboots the board, which
loads the same state again. So the board reboots each time it reconnects to
that peer. The restart count, which a panic starts over, never halts it, and
the whole node is down from shortly after every boot. LDK sends the peer no
`error`, which BOLT 2 says it SHOULD, so an honest peer does not fail the
channel. The channel's funds stay locked until the peer force-closes. LDK's
panic message says how to recover (Evidence; inferred).

That proof can come too late, or not at all. If the old state holds a payment
close enough to its expiry, or past it, LDK can close the channel over that
payment (below) before the peer proves the state old. A peer that has already
closed the channel does not send the proof. An LDK peer answers with an invalid
`channel_reestablish` and an `error`, and the node then closes too, unless it
has seen the peer's close confirm. If the commitment that the node closes on
was revoked and confirms, the peer can take the whole channel balance. With too
few coins to send it, the close waits, and a later deposit can still send it.
An honest peer that learns of the close publishes its own latest commitment,
and once that confirms, the old one cannot (Evidence; inferred).

LDK force-closes a channel by itself in these cases:

- A received payment that the node has claimed is still open in the channel 36
  blocks before it expires, as after a long silence from the LSP.
- A payment that the node sent is still open 3 blocks past its expiry.
- A start finds the stored ChannelManager behind the channel's monitor.
- The LSP breaks the protocol or sends an `error`.

The commitment pays no fee, so LDK hands it to ldk-node in an event that asks
for a child transaction that does pay a fee, and LDK broadcasts it no other
way. ldk-node pays for the child from the on-chain wallet's confirmed, unspent
coins, including coins locked for a splice, and sends both transactions to the
Esplora server together. If those coins cannot pay LDK's target fee rate within
the child's 1,000 vB, it sends neither. LDK asks again about every 30 s and
after a restart, so a later deposit can get the close out (Evidence). Sending
it does not mean that it is relayed or confirms.

None of Tender's fee limits applies to that fee. LDK's target starts at the fee
estimate. While the close is unconfirmed, LDK can raise the target, each time
to no more than 5 times the estimate of that moment. It does not lower the
target when the estimate falls. The fee can take every coin the on-chain wallet
has. Once the wallet sees the child spend its only coin, it cannot raise the
fee (Evidence; inferred).

While no commitment confirms, the channel's balance stays locked. If the node
cannot send its own commitment, that lasts until the LSP publishes one. An LSP
that follows BOLT 1 does so on the `error` that LDK sends it as the channel
closes, or when they next reconnect. A received payment that the node claimed
but the LSP did not settle is also at risk. Once it expires, the LSP can
publish its commitment and try to take the payment back, which the node can
only race with its own claim. An Esplora server that does not relay the node's
close leaves the node in the same place. The status screen says only that some
funds may be left out (spec 01). Once the node's own commitment confirms, LDK
releases its output after 6 blocks or the delay the LSP set, whichever is
longer, and then sweeps it to the on-chain wallet, or waits to while fees are
too high (below) (Evidence; inferred).

A confirmed commitment does not yet secure a received payment that the node
claimed. Claiming it takes another transaction, whose fee also comes from
confirmed on-chain coins at LDK's target rate. If the close's child took those
coins, or there are too few, LDK does not send that claim, and once the payment
expires, the LSP can take it back (Evidence).

While fees are too high to claim a closed channel's outputs (spec 01), LDK can
write its whole sweeper state to VSS about every 30 s, for as long as they stay
so. It does this when a new batch of outputs cannot pay its fee, or when an
output left from a partly confirmed sweep is not worth its own fee. It does not
do this when every waiting output is new and worth no more than the fee of its
own input. A write that fails is logged, and a later run writes the state again
(Evidence).

Building the node does not contact the Esplora server. Starting it updates the
fee estimates, then syncs the Lightning wallet. The start fails if either step
fails or outlasts its timeout, 10 s and 30 s, and the firmware then halts as
above (Evidence). Tender enables zero-fee commitments from the first start, so
starting always checks that the server takes `submitpackage`, and fails if that
check fails.

Each request has one deadline 10 s after it starts
(`per_request_timeout_secs`). It covers the host name's lookup, the connect,
the request, and the whole response. A failed connect, a reset, and the
deadline fail the request without a retry. Only a 429, 500, or 503 status is
retried, up to six times, after 256 ms and then doubling (Evidence). A server
that accepts and then stalls fails the start about 10 s after its fee request,
and a closed port fails it at once (computed from the code, not yet run on the
board). A response that takes longer than 10 s to arrive fails, however honest
the server. A long script history on a slow link is one example.

Both clients run as tasks on the node's tokio runtime, so a timeout drops its
request, connection and all, with one exception. A host name's lookup runs on
one of tokio's 23 blocking threads, and a dropped request leaves it running
until it returns. No timeout of the client's bounds it. lwIP's resolver gives a
lookup up after four tries a server, about 7 s a server, over at most three
servers. That time doubles for a server that answers the IPv4 query with an
error and does not answer the IPv6 one at all (Evidence; computed from the
code, not yet run on the board).

A `block_on` on the node's worker hands the worker's other tasks to a blocking
thread, so a full pool stalls the node. lwIP runs at most four host names'
lookups at once and fails a fifth. Lookups of an invoice's payment hold threads
too. A follower that the node stops for a newer invoice can leave one behind,
waiting for a lock that ldk-node's handler of a claimed payment holds while a
store write is retried. In a pool of four, four of them would leave no thread
for the handler to go on in once VSS answers, with the worker held by Tender's
`event_handled`, which waits for another of the handler's locks. That stall
would last until a reset. A stall that outlasts the payment's HTLC can lose the
payment: LDK has stored its preimage by then, but the LSP may not have been
given it.

So the pool has `7 + 16` (23) threads:

- one for each of the 16 invoices a boot can make, because an invoice follower
  leaves at most one lookup behind,
- four for the rest of the node's baseline blocking work, and
- three for the send path (one for single-slot QR parse, one for an in-flight
  send, and one for an aborted send follower, whose `payment_record` read can
  wait on `mutation_lock` during a VSS stall).

QR parse is single-slot and refuses a concurrent scan as busy instead of
aborting, so parses of expired QR codes during a VSS stall cannot strand
unbounded blocking threads. Invoice and send lookups alone cannot fill the
pool.

A fee estimate's dry run (spec 01) is not counted in the 23, because it waits
on no store write (inferred from ldk-node's `estimate_routing_fee_internal`).
But aborting its task leaves the blocking call to finish, and tokio queues a
blocking call past the limit until a thread is free. Together with four host
names' lookups stuck as above, these calls can fill the pool, and the node then
stalls until one of those four ends. An activity page's live join (spec 01) is
not counted either. `Wallet::activity` runs it on a blocking thread, where
reading a payment's record can wait on `mutation_lock` during a VSS stall, and
aborting the read for a newer page leaves that thread waiting. Nothing bounds
how many of these a user who keeps reopening the screen leaves, so reopening
can fill the pool (inferred from the code; Evidence: the host run tested pools
of 4 and 20; the 23-thread bound that adds three send-path threads is inferred
from the code, see spec 01, Evidence for `mutation_lock` and blocking
hand-over).

If ESP-IDF cannot start a thread, for want of memory, tokio panics and the
board resets. A failed request's error keeps at most 512 B of the response's
body, which ldk-node logs for the on-chain wallet's client. Once the node runs,
a sync or fee update that fails is logged and runs again at its next interval:
30 s for the Lightning wallet, 80 s on-chain, and 10 minutes for fees.

A boot restarts the board, which resets the C6 with it (Evidence), in any of
these cases:

- the station fails to start, or has not reported started 15 s after the start
  call returns,
- the station fails to connect, or has not associated 15 s after the connect
  call returns, or
- the station has no address 20 s after it associates.

20 s is twice the longest wait for DHCP measured on a boot that joined.
Instead, a boot opens the setup screen (spec 02) if it has no stored
credentials, has a stored request for setup, or has credentials that have never
joined and fail to associate.

A boot never hangs, except while it waits for a person on a setup screen. There
the deadline does not run, and the screen ends in a restart, or in a halt if
the screen stops (specs 02 and 03). If a boot's node is not running with its
first balance reading 480 s after the firmware started, before the screen comes
up, the board restarts the same way, whatever step the boot is stuck in. It
halts instead if it is stuck before it has read its count.

480 s is longer than a boot takes that halts on a VSS it cannot reach: about 60
s for the Wi-Fi bounds above with ESP-Hosted's 5 s on each of their calls to
the C6, at most 30 s for the clock, and `VssStore`'s first request to VSS
(`vss_schema_version`), whose retries run out after up to about five minutes
(Evidence). A boot that halts on an Esplora server that accepts and then stalls
takes about 10 s after the build. One whose server answers each request just
inside its deadline takes at most about 40 s, the fee update's timeout and the
Lightning wallet sync's (inferred from the timeouts above).

A host name's lookup still running at its request's deadline does not hold the
halt, which shows at once. The deadline drops the request and leaves its lookup
on a blocking thread, which the halt leaves running after 10 s. While such
lookups hold every blocking thread, though, the node's stop waits for threads
to free (above; inferred). The node's build makes several requests in turn. So
a VSS that stops answering partway through can outlast the deadline, and so can
a slow build followed by a slow Esplora server. The boot then restarts as a
late one.

Once a boot has halted, by the deadline or otherwise, it takes no further step
except a person's request for setup (spec 02) or for an update (spec 04). It
shows no second halt and only logs it. A stuck step that returns after the halt
goes no further, and a node that starts as the halt comes is stopped again. A
halt by the deadline leaves Wi-Fi up until the stuck step returns, because that
step holds it.

The Wi-Fi failures and timeouts above and the 480 s boot deadline restart at
most three times in a row, counted together in NVS, then halt as above, say so,
and leave the count as stored. The count carries only across software restarts:
the board's own, and those that ESP-Hosted's host takes when
the C6 stops answering over SDIO (Evidence). Any other reset, by hand, by
power, or by a panic, starts the count over. A boot whose node runs clears it,
as do Join on the setup screen (spec 02), Acknowledge and Import (spec 03), and
Update (spec 04).

If the count's NVS namespace cannot be opened, the boot halts and says why,
because its Wi-Fi credentials are kept there too (spec 02). If the count cannot
be read, the boot logs why and boots without restarts, and halts where it would
have restarted. If a restart cannot be recorded, the boot halts, with that
error and the failure's error. A restart comes before the node runs, so a
passing Wi-Fi fault never restarts a running node. Once the node runs, a
dropped link is rejoined without a restart.

## Constraints

- Chip revision v1.3. ESP-IDF v5.5.6, like v6.0, builds v3.x images by default.
  A v1.x image needs `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y`, and a minimum
  revision of v0.1 or v1.0 keeps the flash at 80 MHz, which v0.0 caps at 40
  MHz.
- 768 KB of HP L2 memory and 32 MB of PSRAM. With the 256 KB L2 cache
  (`CONFIG_CACHE_L2_CACHE_256KB=y`, which takes 128 KB more L2 memory than
  ESP-IDF's 128 KB default), a firmware with Wi-Fi has about 470 KiB of
  internal heap (about 600 KiB at 128 KB L2 cache).
- The node's image runs from PSRAM (`CONFIG_SPIRAM_XIP_FROM_PSRAM=y`). The
  board then spends about 1.2 s running code for a payment it receives, against
  about 1.5 s from flash. A route takes as long either way. The copy adds about
  0.8 s to the boot and takes the image's size, about 9 MB, from the PSRAM
  heap, so every byte added to the image is one the heap loses. The heap is
  24.4 MB, of which the lowest seen free was 16.2 MB, on mutinynet's graph. The
  node must not run from PSRAM on mainnet until the graph's bound (Graph
  growth, below) is shown to fit the heap that leaves.
- 16 MiB of flash. With ldk-node, the image is about 9.1 MB, more than two app
  slots in 16 MiB can hold. secp256k1's precomputed tables are built small.
  That saves 1 MB of flash. When the tables are in cache, it makes signing
  about 1.6 to 1.7 times and verifying about 1.25 to 1.3 times slower. When
  they are not in cache and come from flash, signing is about 12% faster and
  verifying 1.15 times slower. With the code in PSRAM, the full tables take
  about 64 ms off a payment the node receives, which is not worth the 1 MB of
  flash and the 1 MB of PSRAM they take.
- The image is built for size, except the crates that encrypt and hash what the
  node stores: `chacha20-poly1305`, `bitcoin_hashes`, and `bitcoin-io` are
  built for speed. That takes about 50 ms off a payment the node receives, for
  8 KB of image. Built whole for speed, the image does not fit its flash slot.
- The sync needs about 10.2 MB of PSRAM, the 1.5 MB snapshot included, for a
  graph sized for 5,000 nodes and 25,000 channels. Once the snapshot is freed,
  the graph and routing over it take under 9.5 MB.
- On mainnet's graph, a found route takes about 0.7 s at the median from random
  payers and 0.05 s from the best-connected node. The slowest seen, a failed
  one, took 2.8 s. Routing back to back starves an idle task, which the task
  watchdog expects to run within 5 s.
- Once the node has started, the thread that calls into it runs at FreeRTOS's
  idle priority, 0. So do tokio's workers from their next unpark and the
  blocking threads that tokio starts from then on. A busy one shares its core
  with the idle task that the task watchdog watches, and every task above 0
  outranks it. Until then they run at ESP-IDF's pthread default, 5, because at
  0 the node takes 3 to 7 s longer to build and start. ldk-node's own threads,
  VssStore's runtime among them, stay at 5. So does a blocking thread that
  tokio started before, until its next unpark as a worker or its exit. Each
  thread lowers itself, because ESP-IDF's pthread spawn configuration cannot
  carry priority 0. A thread at 5 that waits on one at 0, on a std `RwLock` the
  other holds or for a tokio task's result, waits as long as tasks above 0 keep
  both cores busy.
- Wi-Fi is 2.4 GHz only, through ESP-Hosted over SDIO.
- Rust nightly, pinned, only to build std for `riscv32imafc-esp-espidf` and to
  record stack frames (`-Zemit-stack-sizes`).
- Threads that run ldk-node keep their stacks in PSRAM: 160 KiB for the thread
  that calls into it, and 384 KiB for each tokio worker and blocking thread,
  because one frame of LDK's peer handler takes 166,176 B (Evidence). A thread
  that a dependency spawns without a size gets 256 KiB, from `RUST_MIN_STACK`,
  which the firmware sets as it starts. ESP-IDF would give it 3 KiB. That stack
  is in PSRAM only when the spawning thread carries the inherited PSRAM
  configuration, as ldk-node's threads do. A thread spawned from an ESP-IDF
  task, or from main before main takes that configuration, would take 256 KiB
  of internal RAM. The UI's thread is the one that main spawns before that on
  purpose, with a 16 KiB stack in internal RAM (spec 01). A thread with its
  stack in PSRAM must not call ESP-IDF's SPI flash API to read, write, or
  erase, because ESP-IDF asserts that a task that disables the cache for a
  flash operation has its stack in internal RAM. An image that runs from PSRAM
  still disables the cache to map or unmap a page of flash, but not to read,
  and it disables the cache to write or erase only while some page is mapped.
  So such a write can pass every test and still panic later (Evidence).
- ldk-node needs ESP-IDF's eventfd VFS registered, for tokio's I/O driver, and
  ring's C code needs `-D__ILP32__` for the device.
- The main task, the node's thread, tokio's threads, and the UI's thread each
  measure their own stack, with no lock held, because the measure reads the
  whole unused part a byte at a time, which takes milliseconds for an unused
  384 KiB (Evidence). tokio's threads have one figure between them, because
  `block_in_place` hands the worker's role from one thread of the pool to
  another. A thread is measured as it unparks as the worker, at most once a
  minute across them all, and as it exits. The figure can therefore miss depth
  reached since a thread's last measure. A blocking thread is not counted until
  it exits, which one that is reused within 10 s each time does not. A thread
  that was the worker for less than that minute may not have been measured as
  one. The measure does not cover ESP-IDF's tasks, the deadline's thread, the
  runtime that ldk-node starts for VSS, or the threads that dependencies start
  themselves. VssStore's schema setup thread is one of these, and it has
  overflowed once (Evidence).
- rustc records each Rust function's stack frame in the image
  (`-Zemit-stack-sizes`), including std's and those of every dependency built
  from source, in a section that is not loaded. `just build`,
  `just build-remote`, and `just build-regtest` (spec 05) end by reading these
  records. They fail when one of emlit's own functions takes more than 2 KiB,
  an eighth of the main task's stack, unless `crates/frames` allows it a larger
  one and says why. They also fail when one of emlit's own has no frame
  recorded. Emlit's own are the functions on an emlit path, the methods of a
  trait impl whose type or trait names anything of emlit's, and std's and
  tokio's runners of an emlit closure or future. Libraries' frames are listed,
  not failed, and the largest is named. Every frame past the limit that is
  instantiated over an emlit type is listed.
- That check misses some cases. Emlit's code inlined into any other library
  generic counts as the library's, such as a closure in ESP-IDF's event
  subscription or a drop in `drop_glue`, and only a runner's first argument is
  read. A library function over an emlit type that is not inlined into emlit's
  also counts as the library's, a sort among them: it is listed past the limit,
  not failed. C, C++, and assembly have no recorded frame, including ESP-IDF's
  and aws-lc's. A recorded frame leaves out what realigning the stack skips.
  The check reads frames, not how deep calls go. It does not read the updater's
  image or the UI-only one.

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
  `CONFIG_ESP32P4_REV_MIN_FULL=1` and `"80m"`, for the node and the updater
  (`bootloader.bin` header byte 3 = `0x4f`). Even with `bootloader.bin` at
  `0x4f`, espflash v4.4.0 overwrites header byte 3 to `0x40` (40 MHz) unless
  `--flash-freq 80mhz` is passed; `justfile` passes `--flash-freq 80mhz` to
  both `espflash flash` and `espflash save-image`. On a cold boot with
  `--flash-freq 80mhz`, the board logged `SPI mode:DIO, clock div:1`,
  `boot.esp32p4: SPI Speed : 80MHz`, and loaded the 8.67 MB node image in
  1,462 ms (75 to 1,537 ms), against 1,847 ms (77 to 1,924 ms) at 40 MHz on
  e04c04a before c5664ab. Checked 2026-12-17: `espflash save-image` header
  byte 3 (`0x40` without the flag, `0x4f` with it), `espflash flash --help`,
  and board cold boots via `just run` / `just monitor` at e04c04a and fd46f3f.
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
  the boot. Waiting 60 s did not recover one, and neither did a disconnect and
  rejoin 20 s in (spec 01, Evidence, for what set them off). Boots that joined
  had an address within 10 s of associating. In 12 boots of a draft of the
  restarting image that waited 15 s, it took 1.7 to 2.3 s, and none needed a
  restart. Separately, about one boot in ten fails to associate, with
  `wifi_err_reason_t` 202 (AUTH_FAIL), with and without the UI. At each boot,
  ESP-Hosted's host pulses the C6's reset line before it brings up the
  transport, so a restart of the P4 restarts the C6. After each software reset,
  the console shows "Reset slave using GPIO[54]" and the station associates
  again. With every join made to fail, the board restarted three times, logging
  "1 of 3" to "3 of 3", and halted on the fourth boot. A reset by
  `just monitor` after the halt, with the count left at 3 in NVS, counted from
  "1 of 3" again. So did a reset after the second restart in a draft. The
  console read `POWERON` for those resets and `SW_CPU_RESET` for the board's
  own. In one of those runs, a boot failed to associate on its own, and the
  boot after its restart associated. ESP-Hosted's host also calls `esp_restart`
  itself when the C6 stops answering over SDIO. Checked 2026-11-27:
  `just flash`, `just monitor`, the forced failure in a build not committed;
  esp_hosted 1.4.7 `host/drivers/transport/transport_drv.c`
  (`transport_drv_reconfigure`, `reset_slave`), `host/port/src/os_wrapper.c`
  (`hosted_restart_host`) and `host/drivers/transport/sdio/sdio_drv.c` (its
  three callers).
- In 2 of about 48 boots, the console stopped after "system_api: 1 mac type is
  incorrect (not found)" and printed nothing more, where boots that join log
  `esp_wifi_remote_connect` 0.2 s later. A reset brought the next boot up.
  Between the two messages, the firmware sets the station's configuration and
  starts it. esp-idf-svc's `BlockingWifi::start` waits with no bound for the
  station to report started, and ESP-Hosted's host gives each synchronous RPC,
  the start among them, 5 s to answer. So the hang is that wait (inferred).
  Either the started event never came from the C6, or it came and the wait
  missed it. The event loop's handler wakes the wait without holding the lock
  that the wait checks under, so a wakeup between the check and the wait is
  lost (inferred; the two causes were not told apart). esp-idf-svc's timed
  waits restart their timeout on every Wi-Fi event, so they bound nothing while
  events keep coming. On boots that join, the station already reports started
  when the start returns: a build that gave it no time at all still joined.
  With the firmware's own check of the station's started flag made always
  false, the board restarted three times, logging "the station did not report
  started within 15s", and halted on the fourth boot. A build whose check for
  an address was made always false did the same, logging "no address from DHCP
  within 20s", and each of its boots had associated. Checked 2026-11-28 and
  2026-11-29: `just run`, `just monitor`, those builds, not committed;
  esp-idf-svc 0.53.0 `src/wifi.rs:2757`, `src/eventloop.rs:861` and
  `src/private/waitable.rs:87`; esp_hosted 1.4.7
  `host/drivers/rpc/wrap/rpc_wrap.c:58` and
  `host/drivers/rpc/core/rpc_core.c:782`.
- ldk-node's `stop` cancels its cancellable background tasks and then waits for
  them with no timeout. It waits up to `BACKGROUND_TASK_SHUTDOWN_TIMEOUT_SECS`
  = 5 for each next background task to finish, and up to
  `LDK_EVENT_HANDLER_SHUTDOWN_TIMEOUT_SECS` = 30 for LDK's background
  processor, its final persists inside that wait. Tender's `Wallet::stop` ends
  its event loop, awaiting the loop's current event, before it stops the node.
  It does not wait for the detached task behind a `receive`. tokio's runtime,
  when dropped, "blocks until all spawned work has been stopped. This can take
  an indefinite amount of time". `shutdown_timeout` leaks the work still
  running when it expires. An LSPS2 receive first waits on its connections to
  the LSP, whose host name's lookup has no timeout. Tender's start-up repair
  removes an open-invoice record with no invoice record beside it, and logs
  nothing. Checked 2026-12-22: ldk-node 1567da0 `src/runtime.rs`
  (`abort_cancellable_background_tasks`, `wait_on_background_tasks`,
  `wait_on_background_processor_task`), `src/config.rs`,
  `src/liquidity/client/lsps2/mod.rs`, `src/connection.rs`; Tender 7fdd484
  `crates/node/src/lib.rs` (`Wallet::stop`), `crates/node/src/wait.rs` (`end`),
  `crates/node/src/receive.rs`, `crates/node/src/invoices.rs`
  (`repair_open_invoices_with`); tokio 1.54.1 `src/runtime/runtime.rs`.
- In an image that runs from flash, a flash write, an NVS one among them, turns
  the caches off, and ESP-IDF first asserts that the calling task's stack is in
  internal DRAM, so a thread with its stack in PSRAM, as the node's, cannot
  write NVS. A draft that cleared the boot's restart count from the node's
  thread failed that assert as the node started, on every boot. Checked
  2026-11-29: `just monitor`; ESP-IDF v5.5.2
  `components/spi_flash/cache_utils.c:56` and `:127`.
- In an image that runs from PSRAM, a flash read leaves the caches on, and a
  write or erase turns them off, with the same assert, only while a page of
  flash is memory-mapped. Mapping or unmapping a page turns them off in any
  image, so `esp_partition_mmap`, a read of `otadata` and the first load of the
  partition table fail the assert on a stack in PSRAM. Checked 2026-12-24:
  ESP-IDF v5.5.6 `components/esp_mm/esp_mmu_map.c:379`, `:445` and `:642`,
  `components/app_update/esp_ota_ops.c:86`,
  `components/esp_partition/partition.c:135`,
  `components/spi_flash/spi_flash_os_func_app.c:234-245`,
  `components/spi_flash/include/esp_private/flash_mmap.h:17`,
  `components/spi_flash/cache_utils.c:57` and `:141`.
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
- With the feature turned on through `tender-node`'s `compact-graph` at Tender
  7fdd4848e88dc9cc2318a64c3dc1f787f04bae0a, which forwards it to the one
  `lightning`, the fork's 9eddac4ff, `ChannelInfo` is 208 B with alignment 8 and
  `NodeInfo` 20 B with alignment 4 on the device target; with the feature off,
  `ChannelInfo` is 384 B with alignment 128 and `NodeInfo` unchanged. Checked
  2026-12-22: rustc's const evaluation of `size_of` and `align_of` in a firmware
  build, not committed; `cargo tree -e features -i lightning` for the firmware;
  Tender 7fdd484 `crates/node/Cargo.toml:20`, `:33`.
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
- On RGS snapshot sha256
  55a546535925e1ca9be1df4deae55579e7845bd9835ee830efe9daa958ce71c6 (1,502,173
  B, 3,998 nodes, 23,905 channels), with the fork b050555cf on v0.3-rc5, a 256
  KB L2 cache and today's firmware profile, the board routes 112 of 160 sampled
  payments from random payers, and 58 of the first 80 of them when the
  best-connected node, with 1,834 channels, pays instead; the desktop finds as
  many. Times are ms, code in flash then in PSRAM: found from random payers,
  median 679 and 674, 95th percentile 1,254 and 1,246, worst 1,755 and 1,739;
  the slowest failed, 2,788 and 2,773; found from the best-connected node, 53
  and 50, 263 and 259, 485 and 480. Over all of a sample's searches PSRAM is 1%
  and 4% faster. In both images the graph takes 8.52 MB, the sync, its snapshot
  included, peaks at 10.2 MB above its start, and a route at 0.97 MB above its
  own. Checked 2026-12-24: one run each of a throwaway image, not committed, of
  the workload 1b334dd removed, with no node or Wi-Fi.
- The board received payments 2 to 4 of 1,000 sat over an open channel after a
  start. With the node's code running from PSRAM in place of flash, it runs
  code for 1,244, 1,192, and 1,178 ms from reading `update_add_htlc` to `paid`,
  against 1,818, 1,526, and 1,528 ms from flash, with 46 to 78 ms of each spent
  writing the console. The totals do not compare, because the servers were
  slower in the second run. ESP-IDF calls `app_main` 0.76 s later, at 2.79 s.
  The PSRAM heap is 24,415,616 B, not 33,554,432, and the internal heap is
  471,311 B, not 481,359. PSRAM free just after the node starts is 19,440,444
  B, not 28,621,508. The lowest seen, 16,177,484 B, came within 8.4 minutes of
  a start, on an image 0.1 MB larger. Checked 2026-12-24: the board's console,
  on mutinynet, one run each of throwaway builds, not committed, that hold 0.5
  MB more for their timings.
- A received payment makes 12 encryptions for the store before `paid`, 35,836 B
  in all. They take 59 ms at `opt-level = "z"` with the code in flash. With the
  code in PSRAM and `chacha20-poly1305`, `bitcoin_hashes`, and `bitcoin-io` at
  3, they take 9.0 to 9.3 ms, in an image that also had `secp256k1` and
  `secp256k1-sys` at 3. In PSRAM at "z", 13 to 14 encryptions of 42.0 KB take
  64 to 66 ms. Payments 2 to 4 after a start, as above, then take 2,132, 2,254,
  and 2,162 ms from `update_add_htlc` to `paid`. The board runs code for 1,067,
  1,171, and 1,146 ms of those, the console's 46 to 62 included. Payments 5 to
  7 of the same start take 2,663, 2,603, and 2,236 ms, running for 1,137,
  1,140, and 1,144. Payment 8 takes 8,675 ms, running for 6,643, and waits 6.8
  s of it for the LSP's `revoke_and_ack`. The board has sent its own messages
  by 0.6 s, and the LSP's message comes at 7.4 s. The payment brings the
  channel to update 200. At every 100th update, LDK writes the full monitor and
  then removes the last 101 updates, and the write counts as done only once
  each removal has returned. The LSP's SQLite store does not return from a
  removal until it is made, which took 7.6 s by the LSP's log. The board
  removes its own 101 in the same payment, which is most of the code it runs,
  but its VssStore returns from them at once. Its monitor counts as stored at
  0.5 s, and the removals end at 6.4 s without holding the payment up. The 50
  ms is the encryptions' alone: the running time varies by more than that
  between payments. secp256k1 at 3 did not change signing. With its full
  tables, secp256k1 itself at "z", and the three crates at 3, signing and
  checking take 112, 152, and 136 ms of payments 2 to 4. In the image above,
  with the small tables and secp256k1 at 3, they take 200, 190, and 242. So the
  64 ms that the full tables take off is the difference of the medians, 200 and
  136, over a change of both tables and level. The means differ by 77 ms. The
  PSRAM heap is 1,011,072 B smaller. The three crates at 3 add 7,584 B to the
  loaded sections, 9,141,522 to 9,149,106 B. Every crate at 3 makes an image of
  18.8 MB, for a slot of 14.7 MB. Every crate at "s", with secp256k1's full
  tables, makes an image of 13.9 MB, and two functions pass their stack frame
  limits. Checked 2026-12-24: the board's console, on mutinynet, with throwaway
  builds, not committed; `just size` for the three crates' cost; for payment 8,
  the LSP's log, rust-lightning b050555cf
  `lightning/src/util/persist.rs:1795-1843` and `:1917-1932`, and ldk-node
  5bad9b7 `src/io/sqlite_store/mod.rs:280` and `src/io/vss_store.rs:284`.
- During the sync the workload holds about 10.2 MB of PSRAM above what was in
  use before the download: the snapshot as downloaded (free PSRAM fell
  1,540,396 B across the download), the empty graph, and the sync's peak above
  its start. Checked 2026-11-17: `just run`, summed from its readings.
- The P4 runs at 360 MHz in front of 200 MHz PSRAM. The 2026-11-17 routing
  measurements used ESP-IDF's 128 KB L2 cache default (that cache misses on
  the graph account for most of the 270-fold gap to the desktop is inferred,
  not measured). `sdkconfig.defaults` selects 256 KB
  (`CONFIG_CACHE_L2_CACHE_256KB=y`), reducing `SRAM_HIGH_SIZE` by 128 KiB from
  384 KiB to 256 KiB. On a board cold boot of the Esplora node image at
  80 MHz flash and 256 KB L2 cache, after node start and a 140 ms RGS
  background sync, internal heap read 482,351 B total, 280,331 B free, lowest
  181,636 B, largest block 86,016 B. Checked 2026-11-15, 2026-12-16 and
  2026-12-17: the build's sdkconfig (`ESP_DEFAULT_CPU_FREQ_MHZ`,
  `CACHE_L2_CACHE_SIZE`, `SPIRAM_SPEED`), ESP-IDF v5.5.6
  `components/esp_system/ld/esp32p4/memory.ld.in:31` /
  `components/heap/port/esp32p4/memory_layout.c:89`, and `just run` /
  `just monitor` at fd46f3f.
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
  Unregistering it frees its table without checking for open descriptors.
  `VssStore`'s runtime is only shut down in the background and never joined,
  and each blocking thread the halt leaves running on the node's runtime
  holds that runtime's handle, and with it the waker, until it ends, so the
  firmware never unregisters it. Checked 2026-12-22: ESP-IDF v5.5.6
  `components/vfs/vfs_eventfd.c:383-397`; ldk-node 1567da0
  `src/io/vss_store.rs:360-368`, `src/runtime.rs:363-376`; tokio 1.54.1
  `src/runtime/blocking/pool.rs:520-526`, `src/runtime/io/driver.rs:55`.
- The P4's RNG mixes thermal noise from the SAR ADC, the RC_FAST_CLK
  oscillator's jitter and a BUF_CHAIN count. "When using the random number
  generator, make sure at least either the SAR ADC or RC_FAST_CLK is enabled.
  Otherwise, pseudo-random numbers will be returned", and "to ensure maximum
  entropy, it's recommended to always enable an ADC source as well"; it should
  be read at most at 1 MHz. Checked 2026-11-19: ESP32-P4 TRM v1.0, §36.3 and
  §36.4.
- ESP-IDF v5.5.2's bootloader enables the SAR ADC source at start and disables
  it before it runs the application, on every target, logging "Enabling RNG
  early entropy source..." and "Disabling RNG early entropy source...". On the
  P4, its `bootloader_random_disable` also turns off what its
  `bootloader_random_enable` turned on with `trng_ll_enable`. It calls
  `trng_ll_enable` only when the image's minimum supported revision is v3.0 or
  later. That this is BUF_CHAIN (the TRM's RNG_SAMPLE_ENABLE) is inferred from
  the register names. ESP-IDF's documentation says that a P4, having no RF,
  keeps the ADC source on at application start, which the code does not do. The
  secondary source, RC_FAST_CLK, "is always enabled in ESP-IDF", but "it is
  currently only guaranteed that true random numbers are produced when the main
  entropy source is also enabled". The bootloader's entropy does not carry
  over, as "the internal hardware RNG state is not large enough to provide a
  continuous stream of true random numbers". `esp_random` paces its reads,
  tested on the P4 at about 75 kHz of bytes. Checked 2026-11-19:
  `components/bootloader_support/src/esp32p4/bootloader_esp32p4.c`,
  `bootloader_init.c`, `bootloader_utility.c`, `bootloader_random_esp32p4.c`,
  `components/hal/platform_port/include/hal/config.h`,
  `components/esp_hw_support/hw_random.c`,
  `docs/en/api-reference/system/random.rst`; 2026-11-17: both log lines on the
  board's console.
- In the application, `bootloader_random_enable` writes `HP_SYS_CLKRST` without
  ESP-IDF's RCC lock. It writes the ADC's reset bit in `HP_RST_EN2` and its APB
  clock gate in `SOC_CLK_CTRL2`. The other bits of these registers belong to
  other peripherals, and ESP-IDF's LL header says they are "shared registers,
  so this function must be used in an atomic way". It also writes the ADC's
  clock source in `PERI_CLK_CTRL22`, a register it shares with LEDC and RMT,
  whose LL writers of it also require the lock. When main runs, ESP-IDF's own
  tasks already run on both cores: the IPC tasks, `esp_timer`, the FreeRTOS
  timer task, and the idle tasks. Between `periph_rcc_enter` and
  `periph_rcc_exit`, the call holds the RCC lock. That lock is a FreeRTOS
  critical section that masks interrupts on its core for the whole call, analog
  I2C writes included, though ESP-IDF asks that what runs under it be "as short
  as possible". The two functions sit in a private header, "not intended to be
  used directly by the developers". The one lock they take serves both bus
  clocks and resets, which ESP-IDF "may want to split ... into two spin locks
  in the future". The locks that the call takes itself, the RCC lock again for
  the analog I2C master's clock and the regi2c lock, nest on one core. It takes
  the RCC lock before the regi2c lock. A search of ESP-IDF's sources found the
  regi2c lock held on the P4 only in `regi2c_ctrl.c`, `rtc_clk_mpll_configure`,
  and `clk_ll_cpll_set_config`, and none of them takes the RCC lock under it.
  The PHY component's `phy_i2c_enter_critical`, which also takes the regi2c
  lock, is not built for the P4. Checked 2026-12-12: ESP-IDF v5.5.2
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
  from 29.6 to 54.6 s after boot. Each trip names CPU 0's idle task, with
  tokio's worker running on CPU 0. The graph holds its final 260 nodes and 669
  channels 31 to 41 s after the node starts. ldk-node builds in 3.1 and 3.05 s
  and starts in 3.2 and 3.7 s. With the threads at 0 from their start, it trips
  none in two runs of 330 and 365 s, the graph takes 52 to 73 s, and ldk-node
  builds in 5.4 and 6.9 s and starts in 4.8 and 6.5 s. With the calling thread
  lowered only after the start and tokio's still at 0 from theirs, in one run,
  it trips none in 490 s, builds in 3.4 s, and starts in 6.75 s. With tokio's
  threads lowered only after the start too, it trips none in two runs of 628
  and 515 s. It builds in 2.98 and 3.11 s and starts in 2.92 and 4.71 s, 20.5
  and 25.0 s after boot. It holds 260 nodes and 672 channels 62 to 72 s after
  the start in the run that logged its graph every 10 s, and internal RAM falls
  at worst to 341,243 B free. The screen's spinner and UI looked smooth at 5
  and at 0 from the start. ESP-IDF's idle task, given its turn, halts its core
  until the next interrupt, and does not yield within its tick. That a busy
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
- VssStore seals a version inside each encrypted value, but writes -1 as
  that version for every value and drops it on read. The counter that
  numbers its writes starts at 1 on every start and only orders the writes
  to one key within a run, so VssStore cannot tell an older value from a
  newer one. LDK's load compares the ChannelManager with each monitor,
  force-closing a channel whose manager is behind its monitor and refusing to
  load when a monitor is behind its manager, so only a consistent older set
  passes (inferred). Checked 2026-12-18: ldk-node `src/io/vss_store.rs:107-110`,
  `:187-200`, `:567`, `:584-589`, `:752-773` (fork c3eb0b6); vss-client-ng
  0.6.0 `src/util/storable_builder.rs:46-52`, `:70-97`; rust-lightning
  `lightning/src/ln/channelmanager.rs:20298-20306`, `:20717-20733` (fork
  8653ce2e1).
- BOLT 2, Message Retransmission: a receiving node, "if
  `next_revocation_number` is greater than expected above, AND
  `your_last_per_commitment_secret` is correct for that
  `next_revocation_number` minus 1: MUST NOT broadcast its commitment
  transaction. SHOULD send an `error` to request the peer to fail the
  channel." LDK checks that secret against its signer's point for the
  commitment the peer names, then logs and panics: "We have fallen behind -
  we have received proof that if we broadcast our counterparty is going to
  claim all our funds." Checked 2026-12-18: bkb, BOLT 2; rust-lightning
  `lightning/src/ln/channel.rs:11097-11110`, `:11146-11159` (fork
  8653ce2e1).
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
- aws-lc-sys 0.48.0 builds AWS-LC's C with the cc crate and passes `-pthread`
  on every target but emscripten, which riscv32-esp-elf-gcc 14.2.0 rejects
  ("unrecognized command-line option '-pthread'"). AWS-LC v5.16.0 knows no
  ESP-IDF, so it takes entropy from Linux's getrandom syscall or
  `/dev/urandom` (`OPENSSL_RAND_URANDOM`), which ESP-IDF does not register;
  its socket and terminal code includes `sys/socket.h`, `netdb.h` and
  `sys/termios.h`, which ESP-IDF ships in its lwip and newlib components
  rather than its toolchain; and six of its pointers to `int32_t`, a `long` on
  that toolchain, go where its own functions take `int` or `unsigned int`,
  which GCC 14 rejects by default. On espidf the forks' builder drops
  `-pthread`, defines `OPENSSL_NO_SOCK` and `OPENSSL_NO_TTY`, and defines
  `ESP_PLATFORM` as ESP-IDF's build system does, by which AWS-LC selects
  `OPENSSL_RAND_GETENTROPY`; AWS-LC declares those six with the callee's type.
  ESP-IDF's `getentropy` fills up to 256 bytes a call from `esp_fill_random`,
  and AWS-LC asks in chunks of at most 256; the built archive's
  `CRYPTO_sysrand` calls `getentropy`. Checked 2026-12-15: `just build`;
  aws-lc-sys 0.48.0 `builder/cc_builder.rs:300-304`; AWS-LC v5.16.0
  `crypto/rand_extra/internal.h:9-23`, `crypto/rand_extra/getentropy.c`,
  `include/openssl/target.h`; the forks, aws-lc-rs de09f685 and aws-lc
  478e5e296; ESP-IDF v5.5.6 `components/newlib/src/getentropy.c`,
  `components/newlib/src/random.c`, `tools/cmake/build.cmake:732-733`;
  `riscv32-esp-elf-nm` of the archive.
- aws-lc-sys builds AWS-LC's CPU jitter entropy source unless
  `AWS_LC_SYS_NO_JITTER_ENTROPY` is set. On the board with it, the first TLS
  handshake on a thread took 4,145 ms, 4,076 ms of it the client's, and the
  task watchdog fired once; without it, 170 ms, as AWS-LC seeds from
  `getentropy` alone, so from the SAR ADC source the firmware keeps on
  (Behavior), and the image is 18,864 B smaller. The 20 handshakes
  after the first, median client and server ms: X25519MLKEM768 on aws-lc-rs
  102 and 64, X25519 on aws-lc-rs 86 and 54, X25519 on ring 77 and 30. The
  stack's high-water mark, client and server on one thread: 32,172, 21,156 and
  15,268 B. Checked 2026-12-15: `just run` of a harness, not committed, on
  ldk-node 514904c with aws-lc-sys built through environment variables in
  place of the forks, which selected `getentropy` by `OPENSSL_SOLARIS`;
  aws-lc-sys 0.48.0 `builder/main.rs` (`should_build_jitter_entropy`).
- LDK sets a peer's `to_self_delay` to `our_to_self_delay` on channels it opens
  and accepts, by default `BREAKDOWN_TIMEOUT` = `6 * 24` blocks, and refuses a
  channel whose peer asks it for more than its `their_to_self_delay`, by
  default and at most `MAX_LOCAL_BREAKDOWN_TIMEOUT` = `2 * 6 * 24 * 7` blocks,
  which "matches the maximum required amount in lnd as of March 2021". The
  ldk-node fork sets `our_to_self_delay` from `Config::our_to_self_delay` (from
  87ef9ed), `None` keeping LDK's default, and leaves `their_to_self_delay` at
  LDK's. Checked 2026-12-18: rust-lightning
  `lightning/src/ln/channel.rs:4364-4368`, `:4587`, `:4906`, `:5343-5345`,
  `lightning/src/ln/channelmanager.rs:3295-3298`,
  `lightning/src/util/config.rs:271`, `:415` (fork 8653ce2e1); ldk-node
  `src/config.rs:420-426`, `:679-681` (fork c3eb0b6).
- bLIP 52, 1. API Information: "`max_client_to_self_delay` is a maximum number
  of blocks that the client is allowed to set its `to_self_delay` parameter";
  5. Channel Opening And Forwarding: the LSP and client "MUST negotiate" that
  "The client-provided `to_self_delay` is less than or equal to the agreed-upon
  `max_client_to_self_delay`". ldk-node's LSPS2 client skips an offer (logged
  at debug, which the firmware compiles out) or a held lease (not logged) whose
  `max_client_to_self_delay` is below the node's `our_to_self_delay`, fails a
  request left with no offer with `LiquidityToSelfDelayTooHigh`, logged at
  error, and refuses a buy of such an offer the same way. The development LSP's
  cap is 1440, as its LSPS2 `get_info` offers give it (reported by the
  maintainer, 2026-12-18). Checked 2026-12-18: bkb, bLIP 52; ldk-node
  `src/liquidity/client/lsps2/state.rs:440`, `:483`, `:531-535`,
  `src/liquidity/client/lsps2/mod.rs:481-500`, `:673-695`, `:826-852` (fork
  c3eb0b6).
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
- Esplora looks a script up by its script hash too. bdk_esplora 0.22.3 asks for
  the history of every script the wallet has revealed; a full scan also walks
  past them on each keychain, in batches of its `parallel_requests` scripts,
  and stops once a batch leaves 20 (`full_scan_stop_gap`) unused ones in a row,
  so up to 19 plus a batch of unrevealed scripts per keychain reach the server:
  20 at the one request at a time the node sets, 23 at ldk-node's default of 4
  (`DEFAULT_ONCHAIN_WALLET_SYNC_CONCURRENCY`). It takes a transaction's
  confirmation from the server's status and checks no Merkle proof. LDK's
  Esplora sync asks by transaction id and outpoint: for each registered
  transaction its Merkle block, checking the proof against the header the
  server sends, and for each registered output its spend. That the server can
  map a script hash back to its address is inferred. Checked 2026-12-15 and
  2026-12-17: bdk_esplora 0.22.3 `src/async_ext.rs:304-384`
  (`fetch_txs_with_keychain_spks`); ldk-node 175cd67 `src/config.rs:146-175`,
  `src/chain/esplora.rs` (`sync_onchain_wallet`); ldk-node c3eb0b6
  `src/config.rs:177`, `src/chain/esplora.rs:245-271`; rust-lightning 8653ce2e1
  `lightning-transaction-sync/src/esplora.rs:301-395`.
- Branch `wallet-0.3` of the rust-lightning fork at 8653ce2e1 is 53 commits
  past v0.3-rc5, a merge of v0.3-rc5 among them, and none of them is on LDK's
  0.3 branch (at 668398e33). Six of its last seven commits carry emlit's
  patches. a4e68e1d4 sizes a new graph. 9c1d0541d and eb6c8d053 box the gossip
  messages and the node announcement. f26b909f0 and ce9b13ac6 count
  lightning-net-tokio's connections and FilesystemStore's writes without 64-bit
  atomics. c541875f2 adds `compact-graph`. 8653ce2e1 broadcasts a splice
  released by a monitor update. The rest are LSPS2, splicing, and in-flight
  limit changes by their subjects. The ldk-node fork at c3eb0b6 is 39 commits
  past its merge base with ldk-node's main, 09dc29489. It carries emlit's
  514904c (the graph's sizing), f8449d5 (VssStore without `AtomicU64`), 12dc983
  (RGS syncs counted in 32 bits), and 87ef9ed (`our_to_self_delay`), and
  534a695, which bounded Electrum calls and went with Electrum's code. It pins
  rust-lightning 8653ce2e1. Its last two commits are 8902f23 and c3eb0b6.
  8902f23 changes how an LSPS2 service serves a buy and the splice depth it
  sets on its clients' channels at start, in code that runs only on a node set
  up as an LSPS2 service, which emlit's is not. c3eb0b6 adds
  `EsploraSyncConfig`'s response limits, raw walk, and concurrency, each
  defaulting to what the node did before. It also patches crates.io's
  bdk_chain, bdk_core, and bdk_esplora to branch `esplora-raw-walk` of
  https://github.com/amackillop/bdk at 1028b3f, and its esplora-client 0.12.3
  and 0.13.0 to branches `bounds-0.12` (1dcd91d) and `bounds-0.13` (6ad2278) of
  https://github.com/amackillop/rust-esplora-client. Cargo applies only the
  patches of the workspace it builds, so emlit's root `Cargo.toml` carries the
  same five. Checked 2026-12-15 and 2026-12-17: `git describe`, `git rev-list`
  and `git log` of both forks against LDK's 0.3 branch and ldk-node's main, and
  GitHub's compare of each patch against the pinned head; `git ls-remote` of
  the bdk and rust-esplora-client forks, whose three branches were at those
  revs; emlit's `Cargo.lock` (the versions); ldk-node c3eb0b6
  `Cargo.toml:247-254`, `src/builder.rs:604-606`,
  `src/liquidity/service/lsps2.rs:228-229` (8902f23's diff); the Cargo Book,
  Overriding Dependencies (`[patch]`).
- On the rc4 forks, with the seed set up on the screen (spec 03), the image is
  12,738,928 B of the 13,631,488 B factory slot. Without the seed setup its
  ELF's loaded sections are 492,820 B larger than with the forks on v0.3-rc3
  (rust-lightning 3ec4cc1, ldk-node 6c0cd1a), 474,948 B of it code; which
  crates grew is not broken down. With the seed from NVS the node starts on
  the VSS store it used before, with the same node id and on-chain balance,
  and its wallet syncs again within two minutes. Checked 2026-12-04:
  `just run` of 13288cd on forks 4298881 and 36a5ed4, one boot; `readelf -S`
  of b144b55 built on each pair of forks.
- ldk-node builds its two Esplora clients without a request: esplora-client
  0.12.3, on reqwest, for the on-chain wallet, fees and broadcasts, and
  0.13.0, on bitreq, for LDK's sync, both with `per_request_timeout_secs`, 10
  s by default. Starting the node updates the fee estimates under a 10 s
  timeout, then syncs the Lightning wallet under 30 s, and returns the first
  error. Each client gives a request one deadline across the host name's
  lookup, the connect, the write and the whole response, with no separate
  connect or read timeout, and a retry starts a new one. Both retry only
  statuses 429, 500 and 503, up to six times, sleeping 256 ms and doubling; a
  transport error or a deadline returns at once, and neither retries a POST.
  In the background one loop runs the on-chain sync every 80 s under a 60 s
  timeout, the Lightning wallet sync every 30 s and the fee update every 10
  minutes, each to its end or its timeout before the next. Checked 2026-12-15:
  ldk-node 175cd67 `src/chain/esplora.rs:53-64`, `src/chain/mod.rs`
  (`initialize_wallets`, `start_tx_based_sync_loop`), `src/lib.rs:470-478`
  (`start_inner`), `src/config.rs:30-53`, `:128`, `:744-753`; esplora-client
  0.13.0 `src/lib.rs:114-127`, `:166-181`, `src/async.rs:145-170`;
  esplora-client 0.12.3 `src/lib.rs:92-104`, `src/async.rs:61-62`, `:625-644`;
  bitreq 0.3.8 `src/request.rs:405-409`, `src/connection.rs:304-307`; reqwest
  0.12.28 `src/async_impl/client.rs` (`ClientBuilder::timeout`).
- On the board, with its state in VSS and its chain from the developer's
  Fulcrum, the node takes 430 ms from ldk-node's "Starting up" to "Startup
  complete", its first fee update 174 ms and its first Lightning wallet sync 29
  ms. Six incremental on-chain syncs, 80 s apart, took 2,186 to 2,701 ms. On an
  image whose threads stayed at priority 5, the first two took 1,717 and 1,607
  ms; that priority 0 costs the difference is inferred from one boot of each.
  Over mutinynet's public Esplora, at priority 5 on the throwaway firmware
  above, one took 3.0 s; the runs differ in server, network path and firmware
  as well as in protocol, so the gap is not the protocol's alone (inferred).
  The image is 12,152,976 B of the 13,631,488 B factory slot. Checked
  2026-11-30: `just run`, one boot.
- On the Electrum forks whose deadline ended each call at ldk-node's timeout
  (electrum-client 7d38b81, ldk-node 734a590)
  the node starts on its VSS store with the stored seed and its wallet syncs
  again, 40,000 sat on-chain, with no Electrum errors; the image is
  12,756,288 B of the 13,631,488 B factory slot. Synced, on mutinynet's
  graph of 269 nodes and 693 channels, free PSRAM fell as low as 24,637,720 B,
  and at the last reading the largest free block was 25,690,112 B. Checked
  2026-12-04: `just run`, one boot.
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
- ldk-node runs a full scan only on an on-chain sync with no
  `latest_onchain_wallet_sync_timestamp` in the node's stored metrics, or with
  `force_wallet_full_scan` set, over Esplora and Electrum alike; a node that
  synced over Electrum has the timestamp, so its first sync over Esplora is
  incremental. The wallet's stored state, its descriptors, network, local
  chain, transaction graph, indexer and address pool, names blocks and
  transactions, not the source that served them; that nothing else ldk-node
  or LDK stores depends on the source is inferred from the store's keys.
  Checked 2026-11-29: ldk-node `src/chain/electrum.rs`
  (`sync_onchain_wallet_inner`), `src/chain/esplora.rs`, `src/io/mod.rs`
  (fork 6c0cd1a); ldk-node 175cd67
  `src/chain/esplora.rs:151-154`, checked 2026-12-15.
- Both Esplora clients are async on tokio's sockets and run as tasks on the
  node's runtime, not on its blocking threads, and ldk-node awaits each fee
  update, sync and broadcast under `tokio::time::timeout`, which drops the
  request's future, and with it its connection, at the timeout. tokio's
  `lookup_host` and hyper-util's `GaiResolver` resolve a host name with
  `spawn_blocking`, which a dropped request leaves to finish, and dropping a
  runtime "will block indefinitely for spawned blocking tasks". ldk-node's
  `Runtime::block_on` enters `block_in_place`, which hands the worker it is
  called on to a thread from the same blocking pool. VssStore's requests run
  on a runtime of its own (`StoreRuntime`). Checked 2026-12-15: ldk-node
  175cd67 `src/chain/esplora.rs`, `src/chain/mod.rs`,
  `src/runtime.rs:169-179`, `:316-324`; bitreq 0.3.8 `src/connection.rs:331`;
  hyper-util 0.1.22 `src/client/legacy/connect/dns.rs:122`; tokio 1.54.1
  `src/net/addr.rs:182`, `src/runtime/runtime.rs:466`.
- lwIP's lookup waits on a semaphore with no timeout of its own until the
  resolver calls back. The resolver sends to a server 4 times
  (`DNS_MAX_RETRIES`), 1, 1 and 2 s apart on its 1 s timer, and 3 s after
  the last moves to the next server it has an address for, or calls back
  with an error. ESP-IDF keeps at most `CONFIG_LWIP_DNS_MAX_SERVERS`
  servers, 3 by default, which emlit's sdkconfig leaves. std's
  `getaddrinfo` asks for any family, which lwIP takes as IPv4 then IPv6,
  and an error answer to the IPv4 query starts the IPv6 one afresh; IPv6
  is on by default and emlit's sdkconfig leaves it. Checked 2026-12-22:
  ESP-IDF v5.5.6 `components/lwip/lwip/src/api/api_lib.c:1374`,
  `components/lwip/lwip/src/api/tcpip.c:461`,
  `components/lwip/port/freertos/sys_arch.c:163-165`,
  `components/lwip/lwip/src/api/netdb.c:482-483`, `:495`,
  `components/lwip/lwip/src/core/dns.c:1164-1169`, `:1182-1210`,
  `:1481-1494`, `components/lwip/lwip/src/include/lwip/opt.h:1171`,
  `components/lwip/lwip/src/include/lwip/dns.h:54`,
  `components/lwip/port/include/lwipopts.h:493`, `components/lwip/Kconfig`
  (`LWIP_DNS_MAX_SERVERS`, `LWIP_IPV6`).
- ldk-node's synchronous `event_handled` runs the queue's async one under
  `Runtime::block_on`, which is `block_in_place`, and logs its failure.
  `block_in_place` hands the worker's core to a new blocking thread, and
  the blocking pool holds at most `max_blocking_threads` plus the workers,
  21 for emlit, queuing work past that first in, first out. Tender's
  `Wallet::stop` runs ldk-node's stop with `spawn_blocking`. A dropped
  `tokio::net::lookup_host` drops its `JoinHandle`, which leaves its
  closure queued or running. Checked 2026-12-22: ldk-node 1567da0
  `src/lib.rs:1188-1197`, `src/runtime.rs:169-180`; tokio 1.54.1
  `src/runtime/scheduler/multi_thread/worker.rs:474-506`,
  `src/runtime/builder.rs:2195`, `src/runtime/blocking/pool.rs:119`,
  `:471-474`, `:624`, `:657`, `src/net/addr.rs:182`; Tender 7fdd484
  `crates/node/src/lib.rs:766-768`.
- Tender's `Wallet::invoice`, which `follow_invoice` calls, looks a payment up
  with `spawn_blocking`, holding the node and not the wallet. The lookup takes
  ldk-node's claim lock, reads the store and removes a stale index entry;
  `VssStore` runs each read and each awaited removal on a runtime of its own,
  so the lookup polls no timer of the node's. One claim lock serves all payment
  hashes, and ldk-node's `PaymentClaimed` handler holds it and the event
  queue's `operation_lock`, which `event_handled` takes too, while it writes to
  the store. `follow_invoice` reads one at a time, and a retry follows a read
  that has returned, so an aborted follower leaves one lookup at most. The pool
  starts a thread only when none is idle and ends one idle for 10 s; one the OS
  refuses panics unless the error is `WouldBlock`, and ESP-IDF's
  `pthread_create` answers `ENOMEM`. A thread takes its 384 KiB stack from
  PSRAM, 9,216 KiB for the 23 blocking threads and the worker (384 KiB each),
  and from
  internal RAM a 340 B task control block and two small pthread records.
  `shutdown_timeout` waits once for all of them, not for each. On the host,
  with one worker, the two locks held across a store write, and the event loop
  waiting for one in `block_in_place`, the handler went on in 10 runs of 10
  with 3 lookups in a pool of 4 and with 16 and 19 in
  a pool of 20, and in none with 4 in 4 or 20 in 20. tokio guarantees "that the
  destructor of the spawned task has finished before task completion is
  observed". On the host, `Arc::try_unwrap` succeeded 200 times in 200 after an
  aborted task was awaited, whether it slept, waited, ran or had finished, and
  never without the await unless the task had finished. Checked 2026-12-23:
  Tender 2ffcbb1 `crates/node/src/lib.rs:826-832`,
  `crates/node/src/invoices.rs` (`Wallet::invoice`, `state_of`),
  `crates/node/src/wait.rs:821-852`; ldk-node 5bad9b7
  `src/payment/inbound_hash_index.rs` (`lookup_with_pending_check`,
  `remove_locked`), `src/io/vss_store.rs` (`KVStore::read`, `remove`),
  `src/event.rs:878`, `:910-926`, `:980-981`, `:2358`, `:2499-2541`; tokio
  1.54.1 `src/runtime/task/join.rs:25-27`, `src/runtime/blocking/pool.rs:231`,
  `:314-339`, `:463-505`, `:752-754`, run with one worker; ESP-IDF v5.5.6
  `components/pthread/pthread.c:396-404`,
  `components/freertos/esp_additions/idf_additions.c:31-50`; the TCB's size
  from the image's debug info.
- LDK's background processor awaits the event handler before it next calls
  `PeerManager::process_events`, and makes `PaymentClaimed` once the monitor
  update that stores the preimage is complete. lwIP's DNS table has four
  entries, and a lookup that finds none free fails with `ERR_MEM`. Checked
  2026-12-23: rust-lightning b050555cf
  `lightning-background-processor/src/lib.rs:1034`, `:1051`,
  `lightning/src/ln/channelmanager.rs` (`MonitorUpdateCompletionAction`);
  ESP-IDF v5.5.6 `components/lwip/lwip/src/core/dns.c:1525-1614`,
  `components/lwip/lwip/src/include/lwip/opt.h:1148`.
- Shutting a tokio runtime down drops a task spawned on it at its next
  yield, and leaves a `spawn_blocking` function running until it returns;
  `shutdown_timeout` stops waiting for those at its timeout. It shuts the
  time driver down first, firing every timer, and a timer polled after
  that panics. ldk-node creates an invoice under `block_on`, and asks the
  LSP under `tokio::time::timeout`. The firmware aborts on a panic.
  Checked 2026-12-22: tokio 1.54.1 `src/runtime/runtime.rs:35-50`,
  `:457-461`, `src/runtime/time/mod.rs:189-208`,
  `src/runtime/time/entry.rs:530-538`; ldk-node 1567da0
  `src/payment/bolt11.rs:125`, `src/liquidity/mod.rs:53`, `:576`;
  `justfile:9`.
- Tender's event loop takes its stop only between events, so an event being
  recorded or marked handled runs to its end, and an error there ends the loop
  as `End::Failed` in a `OnceLock`. Each pass first expires overdue invoices,
  and an error there ends the loop the same way. `Wallet::stop` reads that end
  once the loop has ended and the node's stop has returned:
  `StopError::Events` carries the loop's error if the node stopped, and
  `StopError::Node` and `StopError::Shutdown` carry it as `unhandled` and
  print it with its causes in their `Display`. ldk-node pops an event only
  after the queue without it is persisted, so an event not marked handled
  replays on the next start, as Tender's comment says. Checked 2026-12-23:
  Tender 2ffcbb1 `crates/node/src/wait.rs:451-459`, `:472-480`, `:806-821`,
  `:850-852`, `:858-870`, `crates/node/src/lib.rs:173-220`, `:879-910`;
  checked 2026-12-22: ldk-node 1567da0 `src/event.rs:965-968`, `:974-992`,
  `:1010-1018`.
- std's `Condvar` timed waits on ESP-IDF measure their deadline on
  `CLOCK_REALTIME`, as `pthread_condattr_setclock` is unsupported there,
  and ESP-IDF's `pthread_cond_timedwait` turns the deadline into ticks
  against `gettimeofday`. tokio's `shutdown_timeout` parks in such waits
  against its own `Instant`. Checked 2026-12-22: std of nightly 2026-10-19
  `library/std/src/sys/pal/unix/sync/condvar.rs:195-206`; ESP-IDF v5.5.6
  `components/pthread/pthread_cond_var.c:116-142`; tokio 1.54.1
  `src/runtime/context/blocking.rs:87-101`, `src/runtime/park.rs:231`.
- Tender configures ldk-node's `EsploraSyncConfig` in `tender-node`
  (`crates/node/src/lib.rs:211-238`) with floors enforced in
  `crates/node/src/settings.rs:229-381`, and the firmware supplies its limits
  in `platforms/esp32p4/src/node.rs` (`esplora_limits`): the on-chain
  wallet's sync on `EsploraTxSource::Raw` at one request at a time, and
  `EsploraResponseLimits` of 4,194,304 B for a raw body
  (`max_raw_response_size`), 1,048,576 B for any other
  (`max_response_size`), no redirect (`max_redirects` 0), 512 B of an error's
  body (`max_error_message_len`), 1,048,576 B of prevouts for one transaction
  (`max_history_prevout_bytes`) and 4,194,304 B for one page
  (`max_history_page_prevout_bytes`); the timeouts, the retries and the stop
  gap stay ldk-node's defaults. ldk-node hands the first four limits to both
  clients' builders and the prevout limits to the on-chain wallet's alone,
  clamps the concurrency to 1 to 64, and takes each on-chain sync through
  `sync_with_source` or `full_scan_with_source`. A sync whose
  `ScanResponse::prevouts_dropped` is not empty logs, at warn, their count and
  their txids, then applies the update; a transaction the wallet cannot compute
  the fee of is recorded with a fee of 0. Checked 2026-12-17: ldk-node c3eb0b6
  `src/config.rs:177-188`, `:807-822`, `:826-846`, `:853-891`,
  `src/chain/esplora.rs:61-68`, `:74-87`, `:163-177`, `:245-271`, `:584-631`,
  `src/wallet/mod.rs:3812` (`onchain_payment_fields_locked`).
- Tender `8b1a9deb1d7c456269b947f82514108a4e34e230` (on `ldk-node`
  `1567da0e12a70739d7e6be0207fe72d195bd58d9`) configures the node in
  `crates/node/src/lib.rs:178-207` with `trusted_peers_0conf`,
  `inbound_splice_min_depth: Some(0)`, `outbound_splice_min_depth: Some(1)`,
  `contribute_only_to_own_splices: Some(true)`, `trusted_peers_no_reserve`,
  `enable_zero_fee_commitments: true`, `listening_addresses: None`, and
  `ToSelfDelay::default()` (1,440 blocks, `tender-core/src/to_self_delay.rs`).
  `submitpackage` is checked on start when zero-fee commitments are enabled
  (`ldk-node 1567da0` `src/lib.rs:367-369`, `src/chain/mod.rs:355-362`,
  `src/chain/esplora.rs:104-126`). `trusted_peers_no_reserve` warns that a
  force-close may not confirm if the peer refuses to bump it (`ldk-node
  1567da0` `src/config.rs:558-568`). Tender 1efadb0 leaves that list empty
  and sets `per_channel_reserve_sats` to 0 (`crates/node/src/lib.rs:257-263`,
  checked 2026-12-23). `Mnemonic::vss_store_id` derives the
  64-character lowercase hex store id from `m/877'` (`mnemonic.rs:373-391`),
  and `ensure_fresh_store` refuses stores with LDK keys and no `tender`
  namespace (`kv.rs:1134-1143, 1174-1177, 1227-1274`) after
  `VssStoreBuilder::build_with_sigs_auth` checks `vss_schema_version`
  (`ldk-node 1567da0` `src/io/vss_store.rs:136-152, 957-977, 989-1010`,
  returning `VssStoreBuildError::StoreSetupFailed`, `"Store setup failed"`).
  `Wallet::balance()` lists `tender / splice_ins` from VSS on every call
  (`balance.rs:330-377`), `Wallet::status()` is local with 0 VSS requests
  (`status.rs:84-98`), `Wallet::events_ended()` reports loop shutdown
  (`wait.rs:470-479, 824-826`), and `Wallet::drop` only spawns shutdown while
  `Wallet::stop` awaits it (`lib.rs:761-794`). The fee-limit defaults come
  from each type: `MaxLiquidityFee::default()`
  (`tender-core/src/fee_limit.rs:25-33`, 2% proportional, `total: None`),
  `MaxOnchainFeeRate::default()` (`tender-core/src/fee_rate.rs:151-158`, 25
  sat/vB), `MaxSpliceInFeeShare::default()`
  (`tender-core/src/splice_in.rs:92, 110-114`, 30%), and `None` for
  `max_routing_fee` (`MaxRoutingFee::resolve`,
  `tender-core/src/fee_limit.rs:50-59`, 1% + 50 sat).
  `Wallet::status()` and `Wallet::new_address()` both hop through
  `spawn_blocking` on the runtime's blocking pool (`lib.rs:706-712`).
  Checked 2026-12-21: Tender `8b1a9de`, `ldk-node 1567da0`.
- From Tender 7fdd484 to 8fa8f40, of the code the firmware links,
  `Wallet::start_with_store` takes a required `fail_stop` handler,
  `WalletEvent` gains `SpliceInHeld`, which reports coins that began a hold
  over the fee-rate limit or the splice-in fee share, and `pay.rs`,
  `follow.rs` and `splice_in.rs` change. ldk-node moves from 1567da0 to
  c7cb3aa, which adds the fail-stop and guards on its payment store's
  writes; its rust-lightning rev, 9eddac4, and its `[patch.crates-io]`
  entries are unchanged, so the root's stand. `Settings`, `balance`,
  `status`, `new_address`, `stop`'s signature and `events_ended` are
  unchanged. Checked 2026-12-23: `git diff 7fdd484 8fa8f40` in Tender;
  `git log 1567da0..c7cb3aa` and `Cargo.toml` at both revs in ldk-node.
- From Tender 8fa8f40 to 45444c5, of the public API the firmware uses, a
  `BalanceReport` carries each wallet's own sync time in `synced`, whose
  `synced_at()` gives the older, `FailStop` names a `record` in place of a
  payment's ID, and a refusal's text names at most four payment sizes.
  ldk-node moves from c7cb3aa to 45974b5, whose five commits record an owner
  for each lock the on-chain wallet takes for LDK and fail-stop on those
  writes; its `Cargo.toml`, and so its rust-lightning rev, 9eddac4, is
  unchanged, and the root's `[patch.crates-io]` entries stand. A store
  without the record reads as one with no owners. Checked 2026-12-23:
  `git diff 8fa8f40 45444c5` in Tender; `git log c7cb3aa..45974b5`,
  `Cargo.toml` at both revs and `src/wallet/input_owners.rs:767-783` in
  ldk-node.
- ldk-node's fail-stop: "A write whose outcome the node cannot know may have
  committed or not. The node does not guess: the first such write sets one
  session-wide cause, every later payment-path call and wallet lock change is
  refused, and the node stops itself. Only a new build, which reads the store
  afresh, recovers." `FailStop` carries the operation, the record it acted on
  (a payment by its ID, the wallet's input owners, or the on-chain wallet), and
  the cause. Its `Display` names the first two, and its `source` names the
  third. The wallet's writes that raise it are the owners' writes, the writes
  of locks that a change of owner or a signed splice round moves, and the
  writes of pending changes before owners retire, each only when there is
  something to write. For a node that opens no channel, they run as a splice
  reserves, signs, locks, fails, or is refused, as LDK discards a funding, as a
  channel closes, in the start's sweep, and in a background task woken after
  each persisted on-chain sync. A stop aborts that task once 5 s pass in which
  no background task ends. LDK's background processor awaits ldk-node's event
  handler, and so its lock writes, inside one task, which the stop aborts 30 s
  after telling it to end. The VSS store retries a write for up to 180 s of
  delay. Of the payment writes that Tender's calls reach, every one that raises
  it is an outbound payment's (inferred from its callers).
  `Node::remove_payment`, which arms it for an inbound payment too, has no
  caller in Tender. Tender's `start_with_store`: the handler "runs in the
  thread whose write failed, before that thread logs, possibly holding a
  payment lock or the lock on the wallet's lock records, or in a `Drop` impl,
  so it must return or exit the process without blocking and must not call into
  the wallet". Tender's `stop`: "Once the node has fail-stopped it answers
  [`StopError::Node`] with `NotRunning` without waiting: the node's own stop
  runs on, detached, and nothing reports when it ends". Its code first awaits
  the event loop's end, which finishes the event it is on, then calls
  ldk-node's `stop`, which answers `NotRunning` once the cause is set. ldk-node
  runs that stop on a thread of its own, which waits on LDK's background
  processor task under `block_on` and panics if the task's join fails, as a
  cancelled task's join does at a runtime shutdown. ldk-node's builder: "a
  write a remote store accepted before the process exited can still commit, so
  the server must fence the old session". Its VSS store writes with `version`
  -1 and no global version, which asks VSS for no version check (inferred: the
  server was not read). Checked 2026-12-23: ldk-node 45974b5
  `src/fail_stop.rs:8-13`, `:26-92`, `:115-150`, `src/lib.rs:438-439`,
  `:812-816`, `:911-939`, `:1069-1083`, `:2742-2756`, `:3272-3298`,
  `:3656-3700`, `src/runtime.rs:163-173`, `:207-279`, `src/config.rs:205-209`,
  `src/builder.rs:377-389`, `src/event.rs:3351`, `:3496`, `:3675`, `:3950`,
  `:4196`, `src/io/vss_store.rs:584-605`, `:809-813`,
  `src/wallet/owned_locks.rs:233-327`, `:430-456`, `:653-710`,
  `src/wallet/persist.rs:79-85`; rust-lightning 9eddac4
  `lightning-background-processor/src/lib.rs:975-1011`, `:1033-1038`,
  `lightning/src/ln/channelmanager.rs:3647-3713`, `:16613-16621`; Tender
  2ffcbb1 `crates/node/src/lib.rs:728-734`, `:879-910`,
  `crates/node/src/wait.rs:451-459`, `:811-813`; tokio 1.54.1
  `src/runtime/runtime.rs:457-460`, `src/runtime/task/harness.rs:240-250`,
  `:502-517`.
- Cancelling in-flight wallet calls on fail-stop: `Wallet::status`,
  `Wallet::new_address`, and `Wallet::lock_report` delegate to
  `Wallet::blocking`, which clones `Arc<Node>`, not `Arc<Wallet>`, and awaits
  `spawn_blocking`. So dropping the outer future detaches the blocking task
  without blocking `Arc::try_unwrap(wallet)`. Dropping
  `Wallet::start_with_store` detaches `build_and_start`. `Node::drop` returns
  at once when `fail_stop.is_set()`, and `Wallet::drop` runs `shut_down()` on
  the forgotten runtime. `Node::stop` returns `NotRunning` immediately once
  fail-stopped. `tokio::sync::Notify::notified` snapshots
  `notify_waiters_calls` with `Acquire`. `notify_waiters` increments it with
  `AcqRel`/`Release` under the waiter lock and unparks via `SeqCst`. `Notified`
  is fused, so building `notified()` before checking `OnceLock::get` loses no
  wakeup. In release builds, `Runtime::block_on` auto-boxes futures only above
  `BOX_FUTURE_THRESHOLD` = 16,384 B, eight times the firmware's 2,048 B frame
  limit, so `start_with_store` is boxed explicitly. Checked 2026-12-25: Tender
  f8eb4b5 `crates/node/src/lib.rs:754-849`, `:929-934`, `status.rs:84-98`,
  `address.rs:35-46`, `locks.rs:106-115`; ldk-node 0624eff
  `src/lib.rs:1071-1076`, `:3639-3658`; tokio 1.54.1
  `src/sync/notify.rs:377-378`, `:466-468`, `:562-572`, `:740-830`,
  `:1116-1156`, `:1319-1325`, `src/runtime/park.rs:252-283`,
  `src/runtime/mod.rs:635-657`.
- ldk-node reads the record of who holds each locked coin, and then the mark
  that it was written, as it builds. A key that is missing is an answer, and so
  is a value the store cannot decrypt or decode, which `VssStore` answers with
  `InvalidData`. Any other error fails the build with `BuildError::ReadFailed`,
  "Failed to read from store.", which has no source, after a log line with the
  key and the store's error. A record that is missing beside its mark, or that
  the store or ldk-node cannot decode, is rebuilt with an owner of its own,
  `Unattributed`, for each coin the wallet has locked. Such an owner retires
  only once a transaction spending its coin is 6 blocks deep. A record that is
  missing without its mark reads as one with no owners. The start's sweep then
  writes the record if it changed, and writes record and mark if the store did
  not hold both, so on any store it does so once, the first time. The write of
  the mark raises the fail-stop as the owners' writes do.
  `Node::input_owners_report` gives why this build rebuilt the record, if it
  did, and the coins whose only owner is `Unattributed`, in every session.
  Tender's `Wallet::lock_report` keeps those of them still unspent, with their
  values, and its `uncounted` is true while there is one. "A force-close can
  still spend one for its fees." An owner of an unknown kind still fails the
  whole record. `Unattributed` is unknown to ldk-node 5bad9b7, which on a
  record that does not decode logs so, keeps every lock, and refuses each
  change of owner without writing. No test here damages a record. ldk-node's
  own tests do. Checked 2026-12-24: ldk-node 0624eff
  `src/builder.rs:2262-2268`, `:300`, `src/wallet/input_owners.rs:91-97`,
  `:181-191`, `:489-500`, `:816-830`, `:885-946`,
  `src/wallet/owned_locks.rs:246-257`, `:637-683`,
  `src/io/vss_store.rs:575-583`, `src/lib.rs:1115-1120`; ldk-node 5bad9b7
  `src/builder.rs:2259-2262`, `src/wallet/owned_locks.rs:270-282`, `:653-668`;
  Tender f8eb4b5 `crates/node/src/locks.rs`,
  `crates/node/src/balance.rs:463-504`, `specs/03-balance.md:696-698`.
- LDK's monitor closes a channel when a received HTLC whose preimage it has
  expires within `CLTV_CLAIM_BUFFER` = 36 blocks, or a sent one is
  `LATENCY_GRACE_PERIOD_BLOCKS` = 3 blocks past its expiry. For a zero-fee
  commitment, which LDK builds with a shared anchor output, it does not
  broadcast the commitment. It yields `BumpTransactionEvent::ChannelClose`,
  again about every 30 s, and `BumpTransactionEventHandler` broadcasts the
  commitment with the child that pays for it. ldk-node returns before that
  handler only for a peer in `trusted_peers_no_reserve`, which Tender leaves
  empty. The handler selects from confirmed, unspent coins, locked ones
  included, at the package's target rate, for a child of at most
  `TRUC_CHILD_MAX_WEIGHT`, 1,000 vB. If it finds too few, it broadcasts nothing
  for a zero-fee commitment. A forced bump takes the estimate if it is higher
  than the last target, and otherwise adds 25%, held to 5 times the estimate
  but never below the last target. The fee can exceed the target when the child
  has no change. ldk-node holds each estimate to 2,000 sat/vB. The monitor
  compares a payment's expiry with its own best block, and closes nothing once
  a spend of the funding has confirmed. ldk-node syncs and reconnects to peers
  in separate tasks, so either can come first (inferred). A coin that the
  wallet sees spent is no longer offered, even to replace its spender
  (inferred). LDK releases the node's output of its own commitment after the
  longer of `ANTI_REORG_DELAY`, 6 blocks, and the output's delay. LDK sends a
  connected peer an `error` as it closes, and again when the peer reestablishes
  a channel that LDK no longer has, and BOLT 1 says of its receiver: "MUST fail
  the channel referred to by `channel_id`". BOLT 5, Failing a Channel, has a
  node that cannot close otherwise and whose state is current: "MUST broadcast
  the *last commitment transaction*, for which it has a signature", which this
  node does once it has the coins. BOLT 5, HTLC Output Handling: Local
  Commitment, Local Offers: "Each HTLC output can only be spent by either the
  *local offerer*, by using the HTLC-timeout transaction after it's timed out,
  or the *remote recipient*, if it has the payment preimage."
  `handle_htlc_resolution` pays for a claim on the node's own zero-fee
  commitment from the same coins, and broadcasts nothing if it finds too few.
  An LDK peer without the channel answers `channel_reestablish` with one whose
  commitment numbers are 0, and with an `error`. LDK closes on an `error` and
  publishes its commitment unless it has seen a spend of the funding confirm.
  No force-close was tried on the board. Tender's end-to-end tests run the
  wallet's own force-close on regtest, once with coins at the close and once
  with none until a deposit confirms. Checked 2026-12-23: rust-lightning
  b050555cf `lightning/src/chain/channelmonitor.rs:319-339`, `:4445-4460`,
  `:4849-4875`, `:6481-6535`, `lightning/src/chain/onchaintx.rs:655-735`,
  `:930-960`, `lightning/src/chain/package.rs:1626-1638`,
  `lightning/src/ln/chan_utils.rs:1953-1961`,
  `lightning/src/ln/channel.rs:11160-11169`,
  `lightning/src/ln/channelmanager.rs:1165-1196`, `:5056-5123`, `:14241-14271`,
  `:14738-14770`, `:18034-18144`, `:20391`,
  `lightning/src/events/bump_transaction/mod.rs:384-417`, `:515-545`,
  `:552-705`, `lightning/src/ln/chan_utils.rs:103`,
  `lightning/src/chain/package.rs:1592-1621`,
  `lightning/src/chain/channelmonitor.rs:530-549`,
  `lightning-background-processor/src/lib.rs:169`, `:1378-1381`; ldk-node
  5bad9b7 `src/event.rs:3736-3757`, `src/wallet/mod.rs:3499-3511`,
  `src/fee_estimator.rs:17-22`, `src/lib.rs:482-501`, `:649-680`; Tender
  1efadb0 `crates/node/src/lib.rs:257-263`,
  `crates/cli/tests/e2e.rs:1235-1302`; bkb, BOLT 1 and BOLT 5.
- ldk-node c7cb3aa, the last rev emlit pinned without the record of who holds
  each locked coin, has no code that names it. Its start keeps the locks of the
  inputs of each splice candidate LDK lists and of its outbound channels'
  recorded fundings, and unlocks the others, unless an unconfirmed outbound
  funding has no record. A sync unlocks a coin with a confirmed spend at one
  confirmation, and a `DiscardFunding` event unlocks the coins it names. From
  45974b5, the start's sweep drops from each reservation the inputs LDK no
  longer lists, adds a round for each candidate with a transaction, retires
  owners, then locks what the owners left list and unlocks what no owner,
  candidate, or recorded funding holds. A signed round retires once it, or
  another spend of one of its inputs, is 6 blocks deep, or once LDK's channel
  or monitor shows it cannot confirm: "A missing monitor keeps the round." A
  record that was never written reads as no owners. LDK archives a closed
  channel's monitor 4,032 blocks after its balances are resolved. emlit's
  version is 0.0.1 both at 89a64c2, which pins c7cb3aa, and at e4e99ad, which
  pins 45974b5. Tender's wallet "opens none" (Tender spec 03, Failure Modes).
  What a node does that goes from one to the other and back is inferred from
  this code, not run. Checked 2026-12-23: ldk-node c7cb3aa
  `src/lib.rs:438-464`, `src/wallet/mod.rs:850-855`, `:953-976`, `:994-1014`,
  `:2687-2694`, `src/event.rs:3595-3626`, and `git grep input_owners` there,
  empty; ldk-node 5bad9b7 `src/wallet/input_owners.rs:9-37`, `:232-247`,
  `:373-424`, `:441-533`, `:627-655`, `:777-780`,
  `src/wallet/owned_locks.rs:654-709`; rust-lightning b050555cf
  `lightning/src/chain/channelmonitor.rs:355`,
  `lightning-background-processor/src/lib.rs:1191`; Tender 2ffcbb1
  `specs/03-balance.md:584`.
- From Tender 45444c5 to 2ffcbb1, of the public API the firmware uses, only
  `StopError` changes: `Events` is new, and `Node` and `Shutdown` have fields.
  ldk-node moves from 45974b5 to 5bad9b7, which changes only its `Cargo.toml`
  and a saved test case, and rust-lightning from 9eddac4 to b050555cf, so the
  root's `[patch.crates-io]` entries move with it. Outside tests, those
  rust-lightning commits change the output sweeper and add a method to
  `OutputSpender`. The sweeper's stored state is the same:
  `TrackedSpendableOutput` and `OutputSpendStatus` are unchanged, and the one
  field `SweeperState` gains is a `static_value`, which is not written. So a
  store either rev wrote loads in the other (inferred). While a new batch of a
  closed channel's outputs cannot pay its fee, or an output left from a partly
  confirmed sweep is not worth its own, the sweeper rewrites its state on
  every run, each 30 s; a failed write is logged and the state written again
  on a later run. Checked 2026-12-23: `git diff 45444c5 2ffcbb1 -- crates` in
  Tender; `git diff 45974b5 5bad9b7` in ldk-node; `git diff 9eddac4 b050555cf`
  in rust-lightning, and there `lightning/src/util/sweep.rs:105-110`,
  `:317-334`, `:519-590`, `:696-738`, `:1029-1041`,
  `lightning-background-processor/src/lib.rs:174`, `:1294-1299`; Tender
  2ffcbb1 `specs/03-balance.md:587`.
- From Tender 2ffcbb1 to 1efadb0, ldk-node and rust-lightning stay at 5bad9b7
  and b050555cf. Of the public API the firmware uses, `PendingPart` gains
  `Closing` and a type for the channel's ID, `ReceiveError` gains
  `SpliceStarting` and `SpliceUnlocked`, and `SpliceInError` gains `Clock`.
  Tender records an open invoice as version 2 if it bought capacity for it,
  else as version 1. 2ffcbb1 records both as version 1, and passes over a
  version 2 record with a warning; 1efadb0 reads every version 1 record as one
  that bought nothing. Before it starts a splice-in, 1efadb0 reads the open
  invoices until it finds a bought, unexpired one, and does so again once no
  buy is under way. A read that fails there ends its event loop, as a failed
  read of the splice-in records does at both revs. A receive waits at most 10 s
  for a splice-in to start, before it hands the buy to a task of its own.
  Checked 2026-12-23: `git diff 2ffcbb1 1efadb0` in Tender; there at 2ffcbb1
  `crates/node/src/kv.rs:914-935`, `crates/node/src/invoices.rs:319-332`,
  `crates/node/src/wait.rs:802`, `:846`; at 1efadb0
  `crates/node/src/kv.rs:943-974`, `crates/node/src/invoices.rs:149-172`,
  `crates/node/src/splice_in.rs:127-129`, `:423-446`, `:575-642`,
  `crates/node/src/receive.rs:300-331`, `:368-409`,
  `specs/03-balance.md:682`.
- From Tender 1efadb0 to f8eb4b5, ldk-node moves from 5bad9b7 to 0624eff, whose
  `Cargo.toml` is the same, so rust-lightning stays at b050555cf and the root's
  `[patch.crates-io]` entries stand. Of the public API the firmware uses,
  `Settings` gains `stuck_send_after`, which only changes what a balance shows.
  `PendingPart` gains `Outgoing` and a type for its payment hash,
  `Wallet::lock_report` is new, and `follow_invoice` ends on the wallet's
  `InvoiceExpired` event (spec 01, Evidence). Tender's own records are the
  same. In ldk-node's store, the mark `input_owners/input_owners_written` and
  the owner kind `Unattributed` are new (above), and a splice-out's watch
  record gains an odd field, which a wallet that makes no splice-out does not
  write. LDK asks for lazy removals 101 at a time, as every 100th update writes
  a full monitor. `VssStore` now sends them one at a time through a client, and
  so a connection, of their own. Before, all went out at once on the connection
  that the writes use. A removal is tried three times, about 0.5 and 1.5 s
  apart, and then given up with an error in the log. Its key then stays in the
  store, as do the keys of removals still waiting when the node stops. LDK
  passes over such an update when it loads the monitor, because the monitor
  already contains it. For the first `PaymentClaimable` of a payment, ldk-node
  looks its two possible IDs up together, and an insert under LDK's ID no
  longer reads the store first. Checked 2026-12-24: `git diff 1efadb0 f8eb4b5`
  in Tender; `git diff 5bad9b7 0624eff` in ldk-node, and there at 0624eff
  `src/io/vss_store.rs:266-309`, `:831-838`, `src/event.rs:1137-1157`,
  `:1490-1531`, `src/splice_watch.rs:178`, and the messages of 0624eff and
  bf49087; rust-lightning b050555cf `lightning/src/util/persist.rs:1479-1493`,
  `:1802-1838`, `:1917-1932`.
- From Tender f8eb4b5 to d859ff4, ldk-node moves from 0624eff to a68c67c,
  whose `Cargo.toml` is the same, so rust-lightning stays at b050555cf and the
  root's `[patch.crates-io]` entries stand. Of the public API the firmware
  uses, `Settings` gains `max_activity_entries`, which the firmware leaves at
  Tender's default of 10,000, and `WalletEvent` gains five variants for
  on-chain sends (spec 01, Evidence). The tender store's `SCHEMA_VERSION` goes
  from 1 to 5: "A build on an older schema (`1`, `2`, `3` or `4`) opens a
  store a newer build has started on" is refused at start, "there is no way
  back to the older build" (Tender spec 04, Failure Modes), and the upgrade
  from 4 to 5 "changes no existing record and writes only `schema_version`".
  The wallet now keeps an activity feed in the store: it writes it before
  acknowledging an event, reconciles it after syncs, and indexes it in a
  background task as it starts (Tender spec 03, The activity feed). Its cost
  in heap and store calls on the board is not measured. The start's result
  grew enough to put `until_fail_stop`'s frame around it at 2,128 B, so the
  firmware boxes the wallet and the error inside the boxed future, and the
  largest such frame is 1,968 B. Checked 2026-12-27: `git diff f8eb4b5
  d859ff4` in Tender; `git diff 0624eff a68c67c -- Cargo.toml` in ldk-node;
  `just frames`.
- Lazy removals one at a time on the board do not cure the stall of a payment
  that crosses a 100th update, which is the LSP's. With ldk-node 0624eff on
  the board, the payment that crossed update 300 waited 30.2 s for the LSP's
  `revoke_and_ack`, and then settled. The board had no store call running in
  the 4.5 s its log kept before the message came. The LSP runs ldk-node
  8902f23 on SQLite, whose `remove` ignores `lazy` and returns only once the
  removal is made, and LDK waits for each of the 101 in turn before the write
  counts as done. The LSP's machine had a busy disk. Checked 2026-12-24: the
  LSP's log, 20:05:31.6 to 20:06:01.8 UTC; the board's console, on mutinynet,
  one run of a throwaway build, not committed; ldk-node 8902f23
  `src/io/sqlite_store/mod.rs:158-186`; rust-lightning b050555cf
  `lightning/src/util/persist.rs:1822-1842`, `:1917-1932`.
- From Tender 8b1a9de to 7fdd484, of the code the firmware links, tender-node
  changes `pay.rs` (sending and parsing a payment, with a
  `PayError::SentToAnother` variant), re-exports `Payable` and `RetrySet` and
  gains its `compact-graph` feature, and tender-core changes `scan.rs` and turns
  on `lightning-invoice`'s `std`, its bitcoin-payment-instructions moving from
  b8a0dc1 to 50562a8, nine BIP 321 URI parsing commits. `Settings`,
  `Wallet::start_with_store`, `balance`, `status`, `new_address`, `stop` and
  `events_ended`, and the `pay::Reason` that `wait.rs` reads, are unchanged, and
  ldk-node stays at 1567da0. Checked 2026-12-22: `git diff 8b1a9de 7fdd484` in
  Tender and `git log b8a0dc1..50562a8` in the bitcoin-payment-instructions
  fork.
- On the board, with the node started through Tender `8b1a9de` on signet,
  `Startup complete.` came 13.7 to 17.3 s after reset over four boots, 3.6 to
  6.5 s after the clock was set, and ldk-node's "Starting up" to "Startup
  complete" took 310 to 340 ms. On the first boot the store held no on-chain
  sync time, so the sync its interval runs at start was a full scan. That boot's
  first status line, 0.3 s after `Startup complete.`, read `onchain synced at
  None`, and its second, 120 s later, read a sync time 87 s after the clock was
  set, about 80 s after `Startup complete.`: one 80 s interval after start, so
  it may be the incremental sync that overwrote the full scan's time. When the
  full scan finished is not known, as ldk-node logs a sync's duration at debug,
  below the firmware's `log` static maximum. A later boot's first status line
  already shows the sync time the store kept from the boot before. The first
  boot ran 8.7 h (uptime 31,296,700 ms, 259 status lines) with no reset, panic
  or watchdog; its internal heap's lowest free, 221,280 B, was reached by the
  first heap reading after startup and never fell after, and its PSRAM's lowest
  free was 28,300,560 B of 33,554,432 B. Over the four boots the internal heap's
  lowest free at the first heap reading after startup was 206,944 to 239,228 B,
  against 181,636 B on master's Esplora image above. Checked 2026-12-21 and
  2026-12-22: `just run` and `just monitor`; ldk-node 1567da0
  `src/config.rs:30`, `src/chain/mod.rs:405-409`, `:458`, `:490`,
  `src/chain/esplora.rs:157-160`, `:182`, `:186-196`, `src/logger.rs:276`; tokio
  1.54.1 `src/time/interval.rs:421`; `log`'s `release_max_level_info` in
  `platforms/esp32p4/Cargo.toml`.
- Protocol definitions behind Tender's LSP policy and key derivation, checked
  2026-12-21 with `bkb`:
  - BOLT 2 (`02-peer-protocol.md`): `open_channel` `#### Requirements`: a
    receiver fails a channel if "the `channel_type` includes `option_zeroconf`
    and it does not trust the sender to open an unconfirmed channel."; and "if
    `channel_type` includes `zero_fee_commitments`: MUST set `feerate_per_kw`
    to `0`."; `accept_channel` `#### Requirements`: "if `channel_type`
    includes `option_zeroconf`: MUST set `minimum_depth` to zero.";
    `update_fee` `#### Requirements`: "When using `zero_fee_commitments`,
    nodes: MUST NOT send `update_fee`."; `open_channel` `#### Rationale`: "The
    *channel reserve* is specified by the peer's `channel_reserve_satoshis`:
    1% of the channel total is suggested. Each side of a channel maintains this
    reserve so it always has something to lose if it were to try to broadcast
    an old, revoked commitment transaction."
  - BOLT 3 (`03-transactions.md`), `## Commitment Transaction`: "version: 3
    when using `zero_fee_commitments`, otherwise 2".
    `#### shared_anchor Output (zero_fee_commitments)`: "This output can be
    spent by anyone to provide incentive to mine the transaction, using
    child-pays-for-parent." "It is using the following standard P2A
    (pay-to-anchor) script: `OP_1 <0x4e73>`" and "The standard dust limit for
    this type of script is `240 sat`."
  - BOLT 9 (`09-features.md`): bits `40/41` `zero_fee_commitments` ("Zero-fee
    commitment and HTLC transactions", requires `option_channel_type`) and
    `50/51` `option_zeroconf` ("Understands zeroconf channel types", requires
    `option_scid_alias`).
  - bLIP-52 (LSPS2), `lsps2.buy`: "`client_trusts_lsp` is an *optional*
    Boolean. If not specified, it defaults to `false`. If specified and `true`,
    the client MUST trust the LSP to actually create and confirm a valid
    channel funding transaction." `### 5. Channel Opening And Forwarding`: "The
    LSP MUST ensure the channel is large enough to transmit the
    `payment_size_msat - opening_fee`, plus any reserve needed on the LSP
    side." and "Clients MAY reject the channel open attempt if any other
    parameters or options are not desired by the client (for example, it MAY
    reject non-zero channel reserve requirements imposed on the client by the
    LSP)."
  - BIP 32, `Private parent key → private child key`: "Check whether i ≥ 2^31
    (whether the child is a hardened key)." "If so (hardened child): let
    I = HMAC-SHA512(Key = c_par, Data = 0x00 || ser_256(k_par) || ser_32(i))."
- What the two Esplora clients bound in a response with ldk-node's defaults,
  some of which the node replaces (above).
  esplora-client 0.12.3, on reqwest 0.12.28 and hyper 1.13.1: the status line
  and headers must fit hyper's read buffer, 417,792 B (8,192 + 4,096 × 100),
  with at most 100 headers; a chunked body's extensions and its trailers are
  capped at 16 KiB each, and its trailers at 100 fields; the body has no cap,
  as `Response::bytes` collects it whole and `json` and `text` read through
  it. esplora-client 0.13.0 takes bitreq 0.3.8's defaults: 256 KiB of headers
  and trailers together, a status line of 64 KiB, a body of at most 1 GiB,
  read into a `Vec` reserved at most 16 KiB ahead, and a chunk-size line of 1
  KiB; a body with neither a length nor chunking is read until the server
  closes. Both follow redirects, reqwest up to 10 and bitreq up to 100, to
  another host or scheme as well. Both copy a failed request's whole body
  into the error (`Error::HttpResponse`). reqwest keeps idle connections for
  90 s, with no limit per host; bitreq keeps one connection per host, for up
  to 10 hosts, for 60 s or the server's `Keep-Alive`. bdk_esplora reads a
  script's history 25 transactions a page, until a page holds fewer, with no
  limit on pages or transactions, and a full scan ends only at its stop gap.
  LDK's sync makes its requests one at a time, in up to 10 rounds a sync,
  each as many as it watches. Checked 2026-12-15: reqwest 0.12.28
  `src/async_impl/response.rs:163-175`, `:269-297`, `src/redirect.rs:161-163`,
  `src/async_impl/client.rs:299-313`; hyper 1.13.1 `src/proto/h1/io.rs:23`,
  `src/proto/h1/role.rs:31`, `src/proto/h1/decode.rs:20-25`; hyper-util
  0.1.22 `src/client/legacy/client.rs:1050-1051`; bitreq 0.3.8
  `src/request.rs:122-127`, `src/response.rs:18`, `:101-147`, `:544`,
  `src/connection.rs:323`, `:626-675`, `:904`, `src/client.rs:38-42`;
  esplora-client 0.13.0 `src/lib.rs:131`, `src/async.rs:185-191`;
  esplora-client 0.12.3 `src/async.rs:108-115`; bdk_esplora 0.22.3
  `src/async_ext.rs:335-345`, `:380`; rust-lightning 8653ce2e1
  `lightning-transaction-sync/src/esplora.rs:103-108`.
- The development Esplora server is Blockstream's electrs (a5e1bd6), the
  Esplora REST API, on mutinynet over plain HTTP. It takes a request body of
  at most 1,000,000 B within 30 s and the request's headers within 10 s. A
  script's first history page holds up to 50 unconfirmed and 25 confirmed
  transactions, and each later page (`/txs/chain/:last_seen`) 25 confirmed. By
  default it fails a UTXO lookup past 500 UTXOs (`utxos-limit`) and a UTXO or
  stats lookup past about 100,000 history rows scanned
  (`history-scan-limit`); other lookup failures answer 503, which both clients
  retry. Checked 2026-12-15: Blockstream/electrs a5e1bd6 `src/rest.rs:54-61`,
  `:769-770`, `:825`, `:1427-1437`, `:1458-1470`, `:2081-2091`,
  `src/config.rs:335-344`.
- electrs answers a later history page asked from a `last_seen` that is not a
  confirmed transaction of its index with an empty page, and serves
  unconfirmed transactions only on the first page, at most 50. bdk_esplora
  0.22.3 asks for the next page whenever one holds 25 or more, from the last
  transaction on it, so a first page of 25 or more unconfirmed and no
  confirmed ends its walk with one empty page, and a script's unconfirmed
  transactions past 50 never reach the wallet, which marks any of them it
  already holds as evicted (inferred from the code). bdk's master also fails a
  walk that pages from the same cursor twice, which 0.22.3 does not. Checked
  2026-12-15: Blockstream/electrs a5e1bd6 `src/new_index/schema.rs:983-987`,
  `:1013-1025`, `src/rest.rs:1427-1437`, `:1458-1470`; bdk_esplora 0.22.3
  `src/async_ext.rs:335-351`; bitcoindevkit/bdk ba47dc5
  `crates/esplora/src/async_ext.rs:343-358`.
- Esplora prints a transaction's JSON with every input's prevout, its witness
  as hex and, for a P2WSH spend, the witness script as assembly as well. A
  one-byte push in a branch that never runs, `OP_1NEGATE` among them, is valid
  and standard, as only opcodes above `OP_16` count toward the 201-opcode
  limit, and prints as about 16 characters of assembly, so such a witness
  script takes about 18 bytes of JSON for each of its bytes, against at most
  about 4.5 a weight unit for a transaction's base fields and 2 for other
  witness bytes; that a transaction of such scripts is the largest in JSON for
  its weight is inferred from those rates. Re-serialized with electrs
  a5e1bd6's structures and rust-bitcoin 0.32.8, the release electrs pins: a
  standard-relay transaction of 399,622 WU, 106 inputs each spending a
  3,600-byte P2WSH script, the most standardness allows, is 386,425 B raw and
  6,924,131 B as JSON, 17.3 B a weight unit; one of 3,986,078 WU with
  10,000-byte scripts, the consensus limit, is 3,937,697 B raw and 70,763,195
  B as JSON. A raw transaction is at most about 4,000,000 B, as each byte
  weighs at least one unit of a block's 4,000,000, so it fits 4 MiB (4,194,304
  B). LDK's sync fetches the transactions it confirms from `/tx/:txid/raw`.
  bdk_esplora collects every script's history with `try_collect`, so one
  script's failure fails the whole full scan or sync, and ldk-node then
  applies no update. The sizes are derived, not taken from a running electrs.
  Checked 2026-12-15: Blockstream/electrs a5e1bd6 `src/rest.rs:143-393`
  (`TransactionValue`, `TxInValue`, `TxOutValue`), `src/util/script.rs:44-81`
  (`get_innerscripts`), `Cargo.lock` (bitcoin 0.32.8); Bitcoin Core v29.0
  `src/policy/policy.h:34`, `:54` (`MAX_STANDARD_TX_WEIGHT`,
  `MAX_STANDARD_P2WSH_SCRIPT_SIZE`), `src/script/script.h:31`, `:40`,
  `src/script/interpreter.cpp:427`, `:451`; rust-lightning 8653ce2e1
  `lightning-transaction-sync/src/esplora.rs:382`; esplora-client 0.13.0
  `src/async.rs:344-345`; bdk_esplora 0.22.3 `src/async_ext.rs:360`; ldk-node
  175cd67 `src/chain/esplora.rs:160-215`.
- The on-chain wallet's raw walk comes from forks: esplora-client from branch
  `bounds-0.12` of https://github.com/amackillop/rust-esplora-client, on
  v0.12.3, and bdk_esplora from branch `esplora-raw-walk` of
  https://github.com/amackillop/bdk, on bdk_esplora 0.22.3. The client's
  `HistoryReader` reads a history page as it arrives and keeps of each
  transaction its txid, status and prevouts, failing a prevout script over
  10,000 B, which no valid spend can have. `max_history_prevout_bytes` counts
  44 B and the script for each of a transaction's prevouts and fails the page
  past it. `max_history_page_prevout_bytes` counts what the page's prevouts
  hold: a slot of `(OutPoint, TxOut)`, 64 B on the device, for each a list has
  room for, the old slots too while a list doubles, and each script's bytes; a
  transaction past it comes back as `Prevouts::Dropped`, and bdk_esplora lists
  it in its `ScanResponse` beside the update. `TxSource::Raw` fetches from
  `/tx/:txid/raw` each transaction the request does not expect for its script
  and checks its txid. A standard transaction may spend any output but one of
  no known type or of an unknown witness version, while an output is standard
  only as a known type, a bare multisig of at most 3 keys among them, so the
  longest spendable script a standard transaction creates is a 1-of-3 bare
  multisig of uncompressed keys, 201 B, and as each counts 3 of the 2,500
  legacy signature operations BIP 54 allows a transaction, it spends at most
  833 of them. BIP 54, Specification: "If the total summed over all
  transaction inputs is strictly higher than 2500, the transaction is
  invalid", and "`CHECKMULTISIG` and `CHECKMULTISIGVERIFY` immediately
  preceded by `OP_1` through `OP_16` are counted as 1 to 16 signature
  operations"; Miner forward compatibility: "Bitcoin Core version 30.0 and
  later will not generate a block template including a transaction that
  violates the signature operations limit". With a scriptSig of about 62 B, a
  signature with the 21-byte r of the nonce 1/2, such an input weighs 412 WU,
  and with the rest of its 400,000 WU spent on 34-byte P2WSH outputs, a
  standard transaction counts at most about 230 KB. Spending only P2WSH
  outputs with a one-byte witness script, 167 WU an input, it spends about
  2,395, counting 187 KB but holding about 344 KB once its list has grown to
  4,096 slots, and about 463 KB while it grows, so 11 fit in 4 MiB. bdk_wallet
  keeps every transaction an update brings, and the floating txouts that are
  its prevouts, in its `TxGraph` in memory and in its store; a 2,395-input
  transaction holds about 0.19 MB parsed and its prevouts at least about 0.27
  MB more there, before the graph's indexes of its spends. Free PSRAM fell to
  between about 22 and 25 MB in the runs on mutinynet's graph above, and to 16
  MB with the code in PSRAM, so about 40 such transactions or fewer fill it.
  The sizes are inferred from the rules and from 32-bit layouts, not measured.
  Checked 2026-12-16: bkb, BIP 54
  (Specification; Miner forward compatibility); the esplora-client fork
  1dcd91d `src/history.rs`, `src/lib.rs`
  (`Builder::max_history_page_prevout_bytes`); the bdk fork 1028b3f
  `crates/esplora/src/lib.rs` (`TxSource`, `ScanResponse`),
  `crates/esplora/src/async_ext.rs`; Bitcoin Core v32.1
  `src/policy/policy.cpp:80-98` (`IsStandard`), `:170-194`
  (`CheckSigopsBIP54`), `:214-263` (`ValidateInputsStandardness`),
  `src/policy/policy.h:38`, `:46` (`MAX_STANDARD_TX_WEIGHT`,
  `MAX_TX_LEGACY_SIGOPS`); bdk_chain 0.23.4 `src/tx_graph.rs:176-190`,
  `:238-240` (`TxGraph`, `TxNodeInternal::Partial`).
- Both clients' backoff over six retries sleeps 16,128 ms in all, longer than
  the fee update's 10 s timeout, so a server that answers 503, as electrs does
  to a lookup it fails, fails a fee update at its 10 s timeout and a sync
  after about 16 s of retries. Both clients put a failed request's whole body
  in `Error::HttpResponse`, and both print it whole: 0.13.0 as
  `HTTP error {status}: {message}`, 0.12.3 through its `Debug`. ldk-node logs
  the 0.12.3 client's errors, on the fee update, the on-chain sync and
  broadcasts, with that `Display`, so its bodies reach the console at 115,200
  baud, about 11.5 KB a second, from the task that made the request
  (inferred); LDK's sync turns every 0.13.0 error into a `TxSyncError::Failed`
  that carries nothing of it. With the node's `max_error_message_len` of 512,
  the forks keep at most 512 B of the body in the error. Checked 2026-12-15
  and 2026-12-17: esplora-client 1dcd91d `src/async.rs:769-790`, 6ad2278
  `src/lib.rs:145-155`; esplora-client 0.13.0
  `src/lib.rs:377-385`, `src/async.rs:185-191`; esplora-client 0.12.3
  `src/lib.rs:242-246`, `src/async.rs:108-115`; ldk-node 175cd67
  `src/chain/esplora.rs:205-210`, `:379`, `:449-468`; rust-lightning 8653ce2e1
  `lightning-transaction-sync/src/error.rs:55-66`; Blockstream/electrs a5e1bd6
  `src/rest.rs:2081-2091`.
- bitreq 0.3.8 reads a header or trailer line of up to one byte short of what
  remains of its header budget, then subtracts the line's length plus 2 for
  its CRLF. A line that ends in a bare LF and is exactly one byte short takes
  the budget one below zero: a panic with overflow checks, and in a build
  without them, as the firmware's profile is, a wrap to `usize::MAX`, which
  lifts the cap for every header after it (inferred from the code, not
  tested). vss-client-ng 0.6.0, VSS's client, sends its requests through
  bitreq too. bitreq 0.4.4 has the same lines. Checked 2026-12-15: bitreq
  0.3.8 `src/response.rs:514-516`, `:624-626`, `:669-695`; bitreq 0.4.4
  `src/response.rs:516`, `:626`; vss-client-ng 0.6.0 `src/client.rs:205-210`;
  the Cargo Book, Profiles (`overflow-checks`, off in `release`).
- On the wallet-0.3 forks (ldk-node 175cd67, rust-lightning 8653ce2e1) with
  Esplora and aws-lc, the firmware ELF's loaded sections are 12,629,746 B,
  which leaves 2,050,318 B of the 14,680,064 B node slot. That is 924,280 B
  more than the master ELF the aws-lc spike built, 11,705,466 B; the largest
  parts are code without a Rust source, AWS-LC's C among it, then reqwest,
  esplora-client, hyper-util and hyper. Checked 2026-12-15: `just size`, alone
  and against that ELF. On ldk-node c3eb0b6, with its Esplora forks and the
  node's limits set, the ELF's loaded sections are 8,696,344 B, leaving
  5,983,720 B of the node slot: 27,922 B more than on 175cd67 with the same
  firmware profile, mostly serde_json, esplora-client and bdk_esplora, and 104
  B of it setting the limits. Checked 2026-12-17: `just size`, alone and
  against the ELFs of 976da8e and of the pin without the limits. On ldk-node
  1567da0e12a70739d7e6be0207fe72d195bd58d9 (32 commits past c3eb0b6 on
  `wallet-0.3`: 27 to e8d139d3 and 5 claim-replay deduplication commits) and
  rust-lightning 9eddac4ff361d0b4bf1a5316f7c106a3cb56d256 (3 commits past
  8653ce2e1: 5db304c7b, dd6721a62, 9eddac4ff), the ELF's loaded sections are
  8,756,560 B (7,705,674 B code, 1,050,886 B data), leaving 5,923,504 B of the
  14,680,064 B node slot (59.6% used; 433,488 B over the 8,323,072 B dual-OTA
  slot). That is 59,866 B more than master 876b90f's ELF (8,696,694 B:
  7,648,016 B code, 1,048,678 B data), led by `ldk_node` (+45,968 B), `core`
  (+5,250 B), unsymbolled data (+2,208 B), `[no source]` (+1,470 B), `alloc`
  (+1,434 B), `lightning` (+1,038 B), and `tokio_util` (+1,010 B). Checked
  2026-12-21: `just size`, alone and against the ELF of 876b90f. With the node
  started through Tender 8b1a9deb1d7c456269b947f82514108a4e34e230 on those
  pins, the ELF's loaded sections are 8,862,012 B (7,894,198 B code, 967,814 B
  data), leaving 5,818,052 B of the node slot (60.4% used; 538,940 B over the
  dual-OTA slot): 105,452 B more than on the pins alone (a75e3a3) and 165,318
  B more than master 876b90f. Against a75e3a3, code grows 188,524 B, led by
  `tender_node` (+89,606 B), `tokio` (+31,740 B), `emlit_esp32p4` (+30,568 B),
  `core` (+22,526 B) and `lightning` (+16,162 B), with `std` (-12,140 B) and
  `ldk_node` (-9,102 B) the largest falls, and data shrinks 83,072 B, 83,056 B
  of it unsymbolled. Checked 2026-12-22: `just size`, alone and against the ELFs
  of a75e3a3 and 876b90f. At Tender 7fdd4848e88dc9cc2318a64c3dc1f787f04bae0a,
  with `compact-graph` through `tender-node` and no direct `lightning` entry,
  the loaded sections are 8,862,246 B (7,894,432 B code, 967,814 B data),
  leaving 5,817,818 B of the node slot (60.4% used): 234 B more than at 8b1a9de,
  `alloc` +248 B and `tender_node` +144 B, `std` -130 B. Checked 2026-12-22:
  `just size`, alone and against the ELF of e42a8b7.
- secp256k1-sys's `lowmemory` feature takes ECMULT_WINDOW_SIZE from 15 to 4 and
  ECMULT_GEN_PREC_BITS from 4 to 2, and the image links one secp256k1,
  0.29.100, which forwards it. Its tables `pre_g`, `pre_g_128`, and
  `ecmult_gen_prec_table` go from 524,288, 524,288, and 65,536 B to 256, 256,
  and 32,768 B. The ELF's loaded sections fall by 1,083,486 B, from 12,756,170
  to 11,672,684 B: 1,080,832 B of it is those tables and 2,654 B is Rust code
  across crates, as LTO inlined differently. secp256k1-sys's code is unchanged.
  The board ran at 360 MHz with the 128 KiB L2 cache. Times are in µs per call,
  default then `lowmemory`, warm (256 calls back to back) and cold (each call
  alone after reading 512 KiB of PSRAM, so tables and code come from flash
  again). ECDSA sign: 3,299 to 5,379 warm, 14,343 to 12,561 cold. ECDSA verify:
  4,839 to 6,029 and 7,337 to 8,408. Schnorr sign: 2,924 to 5,022 and 13,936 to
  12,134. Schnorr verify: 4,728 to 6,135 and 9,080 to 10,331. Public key from
  secret key: 2,843 to 4,943 and 11,296 to 9,590. BIP 32 normal child of an
  xpriv: 6,515 to 10,232 and 22,469 to 22,200. Of an xpub: 3,756 to 4,929 and
  13,402 to 14,363. ECDH: 5,443 both ways and 9,496 to 9,468. Cold, signing is
  faster, because it reads the whole generator table and the table halves. Each
  figure is the median of 4 boots, whose spread is under 0.3%. The calls ran on
  a thread with its stack in PSRAM before the node started, on BOLT 8's test
  vector keys and BIP 32's test vector 1, timed by std's `Instant`, each
  primitive after one untimed call, with its inputs and outputs behind
  `black_box`. espflash's sizes of the two images with the harness were
  12,773,792 and 11,690,400 B. ldk-node's "Starting up" to "Startup complete"
  took 440 to 460 ms default and 400 to 470 ms with `lowmemory`, and the first
  Lightning wallet sync 31 to 51 and 33 to 63 ms, 4 boots each, with no peer
  connected. The following is inferred, not traced. For one HTLC sent and
  fulfilled, the node signs 3 commitment and HTLC signatures, about 6 signing
  operations as LDK grinds for low r (secp256k1 0.29.100
  `src/ecdsa/mod.rs:352`, "In average, this function will perform two signing
  operations"). It verifies 3 (BOLT 2, "Committing Updates So Far:
  `commitment_signed`", receiving node) and derives at least 16 public keys
  from secret keys (`revoke_and_ack`'s points and LDK 4298881
  `ln/channel_keys.rs:181`). That costs a payment about 50 ms more warm and
  saves about 35 ms cold, and more of either if LDK derives more keys. Checked
  2026-12-07: `just size`, `riscv32-esp-elf-nm`,
  `cargo tree -e features -i secp256k1-sys`; secp256k1-sys 0.10.1
  `build.rs:34`; `just run` and `just monitor` of a harness, not committed,
  built as above.

- `uxTaskGetStackHighWaterMark` gives a task's least free stack since it
  started, in bytes. It takes no lock and reads the stack from its low end to
  the first byte that is not the fill value: 5 instructions a byte in this
  build, so at the P4's 360 MHz at least 5.4 ms for 384 KiB, and more with
  PSRAM's cache misses. Reading every task at once instead, with
  `uxTaskGetSystemState`, holds the kernel lock over every such walk, with
  interrupts masked. tokio runs its workers on threads of its blocking pool,
  `block_in_place` hands a worker's core to another of them, an idle one exits
  after 10 s, and `on_thread_stop` runs on the thread that is exiting. ldk-node
  builds VSS's runtime with no thread hooks. The measure's time on the board is
  not measured. Checked 2026-12-23: ESP-IDF v5.5.6
  `components/freertos/FreeRTOS-Kernel/tasks.c` (`uxTaskGetStackHighWaterMark`,
  `prvTaskCheckFreeStackSpace`, `uxTaskGetSystemState`),
  `components/esp_system/include/esp_task.h` (`ESP_TASK_MAIN_STACK`);
  `objdump -d` of the node image; tokio 1.54.1 `src/runtime/blocking/pool.rs`
  (`Inner::run`, `KEEP_ALIVE`), `src/runtime/scheduler/multi_thread/worker.rs`
  (`Launch::launch`, `block_in_place`); ldk-node 5bad9b7 `src/runtime.rs`
  (`StoreRuntime::new`).

- In the node image the largest frames of emlit's are the UI thread's
  3,424 B, `node::run`'s 3,248 B and `bring_up`'s 2,912 B; Tender's
  `build_and_start` takes 6,192 B, and the largest recorded is LDK's
  `PeerManager::do_handle_message_without_peer_lock`, 166,176 B of tokio's
  384 KiB. With the stable sorts the scan and `Networks::from` had before,
  the check fails on them at 4,208 B and 4,160 B. `-Zemit-stack-sizes`
  changes no code: of 38,446 functions, all have the same instructions with
  and without it but for two `jalr` offsets, and every frame is the same;
  some outlined functions land in another order. The flashed image is
  9,142,080 B either way and holds none of the section. Of the node image's
  38,545 code symbols 4,881 have no entry, none of them Rust's. LLVM records
  none for a function with a dynamic frame. Checked 2026-12-23: `just
  frames`; `objdump -d`, `readelf -S` and `espflash save-image` of builds
  with and without the flag; LLVM 23.1.4, the nightly's,
  `llvm/lib/CodeGen/AsmPrinter/AsmPrinter.cpp` (`emitStackSizeSection`).

- With tokio's stacks at 256 KiB, after five receives, a splice and a reset,
  the board's least-free-stack line gave tokio 52,412 B of 262,144, so
  209,732 B used, which leaves 183,484 B of 384 KiB. The lowest free PSRAM the
  board showed was about 27.9 MB, so 21 whole stacks of 384 KiB (8.3 MB) taken
  from that would still leave 19.6 MB. Checked 2026-12-23: the board's console.
  With the code in PSRAM the lowest seen is 16.2 MB (above), which would leave
  7.9 MB.

- Six throwaway fault builds flashed with `just flash-regtest` (driven by
  `emlit-remote-host`, wrapping `VssStore` in a `FaultStore` in
  `platforms/esp32p4/src/node.rs`, none committed) checked the node's receive,
  halt, event-loop and fail-stop paths on the board:
  - Failed invoice record (fail writes to `tender/invoices/*`): a screen shot
    showed no QR code, the console logged `receive for ticket 0: ... was made
    but not recorded`, and after a reboot Tender's startup repair removed the
    orphaned `tender/open_invoices/<hash>` entry (`lazy=false`).
  - Halt during an invoice record (block writes to `tender/invoices/*` forever;
    harness returned `StopReason::Halted` from `serve_loop` 5 s after
    `Receiving` started): a screen shot showed no QR code, a single `halted:`
    line appeared in the same millisecond as the trigger (`t = 20,156 ms`), the
    receive was abandoned after `HALT_DRAIN` (`t = 80,206 ms`, +60.05 s),
    `Shutdown complete.` followed 0.24 s later (`t = 80,446 ms`) with no panic
    and no remaining-references warning (in code, `node::run` forgets the
    runtime when `Drained::Abandoned`), and after a reboot startup repair
    removed `tender/open_invoices/<hash>`.
  - Halt with a live invoice follower (no store fault; 2,000 sat JIT invoice
    recorded and QR shown; harness returned `StopReason::Halted` from
    `serve_loop` 10 s after the follower started): a single `halted:` line
    appeared in the same millisecond as the trigger (`t = 33,336 ms`),
    `Shutdown complete.` followed 0.25 s later (`t = 33,586 ms`) with no
    remaining-references warning (in code, `stop_wallet` aborts and joins the
    follower, reader and waker before unwrapping the wallet), and a screen shot
    afterward showed no QR code.
  - Event loop ending (fail removal of `tender/open_invoices/<hash>` for
    hashes written in the current boot; 2,000 sat JIT invoice paid while
    followed): payment arrival hit the injected removal failure
    (`t = 37,070 ms`), ending Tender's event loop (`Unhandled::Record` in
    Tender's loop); a single `halted:` line (`Tender's event loop ended`)
    appeared at `t = 37,270 ms`, `Shutdown complete.` followed 0.29 s later
    (`t = 37,560 ms`) with no remaining-references warning, and a screen shot
    afterward showed no QR code.
  - In-flight fail-stop cancellation (stall `bdk_wallet//address_pool` write
    for 30 s during `wallet.new_address()`, fire `fail_stop` after 1 s at
    `t = 20,546 ms`): `block_on_or_fail_stop` cancelled the stalled call and
    a single `halted:` line (`fail-stop: ...`) appeared 10 ms later
    (`t = 20,556 ms`), with no address logged and no QR code in the screen
    shot afterward; `ldk_node` began stopping at `t = 20,596 ms`, logged
    `Stopping background task timed out: deadline has elapsed` at
    `t = 25,626 ms`, and logged `Shutdown complete.` at `t = 25,796 ms`
    (+5.24 s after the halt).
  - Startup fail-stop against the boot deadline (`BOOT_DEADLINE` shortened to
    25 s; stall `start_wallet`'s `tender//schema_version` read for 60 s and
    fire `fail_stop` after 2 s at `t = 13,376 ms`): `start_wallet` logged
    `abandoned starting the node ... after a fail-stop` at `t = 13,376 ms`, a
    single `halted:` line (`fail-stop: ...`) appeared 10 ms later
    (`t = 13,386 ms`; the log does not show whether `Boot::watch` or the node
    thread reported first, as both print `running the node: fail-stop:`); the
    host test script then slept 30 s before taking a screen shot (no QR code),
    observing no reset line (`rst:0x`) and no deadline halt on the console
    during that wait.
  Checked 2026-12-25: the board's console and screen shots over `just remote`.

- On the board's 16 MiB SPI NOR flash, `esp_flash_read_id` returned JEDEC ID
  `0x204018`, which ESP-IDF v5.5.6 lists as an XMC flash
  (`components/spi_flash/spi_flash_hpm_enable.c:152`). A throwaway probe run on
  `main` (internal DRAM stack) right after `EspDefaultNvsPartition::take_with`
  wrote 1,000 distinct 82 B blobs (5 NVS entries per write, 25 writes per 4 KiB
  page) to key `"cell"` in the `"bench"` namespace, verified the last read, and
  erased `"cell"` (`nvs_get_stats` unchanged before and after at 13 used, 743
  free, 617 available of 756 entries across 2 namespaces), alongside a
  priority-0 peer-core `esp_timer_get_time()` stall probe:
  - `CONFIG_SPIRAM_XIP_FROM_PSRAM=y`: total 2,799.7 ms; 920 writes under
    10 ms (0.99 ms min, 1.36 ms median, 1.52 ms max); 80 writes of at least
    10 ms (11.14 ms min, 11.40 ms median, 26.58 ms p95, 26.99 ms max,
    alternating spacings of 14 and 11 writes summing to 25); peer-core probe
    `max_gap_us` 10,007 µs (`gaps_10ms` 71; inferred to reflect FreeRTOS's
    10 ms tick).
  - `CONFIG_SPIRAM_XIP_FROM_PSRAM=n`: total 3,593.1 ms; 881 writes under 10 ms
    (1.43 ms min, 1.85 ms median, 2.04 ms max); 79 writes between 10 and 20 ms
    (11.49 ms min, 11.78 ms median, 11.98 ms max; cause unmeasured); 40 writes
    of at least 20 ms (the first four logged 25 writes apart at indices 18, 43,
    68 and 93; 24.79 ms min, 24.81 ms median, 28.57 ms max; inferred to be 4
    KiB page erases); peer-core probe `max_gap_us` 22,651 µs (`gaps_10ms` 38).
    Because `max_gap_us` rises from 10.01 ms to 22.65 ms (near the 24.8 ms
    erase), `XIP_FROM_PSRAM=n` is inferred to stall the other core during a 4
    KiB sector erase while `XIP_FROM_PSRAM=y` does not.
  Checked 2026-12-25: throwaway probe flashed with `just flash`, not
  committed.
- Linking the camera components (`espressif/esp_sccb_intf`,
  `espressif/esp_cam_sensor`, `espressif/quirc`) into the node image gives
  `9,402,416 B` (64.05% of the 14,680,064 B slot) for the normal image,
  `9,438,928 B` for the `remote` image, and `9,439,184 B` (64.30%) for the
  `regtest` image. `just frames` passes with `bring_up`
  2,880 B (allowed 3,072 B), `node::run` 2,624 B (allowed 3,584 B), and
  `start_ui::{closure#0}` 1,968 B on the normal image and 2,048 B on the
  `remote` and `regtest` images (allowed 3,584 B). Checked 2026-12-26:
  `just build`, `just build-remote`, `just build-regtest`, and `just frames`.

## Open Questions

- **Graph growth:** the node's mutinynet graph is sized for 1,000 nodes and
  5,000 channels. On mainnet, a graph sized for 5,000 nodes and 25,000
  channels, as the routing measurements used, sits 1,095 channels above today's
  network. Past that, its key vectors grow. Past about 7,200 nodes or 28,700
  channels, its tables grow by copying, and hold old and new at once. The next
  channel table takes 14.2 MB in one block, 65,536 buckets of 217 B. With the
  code in PSRAM, 16.2 MB is the least seen free on mutinynet's small graph, and
  mainnet's graph takes 8.5 MB of it, so there is no room: growing would abort
  the node. A graph read back from the store is sized for 115% of its channels.
  So from about 24,900 of them, 4% above today's, a restart asks for that table
  at once and leaves about 1 MB. With the code in flash, 9 MB more is free and
  both fit, up to about 49,900 channels, where a restart asks for a table twice
  as large. These are computed from the tables' layout, not measured. The
  bounds that RGS has are loose. ldk-node accepts a 15 MiB snapshot, about ten
  times today's network from an honest server. A hostile server can encode an
  announcement in a few bytes, so RGS's 630,000 channels, about 26 times
  today's, bind first (inferred from the format). That either would exhaust
  PSRAM is inferred. Settled by a bound on the graph, chosen with a measured
  peak at two to three times today's network.
- **Routing latency:** emlit pays through its LSP, so its routes take between
  the best-connected node's 0.05 s and random payers' 0.7 s at the median, and
  up to 2.8 s to fail. Is that fast enough for paying, and can hot graph data
  live in internal RAM? Where the code runs from does not decide it (Evidence).
  Settled by timing routes from the LSP's place in the graph, then by profiling
  where one spends its time.
- **Scorer:** LDK's default probabilistic scorer is empty until it learns from
  payments, and its memory with history is unmeasured. Settled by measuring it
  after it has scored a run of payments.
- **Snapshot download:** 9 to 68 s over the internet. Window scaling needs
  lwIP's buffers in PSRAM (`CONFIG_SPIRAM_TRY_ALLOCATE_WIFI_LWIP`). Settled if
  the node fetches snapshots often enough for it to matter.
- **Chain source on mainnet:** a public Esplora endpoint over TLS, in place of
  the developer's server on plain HTTP. The questions are whether to trust that
  one server, which can hide a revoked commitment or let an HTLC deadline pass
  (Boundaries), or to check what it says against others, and what Esplora's
  polling costs the device in bandwidth, not measured. Settled once the
  services are public.
- **VSS on mainnet:** TLS in place of plain HTTP, so that the network between
  the node and the server is no longer trusted as the server is (Boundaries).
  Settled once the services are public.
- **Wallet state on mainnet:** the on-chain wallet keeps every transaction that
  its scripts' histories list, in full and with its prevouts, so enough large
  payments to the node's addresses fill PSRAM (Boundaries). Refusing large
  transactions would refuse payments. Settled by a wallet that keeps of a
  transaction only what it needs: its txid, its fee, and its own outputs.
- **Time:** where the node gets wall-clock time for invoice expiry (SNTP or
  block headers).
- **Backups and recovery:** whether a watchtower watches the node's channels
  while the board is offline, because the VSS server holds the only copy of its
  state (Boundaries).
- **Provisioning:** how the VSS URL, the Esplora URL, the RGS URL, and the LSP
  node id and address reach the device. The seed is set up and the Wi-Fi
  credentials are entered on its screen (specs 02 and 03). In NVS, the seed
  sits in plain text while flash encryption is off, as the Wi-Fi password does,
  and anyone who reads the flash holds the node's keys and its VSS store.
- **Partition table and updates:** spec 04.
- **Remote control:** spec 05.
- **Camera and QR scanning:** spec 06.
