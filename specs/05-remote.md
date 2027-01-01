# Spec 05: Remote control

## Motivation

Some behaviour shows only on the board: an invoice from the real LSP, its code
on the panel's own frame, a payment that arrives, and a halt with an invoice on
the screen. Without remote control, testing the receive or send path requires a
person at the board to tap and report what the screen showed. With remote
control, a computer on the board's USB port does both, so board tests run
unattended, scripts can repeat them, and an agent can drive them.

A node image built for this purpose, the remote image, reads taps, shots, and
injected QR scans from the console, and a host program sends them. It is a tool
for tests. It builds only for mutinynet or regtest, never mainnet.

**Rejected: the UI-only image.** Its node is a fake (spec 01), and these tests
are of the real node.

**Rejected: listing the secret screens.** A screen added later would be open
until someone remembered to list it. The permissions list what is open.

**Rejected: a binary of its own.** The tests are of the node's image, so the
remote image is that binary with a Cargo feature on. Spec 01 rejects a feature
for the fake node, because such a feature can end up in the node's image unseen.
That risk applies here too, and the image rules below are there to catch it.

**Rejected: a long press, and a daemon that many clients share.** No screen acts
on how long a press lasts, and one test runs at a time.

**Rejected: the `serialport` crate.** Its MPL-2.0 licence is not among the
licences that `deny.toml` allows. The host program sets the reset's lines with
`serial2` (BSD-2-Clause or Apache-2.0) and does the rest through `rustix`.

**Rejected: a lock file.** A container can have its own `/tmp` and `/run`, and a
checkout can have its own tree. Every program that opens the port has the device
node, and `espflash` locks that node already (External evidence). The
simulator's lock file (The simulator) guards a directory, which has no device
node to lock.

## Behaviour

### Protocol

- The host sends one command per line, at most 64 bytes with its line feed:
  `<id> tap <x> <y> <crc>`, `<id> shot <crc>`, `<id> scan+ <chunk> <crc>`, or
  `<id> scan <crc>`. The id is a 64-bit decimal number. The point is in panel
  coordinates. The CRC-32, eight lowercase hex digits, covers the line up to
  the space before it, so a lost digit fails the checksum and never taps
  elsewhere.
- A scanned QR payload goes in two single-purpose verbs, keeping each wire line
  at most 64 bytes (half the 128 B UART FIFO):
  - `<id> scan+ <chunk> <crc>` appends 1 to 24 printable non-whitespace ASCII
    bytes (`0x21..=0x7E`, covering BOLT 11, BIP 321 percent-encoded URIs,
    BOLT 12, and LNURL) to the board's staging buffer (`SCAN_TEXT_MAX =
    2048` B; worst-case wire line 61 B) and replies `TENDER-FW-REMOTE <id> ok`.
    On overflow, the board clears the buffer and replies
    `TENDER-FW-REMOTE - error length <length>`, where `<length>` is the line's
    bytes without its line feed.
  - `<id> scan <crc>` finalises a non-empty staging buffer, clears it, and
    sends the assembled text to the UI as a scanned QR. It replies
    `TENDER-FW-REMOTE <id> ok` (or `withheld`, `no-frame`, or `stopped`). An empty
    staging buffer replies `TENDER-FW-REMOTE - error syntax <length>`.
  - Any command other than `scan+` or `scan`, any bad line (`error`), or any
    resync (`?`) clears the staging buffer.
  - The UI accepts `scan` only on the send flow's camera screen and the
    auto-sweep camera screen, on mutinynet or regtest, and on setup's camera
    screen, on regtest alone. It answers `withheld` elsewhere (`no-frame` before
    the first frame, `stopped` if the UI stopped). On acceptance, it signals
    camera stop without blocking, hands the text to the parse flow (spec 01),
    validates it as an auto-sweep target (spec 01), or reads it as a Wi-Fi code
    (spec 02), and answers `ok`.
  - Scan chunks and assembled text are wrapped in redacting types, so `Debug`
    output never prints raw QR contents.
- The board answers each command with one line, `TENDER-FW-REMOTE <id>` and one of:
  - `ok`: the press and release were taken as a finger's would be (and any
    redraw shown), the whole shot was sent, a `scan+` chunk was appended, or a
    finalised `scan` was accepted on the camera screen. A press landing on
    nothing is `ok` too.
  - `withheld`: the permissions refuse the command.
  - `busy`: a finger is on the panel, or landed during the press.
  - `no-frame`: nothing has been shown yet, so there is no screen to tap
    either.
  - `stopped`: the UI is not running, or stopped before it answered.
- A line that is not a command is answered `TENDER-FW-REMOTE - error <cause>
  <length>`, where `<cause>` is `checksum`, `length`, `point`, or `syntax`, and
  `<length>` is the line's bytes without its line feed. The answer never
  repeats the line.
  - An overlong line is dropped up to its line feed and answered once.
  - A line with no space, or that is not UTF-8, is `syntax`.
  - Any other line within the limit whose last field is not the CRC-32 of what
    precedes it is `checksum`, whatever its words.
  - `scan+` staging-buffer overflow (`length`) and `scan` on an empty buffer
    (`syntax`) use the same form, so the host matches them with its existing
    refusal handling.
  - An empty line is passed over.
- A shot is spec 01's dump of the frame, named `shot-<id>`, then `ok`.
- A sleeping screen (spec 01, Screen sleep) handles commands as follows:
  - A permitted tap wakes the screen and is swallowed, as a finger's wake is;
    it taps nothing and answers `ok`.
  - A withheld tap answers `withheld`, and the screen stays asleep.
  - A shot draws the current model and returns that frame, without lighting the
    panel or sending it anything.
- One command is in flight at a time. The host sends the next command only
  after the last one is answered or its deadline has passed.
- Every board reply is one write, so it is never cut, though it can land inside
  a log line. The host finds `TENDER-FW-REMOTE` and `TENDER-FW-FRAME` at any column,
  extracts that line, and joins the log line around it.

### Permissions

- **Capture** depends on the screen last shown. These can be captured:
  - the running status, menu, amount, receive, and invoice screens, the
    menu's second page, and the mode and currency screens
  - the menu's PIN screens and the PIN prompts, on mutinynet and regtest; they
    draw a mark per digit, never the digit (spec 07); those that lead to Back up
    seed are on regtest alone
  - Update's screen
  - a fee's explanation
  - the network list opened from the menu screen
  - the time zone screen
  - the activity screen, the activity-detail fee-bump screens (`Reading`,
    `Rate`, `Confirm`, `Bumping`, `Bumped`, `Confirmed`, and `Failed`), the
    auto-sweep screens (`Off`, `Type`, `Resolving`, `Confirm`, `Active`,
    `Paused`, `Removing`, `Saving`, `Damaged`, `Failed`, `Loading`, and
    `CameraFailed`), and the
    send screens (`TypeAddress`, `Parsing`, `Preparing`, `SendAmount`,
    `Confirm`, `CustomFee`, `PreflightFailed`, `Sending`, `Sent`, `SendFailed`,
    and `CameraFailed`) on mutinynet and regtest
  - a halt, with its recovery warnings
  - on regtest alone, Back up seed with the PIN screens that lead to it, the
    welcome screen, a shop till's onboarding with its wallet screens, seed
    setup, the PIN prompts the boot shows before setup and before a backup's
    words, and every setup screen but the camera

  All three camera screens (`PayScreen::Camera`, `SweepScreen::Camera`, and
  setup's camera) are withheld from capture, so a shot never dumps a live
  viewfinder over UART.
- **Act** is scoped by the current screen and what the point lands on. These
  are allowed:
  - on the running status screen: `Receive`, `Settings` (the menu icon), and
    (in Personal Wallet mode) `Send`
  - on the menu screen: `Back`, `Activity`, `Wi-Fi`, `More`, and on mutinynet
    and regtest `PIN` and (in Shop Till mode) `Send`
  - on the menu's second page and the mode, currency, and time zone screens:
    `Back`, and, on mutinynet and regtest, `Mode`, `Currency`, `Auto-sweep`,
    every choice they offer, a shop till's `Deposit`, `Flip QR` or `Normal QR`,
    and `Hide balance` or `Show balance`, `Time zone`, `-30 min`, `+30 min`, and
    `Save`, none of which is secret
  - on the auto-sweep screens, on mutinynet and regtest: `Back`, `Cancel`,
    `Change`, `Enable`, `Next`, `Pause`, `Remove`, `Resume`, `ScanQr`,
    `SweepNow`, `TypeAddress`, keyboard keys, and remote `scan` injection while
    on `SweepScreen::Camera`
  - on regtest alone, `Back up seed` on the menu's second page, the PIN screens
    that lead to it, and every button of its screen
  - on the running node's PIN screens, on mutinynet and regtest: `Back`,
    `Cancel`, `Change PIN`, `Remove PIN`, `Remove` and the digit pad, except the
    digit pad of the prompt that leads to an update
  - on the amount screen: the keypad, `Address`, `Invoice`, and `Back`, and, on
    mutinynet and regtest, the unit toggle
  - on the receive screen: `Back`
  - on the invoice screen: `Back` and a fee's rows
  - on a fee's explanation: `Back to code`
  - on the network list opened from the menu screen: `Back`, `More`, and `Scan`
  - on the activity screen, on mutinynet and regtest: `Back`, `Prev`, `Next`,
    `Speed up`, a row, and the time toggle
  - on the fee-bump screens, on mutinynet and regtest: `Back`, `Next`,
    `Speed up`, `Try again`, and the fee-rate keypad keys (`Key::Char(_)` and
    `Key::Backspace`)
  - on the send screens (`Camera`, `TypeAddress`, `Parsing`, `Preparing`,
    `SendAmount`, `Confirm`, `CustomFee`, `PreflightFailed`, `Sending`, `Sent`,
    `SendFailed`, and `CameraFailed`), on mutinynet and regtest: `Back`,
    `Cancel`, `CustomFee`, `Next`, `Pay`, `RefreshFees`, `ScanAgain`, `SendAll`,
    `SendAnyway`, `Speeds`, `TryAgain`, `TypeAddress`, `Target::FeeTier(_)`, and
    the amount, fee, or address keyboard keys (`Target::Key(_)`)

  - on regtest alone, on the welcome screen, on onboarding, on seed setup, on
    setup opened by the boot or from the menu screen, and on the boot's PIN
    prompts: every card,
    button, key, letter, offered word, network row, Other network and review
    word they show, including `Scan QR` and the camera screens' buttons

  A point that lands on nothing is allowed on open screens. Off regtest, `Next`
  stays withheld on all setup and seed setup screens; `Cancel` and `Next` stay
  withheld on Update's screen on every network.
- The network list is open while it scans, lists, and has failed, so a script
  can trigger a scan on a running node without storing anything (a running node
  stores a network only on Join). A scan while the link is down stops the
  pending rejoin and re-requests it after the scan, so continuous scanning can
  keep the node offline.
- Regtest opens onboarding so that a script can take a board with no seed and no
  network to a running node. Its coins are worthless, but a shot of the review
  screens carries the seed words to the host's log, and a shot of a password
  screen with Show on carries the Wi-Fi password, which may be that of a real
  network.
- Everything else is withheld:
  - off regtest, choosing a network or Other network (leads to Join, past a
    password screen)
  - off regtest, `Scan QR`, and setup's camera and camera failure screens
  - off regtest, the name and password screens, and what follows Join
  - off regtest, setup opened by the boot (can start on the password screen with
    the stored password filled in), and its PIN prompt
  - off regtest, onboarding (stores a currency and a PIN, and creates, shows
    and restores a seed)
  - off regtest, `Back up seed`, the PIN screens that lead to it and its screen
    (shows seed words)
  - off regtest, the welcome screen and all of seed setup (shows seed words and
    can store a seed), and the PIN prompt before a backup's words
  - a boot step
  - capture of the live camera viewfinder
  - `Update` on the menu screen and every tap on Update's screen (erases
    `otadata` and leaves the node image for the updater)
  - on a halted screen, every mutating or blank tap (`Wi-Fi`, `Update`,
    `Force takeover`, `Start fresh store`, `Take over`, `Start fresh`,
    `Cancel`, PIN keys, and empty space): only read-only `Support` (when a
    support email is set on a resting halt or recovery warning) and `Back` (on
    the Support QR modal) are open on `mutinynet` and `regtest`, preserving the
    invariant that remote control never writes NVS, erases flash, or restarts a
    halted board; on an unknown network (such as `Halt::Config`), all halted
    taps remain withheld. On a running node, `RoutingSupport` on `Status` and
    `Back` on `Screen::Support` are open on `mutinynet` and `regtest`, and
    `Capture` is open on both halted and running Support QR modals.
- Both permissions are exhaustive matches naming every network, phase, screen,
  setup view, list state, button, and key kind. The networks are mutinynet and
  regtest, with no catch-all, so a future mainnet variant fails to compile
  until decided explicitly. An unknown network, as on a config halt, counts as
  neither: whatever needs mutinynet or regtest is withheld.
- A halt's error is already logged on the console, so capturing it adds only
  a recovery warning or why a setup, recovery, or update request failed.
- The remote image's console names no Wi-Fi network in text (spec 02), because
  the host logs the console to a file. A shot of the network list is the
  exception: SSIDs appear in its image and frame dump.

### Order

- The UI's thread decides and copies; the remote thread reads, parses, encodes,
  and writes. The UI's thread never writes to the port, because a write waits
  for the wire. Each UI pass takes at most one command.
- A shot of a lit screen is authorised on the model last shown and copies the
  frame last sent, together, only after the panel took that frame. The current
  model may already be open while the panel still holds a password, and the
  frame being drawn holds stale pixels.
- A shot of a sleeping screen is authorised on the current model and copies the
  frame drawn from that model.
- A tap is one sample down and one up, through the same touch rules as a
  finger's. It is authorised against the current model at both samples, so a
  screen change between them that leaves the point on a withheld screen or
  target withholds the tap. A wake tap is neither sample.
- A finger wins. A finger landing during a remote press cancels the press
  (resetting touch without feeding a release) and starts its own press afresh.
  No tap is taken on the sample that lifts the finger; it waits for the next
  sample.
- A failed touch read is never taken as a lift. The finger is assumed to stay
  where it was last read: if off the panel, a tap proceeds without the finger,
  its release included; if on the panel, a tap answers `busy`.
- `withheld` is answered before `busy`.
- The remote thread keeps the id of the command it waits on, so a UI that stops
  mid-press still answers that tap as `stopped`.

### The host program

- One process per run owns the port, reading continuously into a log file. The
  port is the board's serial device, or a Unix domain socket whose server stands
  in for the board and speaks the same protocol. It
  reads steps from stdin (`SCRIPT_LINE_MAX = 2096` B): `tap <x> <y>`,
  `shot <png>`, `scan <text>`, `wait <seconds> <from|-> <text>`, and `reset`.
  Empty lines and `#` comments are ignored. A trailing line without a line feed
  is refused as cut.
- `scan <text>` sends `scan+` chunks (at most 24 bytes each) followed by
  `scan`, each with a 5 s deadline. On the first chunk not answered `ok`, it
  stops immediately, fails the step, and never sends `scan`.
- Each step writes one stdout line (`ok` or `failed`, log offset, duration, and
  result or cause) before reading the next step. A failed step does not abort
  the run; exit code is 1 if any step failed and 2 on fatal errors (such as a
  closed port).
- Ids start from the millisecond clock and increment, so no id repeats across
  runs. Answer ids are compared numerically because the board drops leading
  zeros.
- A resync is `?\n`, sent at the start of a run, after a reset, and after any
  board-command deadline passes. `?` invalidates any partial command on the
  board so it fails its checksum and never taps. The host skips the `error`
  reply to a resync; any `error` with no pending resync fails the active
  command.
- Deadlines: 5 s for `tap`, each `scan+` chunk, `scan`, and `reset`; 30 s for
  `shot`; and `wait`'s own argument. On deadline or board reset, the id is
  retired, partial answers are dropped, and the command is never resent.
- A shot succeeds only if its frame decodes, its checksum matches, its name is
  `shot-<id>`, and `ok` follows. The host saves the PNG and reports any QR text
  decoded from it.
- A line counts for a step only if it began after the step's command went out.
  `wait` matches a log line containing its text from a byte offset or (`-`)
  after the last `tap`, `shot`, `scan`, or `reset` (starting at the boot ROM
  line after a `reset`). Board protocol lines are not log lines.
- The host drains waiting bytes before each step (and again while holding reset
  before releasing the board). Because in-flight wire bytes or pre-action logs
  cannot be distinguished from post-action logs, scripts match on unique output
  (such as an invoice hash), never order alone.
- The host detects resets by a line starting with `rst:0x`. A reset fails any
  in-flight step except the `reset` that requested it or a `wait` matching that
  line.
- A path that is itself a socket (not a link to one) is connected to. The
  server's first line, at most 32 B with its line feed, is `SIM-HELLO` to admit
  the client or `SIM-BUSY` when it already has one. Each read of that line waits
  at most 2 s. `SIM-BUSY`, any other line, a close, or silence is fatal. The
  host reads nothing past the line feed before the run starts.
- On a serial port, reset drives DTR off, then RTS on for 100 ms. The port is
  raw, without echo, ignoring modem lines (`CLOCAL`) and leaving them up on
  close (no `HUPCL`).
- On a socket, holding reset does nothing. After draining the waiting bytes,
  the host writes `SIM-RESET`, and the server restarts and writes a line
  starting with `rst:0x`.
- On a serial port, the host program takes an exclusive `flock` on the device
  node before it changes anything on the port, matching `espflash` and
  `just console`, and the recipes check that the lock is free. A socket takes no
  lock: its server admits one client with `SIM-HELLO` and refuses others with
  `SIM-BUSY`.

### The simulator

- `tender-fw-sim` (`platforms/sim`) stands in for the board on the host, for
  mutinynet or regtest, never mainnet. It speaks the protocol above with the
  same permissions and the same order of taps, scans and shots, over a socket
  at `remote.sock` in its state directory.
- Before it reads its stored settings or binds the socket, it takes an
  exclusive `flock` on `sim.lock` in that directory. It removes a socket that an
  earlier run left there, and fails on anything else at that path.
- It admits one client with `SIM-HELLO` and answers others `SIM-BUSY`. A client
  that has hung up makes way for the next.
- The exact line `SIM-RESET` restarts the simulated board and never reaches the
  protocol. A line over 512 B is passed on in pieces, and refused as any line
  over 64 B is.
- With `--supervise`, which `--live` implies, the board runs as a child process
  of the simulator. The parent keeps the lock, the socket and the viewer. A
  restart kills the child and waits for it, then reads what it left to the end
  before the boot line. A child that panics or loses its VSS lease aborts and
  is respawned, after 200 ms, 1 s and then 5 s while it keeps failing within
  10 s. A child that exits 2 is not respawned, and the simulator exits 2. A
  child whose parent dies exits.
- `--live` runs the real node (spec 00, Shared runtime). It needs an explicit
  `--network`, never mainnet, and takes its endpoints from the five
  `TENDER_FW_*` variables, validated as for the config partition. `just
  sim-live` passes `.env.local`'s for mutinynet. `just sim-regtest` passes
  `.env.regtest`'s, checked against `.env.local` as `flash-regtest` checks them.
  It keeps freshness records as files (spec 00, Freshness partition) and has no
  480 s boot deadline or restart count, though a 60 s node start timeout writes
  the one-shot `start_to` marker and asks the supervisor to restart the child
  so the detached start is killed before halting cleanly. If `start_to` cannot
  be written, the simulator halts in place (leaving the detached start running
  until exit); if `start_to` cannot be removed on respawn, every respawn halts
  again until the file is removed manually.
- The simulator logs the board's lines that the regtest driver waits for around
  the owner PIN, onboarding, screen sleep and the camera. None holds a PIN, a
  seed word, a network name or a password.
- A restart drops everything held in memory, a partial command included, and
  keeps the stored settings unless it is asked to erase them. A reply due from
  the pass that caused it is written first, then a line starting
  `rst:0x1 (POWERON)`.
- Each line is written whole. At most 1,024 wait to be written, more than a
  shot's frame takes: a full queue drops log lines and later says how many, while replies and frame lines wait for
  room. A boot line is not dropped for want of room. What it writes with no
  client connected is discarded.
- `just guard` fails if the firmware links the simulator.

### Image

- The remote image is the node's binary with the firmware's `remote` feature,
  off by default. The thread, channels, commands, and remote crate are all
  behind `remote`. The `regtest` feature enables `remote`, so there is no bare
  regtest image.
- The configuration names only mutinynet or regtest (spec 00, Config
  partition), and a mapping to any other node or screen network, or one that
  lets the two disagree, fails to compile. So no image with remote control runs
  on mainnet.
- A regtest image halts on a configuration for any other network. This checks
  the label only; the endpoints are checked when the configuration is flashed.
- Remote and regtest images use dedicated recipes and target directories
  (`target/remote` and `target/regtest`), flashing with their own bootloaders
  and setting `CARGO_WORKSPACE_DIR` in their builds so sdkconfig defaults are
  not silently dropped (spec 04, External evidence). `just lint` and `just fix`
  run `cargo clippy` for `remote` and `regtest` in `target/` because clippy
  links no firmware image, so `target/` gets no `remote` or `regtest`
  `tender-fw-esp32p4` binary. Each remote and regtest build verifies that its
  generated sdkconfig retains all defaults (chip revision, PSRAM, rollback);
  fat-LTO `build-remote` and `build-regtest` also pass `just frames`, while
  opt-in `build-regtest-fast` skips `just frames` (spec 00, Boundaries &
  constraints).
- `flash-regtest` and `flash-regtest-fast` clear the five `TENDER_FW_*`
  variables from `.env.local`, validate `.env.regtest` (all five non-empty, no
  trailing `/` on Esplora or RGS URLs), and fail closed if any endpoint
  authority or LSP node id overlaps with `.env.local` (when present) after
  normalising IP literals, case, trailing dots, and default ports (DNS aliases
  are not detected). They write the image before the configuration, so the
  image already on the board never boots on the regtest endpoints. The regtest
  build recipes read no endpoints.
- The image's description names it `tender-fw-remote` (mutinynet) or
  `tender-fw-regtest-remote` (regtest). The updater accepts only `tender-fw-node`
  (spec 04, Behaviour), refusing both even if signed.
- `just guard` fails if the default device build enables `remote` or `regtest`
  or links the remote crate, if `--features remote` omits that crate, or if
  `--features regtest` omits `regtest`, `remote`, or that crate.
- The byte string `TENDER-FW-REMOTE` marks every remote and regtest image.
  `just flash`, `just flash-fast`, and `just sign-update` fail if the file they
  are about to use contains `TENDER-FW-REMOTE` (or cannot be read); remote and
  regtest builds fail if their image lacks it.

### Console observability and faucet safety

- For send-path observability without leaking QR contents, the node logs
  redacted send lines:
  - `send parse ok: amount=<N|none> msat`
  - `send parse ok: lnurl min=<MIN> max=<MAX> msat`
  - `send parse refused: <variant>`
  - `send lnurl resolve refused (<tag>) for ticket <T>`
  - `send lnurl resolve for superseded ticket <T> discarded`
  - `send lnurl prepare ok: amount=<N> msat max_fee=<F> msat clamped=<bool>`
  - `send lnurl prepare refused (<tag>) for ticket <T>`
  - `send lnurl prepare for superseded ticket <T> discarded`
  - `send prepare refused: <variant> for ticket <T>`
  - `bolt11 send-all ok: amount=<N> msat max_fee=<F> msat for ticket <T>`
  - `bolt11 send-all refused: <variant> for ticket <T>`
  - `bolt11 send-all for superseded ticket <T> discarded`
  - `send attempt: amount=<N> msat max_fee=<F> msat`
  - `send succeeded: amount=<N> msat fee=<F|unknown> msat`
  - `send refused: <variant> retryable=<bool>`
  - `send failed: reason=<variant|none>`
- On-chain sends add these, none holding the scanned text or the address:
  - `onchain parse ok: asked=<N|none> sat`
  - `onchain preflight ok: <normal|custom>=<R sat/vB> for ticket <T>`
  - `onchain preflight refused: <variant> (<raw>) for ticket <T>` (or
    `<Stale|InvalidAmount|InvalidRate> for ticket <T>` on early checks)
  - `onchain send attempt: amount=<all|N sat> rate=<R sat/vB>
    below_estimate=<bool> dup=<refuse|allow>`
  - `onchain send negotiating`
  - `onchain send confirming: amount=<N|unknown> sat fee=<F|unknown> sat
    txid=<txid>`
  - `onchain send refused: <variant> retryable=<bool>`
  - `onchain send failed: reason=<variant>`
  - `bump-onchain rate=<R sat/vB>`
  - `onchain bump negotiating`
  - `onchain-bumped txid=<txid> fee_msat=<F|unknown>`
  - `onchain-bump-confirmed txid=<txid>`
  - `bump refused: <variant> [(<raw>) | reason=<variant>] retryable=<bool>`
- Auto-sweep logs redacted lifecycle lines, none holding the saved target,
  service host, or service-controlled text:
  - `auto-sweep: resolve ok`
  - `auto-sweep: resolve refused (<tag>)`
  - `auto-sweep: handed over (<N> msat)`
  - `auto-sweep: succeeded (<N> msat)`
  - `auto-sweep: send refused (<tag>)`
  - `auto-sweep: payment failed while following`
  - `auto-sweep: reconciled succeeded (<N> msat)` / `auto-sweep: reconciled failed`
- Automated mutinynet faucet tests pay an invoice only after verifying both
  that the shot's QR decodes to `bitcoin:?lightning=` plus the uppercased
  invoice logged since the tap and that the console logged the invoice as
  recorded (spec 01). Before requesting payment via LNURL-withdraw (LUD-03),
  the script persists the payment hash (refusing duplicates), enforces per-pay
  and per-run caps, refuses offers naming another host, and follows no
  redirects. Only `ERROR` with a no-route reason fails its case and continues
  the run; any other non-`OK` answer, missing answer, `OK` without arrival, or
  arrival without `OK` stops the run for manual settlement.

## Failure modes

- **A command is damaged or cut:** the board answers `error`, and nothing is
  tapped. If the line feed is lost too, no answer comes; the deadline passes
  and the host's resync ends it.
- **An answer is lost:** the host cannot tell whether the tap was taken. The
  command fails, and the script inspects the screen before continuing.
- **A shot is cut or garbled:** the decoder names why (spec 01), nothing is
  saved, and the script may request another shot under a new id.
- **The board resets:** the active command fails and the host reports the
  reset. The node recovers as after any reset (spec 00).
- **The panel fails, or never started:** every command answers `stopped`
  (including one in flight), and the node runs on.
- **An answer arrives after its deadline:** its id is retired, so the host
  ignores it.
- **A resync is lost** (e.g. sent to a booting board): the host treats the next
  `error` as the resync's answer, so a refused command fails at its deadline.
  A command's own answer ends the miscount.
- **Touch reads fail:** taps are still answered per Order. A finger last read
  on the panel makes taps `busy` until a read succeeds; with no touch
  controller there is never a finger.
- **The host dies:** the board reads nothing and the node runs on. A remote
  press includes both samples, so no press is left down.
- **The port is opened with echo on:** each reply bounces back as a bad line
  and is answered again until echo is turned off. No board reply is a valid
  command, so nothing is tapped.
- **A socket refuses or garbles the handshake:** the host sends nothing and
  exits 2, naming the socket and what came.
- **The simulator's client stops reading:** a write that makes no progress for
  5 s disconnects it, and what waited for it is discarded.
- **Two simulators on one state directory:** the second exits 2, naming the lock
  file.
- **One test seed on a live simulator and a board at once:** both claim one VSS
  store, whose lease only one holds (spec 00, Store lease and freshness).
- **The faucet's answer is lost:** either the faucet still holds the funds or
  the node received them; the console and balance show which. Nothing is owed
  either way, and the persisted payment hash prevents re-paying.
- **The board resets with an invoice paid:** as spec 01 for any invoice.

## Boundaries & constraints

Owns: the wire protocol, both permissions, the remote thread, the host program,
the simulator's socket, and the remote/regtest image recipes and isolation
checks.

Does not own: frame encoding, touch rules and the UI loop (spec 01), screens
(specs 01 to 03), or update signing (spec 04).

Assumes: whoever holds the USB port can already flash any image and read NVS
(spec 04), so permissions are not a defence against a USB attacker. A port
holder may inspect and drive everything the two permissions allow (balances,
invoices, activity history, network names, Wi-Fi scans, and sends and PIN
changes on mutinynet or regtest, and on regtest seed words, Wi-Fi passwords and
the setup and seed flows); permissions keep update actions and capture of the
live camera viewfinder withheld on every network, and the rest of those off
regtest, while
release-image isolation (`just guard`, `TENDER-FW-REMOTE` mark, updater
`tender-fw-node` check, and compile-time network check) ensures remote control
never ships in a release or mainnet image. Remote control does not test the
touch controller, the physical panel, phone QR readability, or the normal
image's exact thread/memory layout.

Constraints:
- The UART FIFO holds 128 bytes and nothing reads it during a dump, so at most
  one command of at most 64 bytes (half the FIFO) may be in flight.
- The remote thread starts with the UI thread (so early boot halts can be
  captured), with a 16 KiB PSRAM stack (calls no flash API; default stack would
  be 256 KiB, spec 00) at priority 4 (below UI priority 5).
- The remote thread sleeps 10 ms (`TICK`, 10 ticks at `CONFIG_FREERTOS_HZ = 1000`)
  when nothing is available to read and yields 10 ms once 250 ms has elapsed
  during output or continuous input, so neither a dump nor an input flood
  starves the idle task past the 5 s task watchdog (spec 00) while avoiding
  per-line idle gaps during a shot.
- A shot copies into a single 307,200 B PSRAM buffer allocated at startup and
  owned by the remote thread until the dump finishes, preventing overwrites.
- Shot transfer time is driven by UART throughput at 11,520 char/s, since a
  10 ms yield after 250 ms of output adds little beyond the 11.1 ms drain of the
  128-byte TX FIFO: computed 1.4 s (status), 2.6 s (amount), and 6.4 s (invoice)
  near the wire floor.

## External evidence

### ESP-IDF v5.5.6

- **Console UART stdin/stdout:** with no UART driver installed, `stdin` reads
  from the 128-byte FIFO and returns `EWOULDBLOCK` when empty regardless of
  `O_NONBLOCK`; writes spin until each byte enters the FIFO under a per-write
  UART lock. `CONFIG_NEWLIB_STDIN_LINE_ENDING_CR` maps CR to LF, so CRLF yields
  an extra empty line. FreeRTOS tick is 1 ms (`CONFIG_FREERTOS_HZ = 1000`) and a
  1-tick `usleep` can take up to 2 ticks. Checked 2026-12-30: ESP-IDF v5.5.6
  `components/newlib/src/newlib_init.c`, `components/esp_vfs_console/vfs_console.c`,
  `components/esp_driver_uart/src/uart_vfs.c`,
  `components/soc/esp32p4/include/soc/soc_caps.h:738`,
  `components/newlib/src/time.c`, and build `sdkconfig`.

### esp-idf-svc 0.53.0 and ESP-Hosted 1.4

- `EspLogger` writes one log line across several `fwrite` calls under its
  stream lock, not the UART lock, so another write can interleave inside a log
  line. Checked 2026-12-23: `esp-idf-svc` 0.53.0 `src/log.rs`.
- The firmware image is built at info log level (`CONFIG_LOG_MAXIMUM_LEVEL`
  and `platforms/esp32p4/Cargo.toml` `release_max_level_info`); at info level,
  neither ESP-Hosted (`host/drivers/rpc/wrap/rpc_wrap.c:430`,
  `host/drivers/rpc/core/rpc_rsp.c:77`) nor `esp-idf-svc` (`src/wifi.rs:791`)
  logs SSIDs (debug/verbose only). Checked 2026-12-23.

### ldk-node 5bad9b7 and Tender 1efadb0

- `ldk-node` logs `"Invoice created:"` or `"JIT-channel invoice created:"`, and
  Tender encodes the QR as `bitcoin:?lightning=` plus the uppercased invoice.
  Checked 2026-12-23: `ldk-node` `5bad9b7` `src/payment/bolt11.rs:125`,
  `src/liquidity/client/lsps2/mod.rs:472`, `:587`; Tender `1efadb0`
  `crates/core/src/invoice.rs` (`receive_qr`).

### espflash 4.7.0 and serialport 4.10.1

- `reset_after_flash` resets a USB-bridge board into the app by turning RTS on
  for 100 ms; DTR is already off from the `ClassicReset` into the bootloader
  before it (produces `rst:0x1 (POWERON)` on the board). Opening the port with
  `CLOCAL` set and `HUPCL` clear does not reset the board, though the first
  line after open can arrive damaged. Checked 2026-12-23: `espflash` 4.7.0
  `espflash/src/connection/reset.rs` and hardware serial check.
- `espflash` opens serial ports with `TIOCEXCL` and `flock(LOCK_EX | LOCK_NB)`,
  failing if another process holds either. Checked 2026-12-23: `serialport`
  4.10.1 `src/posix/tty.rs`.

### mutinynet-faucet-rs 1481319

- Pays before answering `/api/lnurlw/callback`. Permanent LND failure returns
  `ERROR` with `Payment failed: <PaymentFailureReason>` (e.g.
  `FailureReasonNoRoute`); transport errors leave payment state ambiguous.
  Checked 2026-12-23: `MutinyWallet/mutinynet-faucet-rs` `1481319`
  `src/main.rs` (`lnurlw_callback_handler`), `src/lightning.rs`
  (`pay_lightning`).

## Open questions

- **Remote thread stack headroom:** the periodic least-free-stack log (spec 00,
  Behaviour) does not include the remote thread's 16 KiB PSRAM stack, so its
  high-water mark during a shot dump is unmeasured on the board. Settled by
  adding the remote thread to that log and reading it after a shot.
