# Spec 05: Remote control

## Motivation

Some behaviour shows only on the board: an invoice from the real LSP, its code
on the panel's own frame, a payment that arrives, and a halt with an invoice on
the screen. To test the receive path, you tap through it. Each run needed a
person at the board to tap and to say what the screen showed. With remote
control, a computer on the board's USB port does both. The receive tests then
run without hands, a script can repeat them, and an agent can run them.

A node image built for this purpose, the remote image, reads taps and requests
for the screen from the console, and a host program sends them. It is a tool for
tests. It builds only for mutinynet or regtest, never mainnet.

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
node, and espflash locks that node already (Evidence).

## Behavior

### Protocol

- The host sends one command per line, at most 64 bytes with its line feed:
  `<id> tap <x> <y> <crc>`, `<id> shot <crc>`, `<id> scan+ <chunk> <crc>`, or
  `<id> scan <crc>`. The id is a decimal number of 64 bits. The point is in
  panel coordinates. The CRC-32, eight lowercase hex digits, covers the line up
  to the space before it. A digit lost on the way fails the checksum and never
  taps somewhere else.
- A scanned QR payload goes in two single-purpose verbs, so that each wire line
  stays at most 64 bytes (half the 128 B UART FIFO):
  - `<id> scan+ <chunk> <crc>` appends 1 to 24 printable non-whitespace ASCII
    bytes (`0x21..=0x7E`, covering BOLT 11, BIP 321 percent-encoded URIs,
    BOLT 12, and LNURL) to the board's staging buffer (`SCAN_TEXT_MAX =
    2048` B; worst-case wire line 61 B) and replies `EMLIT-REMOTE <id> ok`.
    If the buffer would exceed 2,048 B, the board clears it and replies with
    the existing id-less error form `EMLIT-REMOTE - error length <length>`,
    where `<length>` is the command line's bytes without its line feed.
  - `<id> scan <crc>` finalizes a non-empty staging buffer, clears it, and
    sends the assembled text to the UI as a scanned QR. It replies
    `EMLIT-REMOTE <id> ok` (or `withheld`, `no-frame`, or `stopped`). An empty
    staging buffer replies with the existing id-less error form
    `EMLIT-REMOTE - error syntax <length>`, where `<length>` is the command
    line's bytes without its line feed.
  - Any command other than `scan+` or `scan`, any bad line (`error`), or any
    resync (`?`) clears the staging buffer.
  - The UI accepts `scan` only on the camera scan screen on mutinynet or
    regtest. It answers `withheld` elsewhere (`no-frame` before the first
    frame, `stopped` if the UI stopped). On acceptance, it signals camera stop
    without blocking, submits the text to the parse flow (spec 01), and
    answers `ok`.
  - Scan chunks and assembled text are wrapped in redacting types, so `Debug`
    output never prints raw QR contents.
- The board answers each command with one line, `EMLIT-REMOTE <id>` and one of:
  - `ok`: one of the following happened:
    - The press and the release were taken as a finger's would be, and the
      redraw they caused, if any, was shown.
    - The whole shot was sent.
    - A `scan+` chunk was appended to the staging buffer.
    - A finalized `scan` was accepted on the camera screen.

    A press that lands on nothing is `ok` too. A shot or the console says what a
    tap did.
  - `withheld`: the permissions refuse the command.
  - `busy`: a finger is on the panel, or landed during the press.
  - `no-frame`: nothing has been shown yet, so there is no screen to tap
    either.
  - `stopped`: the UI is not running, or stopped before it answered.
- A line that is not a command is answered `EMLIT-REMOTE - error <cause>
  <length>`. The cause is one of `checksum`, `length`, `point` and `syntax`. The
  length is the line's bytes without its line feed. The answer never repeats
  the line.
  - An overlong line is dropped up to its line feed and answered once.
  - A line with no space, or that is not UTF-8, is `syntax`.
  - Any other line within the limit whose last field is not the CRC-32 of what
    precedes it is `checksum`, whatever its words.
  - The same form also answers `scan+` staging-buffer overflow (`length`) and
    `scan` on an empty staging buffer (`syntax`). The host therefore matches
    them with its existing refusal handling, without a new reply form.
  - An empty line is passed over.
- A shot is spec 01's dump of the frame, named `shot-<id>`, then `ok`.
- A screen that is asleep (spec 01, Screen sleep) takes commands as follows:
  - A tap that the permissions allow wakes the screen and is swallowed, as a
    finger's wake is. It taps nothing and is answered `ok`.
  - A withheld tap is answered `withheld`, and the screen stays asleep.
  - A shot draws the current model and returns that frame, without lighting the
    panel or sending it anything.
- One command is out at a time. The host sends the next command only after the
  last one is answered or its deadline has passed.
- Every line of the board's is one write, so it is never cut, but it can land
  inside a log line. The host finds `EMLIT-REMOTE` and `EMLIT-FRAME` at any
  column, takes that line out, and joins the log line around it.

### Permissions

- **Capture** depends on the screen last shown. These can be captured:
  - the running status, menu, amount, receive and invoice screens
  - Update's screen
  - a fee's explanation
  - the network list opened from the menu screen
  - the activity screen and the send screens (`Parsing`, `SendAmount`,
    `Confirm`, `Sending`, `Sent`, `SendFailed`, and `CameraFailed`) on
    mutinynet and regtest
  - a halt

  The `Camera` screen is withheld from capture, so that a shot never dumps a
  live viewfinder over UART.
- **Act** is scoped by the current screen and by what the point lands on. These
  are allowed:
  - on the running status screen: `Receive`, `Settings` (the menu icon), and
    `Send`
  - on the menu screen: `Back`, `Activity` and `Wi-Fi`
  - on the amount screen: the keypad, `Address`, `Invoice`, and `Back`
  - on the receive screen: `Back`
  - on the invoice screen: `Back` and a fee's rows
  - on a fee's explanation: `Back to code`
  - on the network list opened from the menu screen: `Back`, `More`, and `Scan`
  - on the activity screen, on mutinynet and regtest: `Back`, `Prev`, `Next`, a
    row and the time toggle
  - on the send screens (`Camera`, `Parsing`, `SendAmount`, `Confirm`,
    `Sending`, `Sent`, `SendFailed`, and `CameraFailed`), on mutinynet and
    regtest: `Back`, `Cancel`, `Next`, `Pay`, `ScanAgain`, `TryAgain`, and the
    amount keypad keys (`Key::Char(_)` and `Key::Backspace`)

  A point that lands on nothing is allowed on open screens. `Cancel` and `Next`
  stay strictly withheld on all setup, seed setup, and update screens.
- The network list is open while it scans, lists and has failed, so that a
  script can try a scan on a running node. Nothing on the way stores anything:
  Wi-Fi and Scan ask for a scan, More and Back ask for nothing, and the running
  node stores a network only on Join, past a choice on the list. A scan while
  the link is down stops the pending rejoin, which is asked for again after the
  scan. A script that keeps scanning can therefore keep the node offline.
- Everything else is withheld:
  - choosing a network or Other network
  - the name and password screens, and what follows Join
  - setup opened by the boot
  - all of seed setup
  - a boot step
  - capture of the live camera viewfinder
  - `Update` on the menu screen
  - every tap on Update's screen
  - a halt's buttons
- These are the reasons:
  - A choice leads to Join, which stores, past a password screen.
  - Setup opened by the boot can start on the password screen, with the stored
    password filled in.
  - Seed setup shows the words, and a tap there can store a seed.
  - Update erases `otadata` and leaves the node's image, and with it remote
    control, for the updater.
  - A halt's Wi-Fi button stores a request for setup at the next boot.
- Both permissions are exhaustive matches that name every network, phase,
  screen, view of setup, state of its list, button, and kind of key. The
  networks are mutinynet and regtest, with no catch-all, so a future mainnet
  variant fails to compile until someone decides it.
- A halt's error is on the console already, because the firmware logs what it
  shows. Capturing it therefore gives the host nothing new. All the screen can
  add is why a person's request for setup or for an update failed, in ESP-IDF's
  words.
- The remote image's console names no Wi-Fi network in text (spec 02), because
  the host keeps the console in a file. A shot of the network list is the
  exception: the names are in its picture, both in the dump that the file keeps
  and in the PNG.

### Order

- The UI's thread decides and copies. The remote thread reads, parses, encodes
  and writes. The UI's thread never writes to the port, because a write waits
  for the wire. Each of its passes takes at most one command.
- A shot of a lit screen is authorised on the model last shown and copies the
  frame last sent. Both happen together, and only after the panel took that
  frame. The current model can already be open while the panel still holds a
  password, and the frame being drawn holds stale pixels.
- A shot of a sleeping screen is authorised on the current model and copies the
  frame drawn from that model.
- A tap is one sample down and one up, through the same touch rules as a
  finger's. It is authorised against the current model at both samples. A change
  between them that leaves the point on a withheld screen or target therefore
  withholds the tap. A tap that wakes the screen is neither sample.
- A finger wins. A finger that lands during a remote press cancels the press,
  and the finger's own press starts afresh. Cancelling resets the touch and
  never feeds a release, which could tap. No tap is taken on the sample that
  lifts the finger. The tap waits for the next sample.
- A failed touch read is never taken as a lift, which could tap. The finger is
  taken to be where it was last read. If that was off the panel, a tap goes on
  without the finger, its release included. If it was on the panel, a tap is
  `busy`.
- `withheld` is answered before `busy`.
- The remote thread keeps the id of the command it waits on. A UI that stops
  mid-press therefore still gets that tap answered, as `stopped`.

### The host program

- One process per run owns the port. It reads all the time and appends what it
  reads to a log file. It takes its steps from stdin, from a script or a
  program, one per line (host-only `SCRIPT_LINE_MAX = 2096` bytes):
  `tap <x> <y>`, `shot <png>`, `scan <text>`,
  `wait <seconds> <from|-> <text>` and `reset`. An empty line or a `#` comment
  is not a step. A last line without its line feed is refused as cut, because a
  cut `tap 240 445` reads as a tap elsewhere.
- The host executes `scan <text>` as a sequence of `scan+` chunks (at most
  24 bytes each) followed by `scan`, and gives each chunk its own 5 s
  deadline. On the first chunk not answered `ok`, the host stops immediately,
  fails the step, and never sends the final `scan`.
- Each step writes one line on stdout: `ok` or `failed`, with where the log
  stood, how long the step took, and what it found or why it failed. The host
  reads the next step only then. A failed step does not end the run, so the
  script can look before it goes on. The run exits 1 if any step failed, and 2
  when it cannot go on, for example when the port closes.
- Ids start from the clock in milliseconds and count up, so no id repeats,
  across runs either. The host compares an answer's id with the command's id as
  numbers, because the board drops leading zeros.
- A resync is `?` and a line feed, and a run sends one first. The `?` spoils
  whatever the board still holds. Even a whole command that lost only its line
  feed then fails its checksum and never taps. An empty line would let it tap.
  The host passes over the `error` that the board answers to a resync.
- The board answers lines in order. An `error` that arrives with no resync
  unanswered is therefore the command's, and fails the command.
- Every step has a deadline: 5 s for a tap, 5 s for each `scan+` chunk and
  the final `scan`, 30 s for a shot, 5 s for a reset, and a wait's own.
  When the deadline passes, or the board resets, the id is retired, what was
  read of its answer is dropped, and the command is never sent again, because
  the tap may have been taken. A resync follows a reset, and it follows a passed
  deadline of anything that went to the board.
- A shot counts only if its frame decodes, its checksum matches, its name is
  the command's, and its `ok` follows. The host saves it as a PNG and reports
  the text of the QR code on it.
- A line counts for a step only if it began after the step's command went out,
  whether it is a log line, an answer, a dump's line or the boot ROM's. If any
  of the line was read by then, none of the line counts.
- A wait looks for a log line that holds its text, from a byte of the log or,
  with `-`, among the lines that began after the last tap, shot, scan or reset
  went out. After a `reset` step that saw the boot ROM's line, `-` starts at
  that line. The board's own lines are not log lines.
- The program reads everything that waits on the port before each step. For a
  `reset`, it reads again while it holds the board, and the reset command goes
  out as the program lets the board go. The program cannot tell apart what is
  still on the wire by then, or a line that the board logs before it acts on a
  command. A script matches on what only the new action can produce, such as an
  invoice's hash or a new id, never on order alone.
- The host sees a reset, asked for or not, by the boot ROM's line, which starts
  `rst:0x`. It matches the start of the line because the firmware's own lines
  can end a word in `rst:`. A reset fails the step under way, except the reset
  that asked for it and a wait whose text is on that line.
- To reset the board, the program turns DTR off, then RTS on for 100 ms.
- The port is raw and without echo. Its modem lines are ignored and left up at
  the close.
- One holder at a time has the port, by an exclusive `flock` on its device node.
  The host program takes the lock before it changes anything. espflash takes the
  same lock when it opens the port, so a recipe that runs espflash only checks
  first that the lock is free, to say that the port is held. `just console`
  holds the lock while it reads.

### Image

- The remote image is the node's binary with the firmware's `remote` feature,
  which is off by default. The thread, the channels, the commands and their
  crate are all behind the feature. The `regtest` feature enables `remote`, so
  there is no bare regtest image.
- Any `(node, screen)` network pair other than mutinynet or regtest does not
  compile. Mainnet therefore never builds with remote control, and the node and
  screen cannot disagree.
- Remote and regtest images have their own recipes and target directories
  (`target/remote` and `target/regtest`), and each is flashed with the
  bootloader from its own directory. Their builds and lints set
  `CARGO_WORKSPACE_DIR`. Without it, the build drops the sdkconfig defaults
  without saying so (spec 04, Evidence). Each build fails unless the sdkconfig
  it made holds every one of the defaults, the chip revision, PSRAM and rollback
  included, and unless `just frames` passes on its ELF.
- `build-regtest` does the following:
  - clears the five `EMLIT_*` variables loaded from `.env.local`
  - validates `.env.regtest` with `scripts/regtest-env.sh`
  - exports the variables for the build

  The validation requires all five variables to be non-empty, and no trailing
  `/` on the Esplora or RGS URL. A fail-closed check refuses any endpoint
  authority or LSP node id that overlaps with `.env.local`, when that file is
  present. It compares authorities as written after it normalizes IP literals,
  case, trailing dots and default ports, so it does not detect DNS aliases.
- The image's description names it `emlit-remote` on mutinynet and
  `emlit-regtest-remote` on regtest. The updater installs only `emlit-node`
  (spec 04, Images), so it refuses either image even if signed.
- `just guard` fails in any of these cases:
  - The firmware's default build for the device enables `remote` or `regtest`,
    or links the remote crate.
  - `--features remote` does not link that crate.
  - `--features regtest` does not enable both `regtest` and `remote` and link
    that crate.
- The bytes `EMLIT-REMOTE` mark every remote and regtest image. `just flash`
  and `just sign-update` fail if the very file they are about to use holds
  those bytes, an image handed to `just sign-update` included. The remote and
  regtest builds fail if their image does not hold them, which shows that the
  check can find them. A check that cannot read the file fails.

### The receive test

- The script taps to an invoice and reads the code off a shot. It pays only if
  both of these are true:
  - The code's text is `bitcoin:?lightning=` and the invoice that ldk-node
    logged since the tap, in uppercase.
  - The console has the node's line that this invoice is recorded (spec 01).
- It writes the payment hash to a file before it asks the faucet to pay, and
  never asks for a hash that is already there. One payment and one run are each
  capped. The faucet is mutinynet's, by LNURL-withdraw (LUD-03). The script
  refuses an offer that names another server for the invoice, and follows no
  redirect.
- `ERROR` with a no-route reason fails its case and the run goes on, because no
  payment left. Any other answer but `OK`, no answer, an `OK` with no payment
  after it, and a payment that arrives without an `OK` stop the run. A person
  settles it.
- The test has these cases:
  - The receive screen's code is the address that the console logged.
  - An invoice is paid.
  - An invoice is paid after Back.
  - An invoice is paid after a reset.
  - On request, an invoice with an LSP fee is paid.

  A reset ends the following (spec 01), so no `paid` line comes for the invoice
  paid after it. The run ends on the status line's spendable balance grown by
  exactly what was received.
- A `rst:` line that the script did not ask for fails the case. After Back, and
  on the screen after a payment, no code may be left, whether it reads or not.

### Regtest board tests

- `scripts/regtest-board.py` drives the host program against a regtest stack
  that a `REGTEST_*` env file describes. It uses `bitcoin-cli` and
  `ldk-server-cli`. It reads nine required keys: `REGTEST_BITCOIND_RPC`,
  `REGTEST_BITCOIND_RPC_USER`, `REGTEST_BITCOIND_RPC_PASSWORD`,
  `REGTEST_LSP_GRPC`, `REGTEST_LSP_TLS_CERT`, `REGTEST_LSP_MACAROON`,
  `REGTEST_PAYER_GRPC`, `REGTEST_PAYER_TLS_CERT`, and
  `REGTEST_PAYER_MACAROON`.
- `smoke`, `force-close` and `suite` have these preconditions: a fresh wallet, a
  1% JIT opening fee (20,000 msat on 2,000 sat), no client reserve, and a
  `bitcoind` wallet named `harness` (overridable with `--wallet`).
- `smoke` checks a `bcrt` JIT invoice receive, a confirmed on-chain splice-in
  within its fee bound, and that the balance is preserved across a reset.
- `force-close` does the following:
  1. Confirms that the LSP channel has `force_close_spend_delay` 1440.
  2. Triggers an LSP-initiated force-close.
  3. Mines `ANTI_REORG_DELAY` blocks.
  4. Waits for the sweep transaction in the mempool, then confirms it.
  5. Checks that the recovered balance is within the sweep fee bound.
- For observability and send tests, the node logs six redacted send lines on
  the console with no raw QR strings:
  - `send parse ok: amount=<N|none> msat`
  - `send parse refused: <variant>`
  - `send attempt: amount=<N> msat max_fee=<F> msat`
  - `send succeeded: amount=<N> msat fee=<F|unknown> msat`
  - `send refused: <variant> retryable=<bool>`
  - `send failed: reason=<variant|none>`
- `send` (`just regtest-send`) drives the send flow against the regtest stack.
  It verifies these:
  - QR refusals
  - a fixed-amount 500 sat send
  - the unexpired duplicate guard at scan
  - an amountless 300 sat send
  - `AmountOverLimit` at scan

  It checks the redacted console log lines above, LSP payment queries, and
  board spendable balance readings. On each confirm screen it waits for the
  node's `Est. fee` line, fails on `unavailable`, and shots the screen before
  `Pay`. It needs a board with at least 1,000 sat spendable, as `smoke` leaves
  it. The LSP makes its invoices, so each payment goes over the board's own
  channel.
- `activity` (`just regtest-activity`) runs after `smoke` and `send`. It opens
  the activity screen from the menu, needs a first page of at least 3 entries,
  and checks by shot that the time toggle changes the list, that the first row
  opens a detail, and that Back returns to the menu.
- `sleep` (`just regtest-sleep`) waits for the status screen to sleep. It checks
  that a shot does not wake the screen, and that the tap that wakes it opens
  nothing while the next tap does.
- The scripts tap the header bar, which is blank on every screen, after a wait
  that can outlast the screen's timeout, so that the next tap is not swallowed.
- `suite` (`just regtest-suite`) runs `smoke`, `send`, `activity` and
  `force-close` in that order. It stops at the first one that fails, and names
  it.
- Every shot is kept as a PNG in `--shots-dir` (`target/regtest-board`).
- The host tests read the tap points of both scripts and check that each point
  lands on its button or key on the UI core's sample screens.

## Boundaries

Owns: the protocol, both permissions, the remote thread, the host program, and
the remote image's recipes and checks.

Does not own: the frame's encoding, the touch rules and the UI loop (spec 01),
the screens (specs 01 to 03), or signing (spec 04).

Assumes: whoever holds the USB port may do what the act permission allows, and
may see what the capture permission shows, network names included. The act
permission includes scanning for Wi-Fi networks and driving sends on mutinynet
or regtest. Whoever holds the port can already flash any image and read NVS
(spec 04). Release images exclude the `remote` feature, which `just guard`,
`remote-mark.sh`, and the updater's `emlit-node` image-name check enforce.
`remote` compiles only for mutinynet or regtest, with an exhaustive network
match, so a future mainnet variant fails to compile until someone decides it
explicitly. Open send screens and chunked `scan` on those test networks let
automated board tests exercise real Lightning sends, while seed words, Wi-Fi
passwords, setup and seed flows, and the live camera viewfinder stay withheld.
The permissions are no defence against whoever holds the USB port.

Remote control does not test the touch controller, the panel, or whether a
phone reads the code. A shot is what was sent to the panel, or for a sleeping
screen what would be sent. It also does not test the normal image, which has one
thread and one frame less.

## Failure Modes

- **A command is damaged or cut:** the board answers `error`, and nothing is
  tapped. If the command's line feed is lost too, no answer comes. The deadline
  passes and the host's resync ends it.
- **An answer is lost:** the host cannot tell whether the tap was taken. The
  command fails, and the script looks at the screen before it goes on.
- **A shot is cut or garbled:** the decoder names why (spec 01), nothing is
  saved, and the script may ask for another shot under a new id.
- **The board resets:** the command under way fails and the host says that the
  board reset. The node comes back as after any reset (spec 00).
- **The panel fails, or never started:** every command is answered `stopped`,
  the one under way included, and the node runs on.
- **An answer comes after its deadline:** its id is retired, so the host passes
  over it.
- **A resync is lost,** as one sent to a booting board may be: the host takes
  the next `error` for the resync's answer, so a command that the board refused
  fails at its deadline. A command's own answer ends the miscount.
- **Touch reads fail:** every tap is still answered, as under Order. A finger
  that was on the panel at the last good read makes taps `busy` until a read
  succeeds. With no touch controller there is never a finger.
- **The host dies:** the board reads nothing and the node runs on. A press
  includes both its samples, so no press is left down.
- **The port is opened with echo on:** each answer comes back as a bad line and
  is answered again until echo is off. No line of the board's is a command, so
  nothing is tapped.
- **The faucet's answer is lost:** either the faucet still holds the money or
  the node has received it, and the console and the balance say which. Nothing
  is owed either way. The hash is on file, so no run pays it again.
- **The board resets with an invoice paid:** as spec 01 for any invoice.

## Constraints

- The UART holds 128 bytes and nothing reads it during a dump, so at most one
  command, of at most 64 bytes (half the FIFO), may be on its way.
- The remote thread starts with the UI's thread, so a halt early in the boot can
  be captured. It has these properties:
  - A stack of 16 KiB, because without a set size it would take 256 KiB
    (spec 00).
  - The stack is in PSRAM, because the thread calls no flash API.
  - Priority 4, below the priority 5 of the UI's thread.
- The remote thread sleeps at least a tick when there is nothing to read, after
  each line it writes, and after at most 128 bytes read. Neither a dump nor a
  flood of input therefore keeps an idle task from running for the task
  watchdog's 5 s (spec 00).
- A shot is copied into one buffer of 307,200 B in PSRAM, allocated at the
  start. The remote thread owns the buffer until the dump is written, so no shot
  is copied over one that is being sent.
- An invoice screen takes about 6.4 s to send, an amount screen 2.6 s and the
  running status screen 1.4 s (Evidence), or up to twice that if each line's
  sleep takes a second tick. A running node's invoice has taken 13.2 s.

## Evidence

- stdin is the console UART. With no UART driver installed, a read takes what
  the FIFO holds and returns `EWOULDBLOCK` when it is empty, `O_NONBLOCK` or
  not, so `std::io::stdin` is enough. A write spins until each byte is in the
  FIFO, under a lock held for that one write. The FIFO holds 128 bytes.
  Checked 2026-12-23: ESP-IDF v5.5.6 `components/newlib/src/newlib_init.c`
  (`esp_libc_init_global_stdio`), `components/esp_vfs_console/vfs_console.c`
  (`console_read`), `components/esp_driver_uart/src/uart_vfs.c`
  (`uart_rx_char`, `uart_read`, `uart_tx_char`, `uart_write`),
  `components/soc/esp32p4/include/soc/soc_caps.h:738`.
- stdin turns a carriage return into a line feed, so a line that ends with both
  is followed by an empty one. Checked 2026-12-23: the node build's sdkconfig
  (`CONFIG_NEWLIB_STDIN_LINE_ENDING_CR`).
- The logger writes one log line in several `fwrite` calls under its stream's
  lock, not the UART's lock, so another write can land inside the line. Checked
  2026-12-23: esp-idf-svc 0.53.0 `src/log.rs` (`EspStdout`, `EspLogger::log`).
- A tick is 10 ms, and a sleep of one tick can take two. Checked 2026-12-23: the
  node build's sdkconfig (`CONFIG_FREERTOS_HZ`); ESP-IDF v5.5.6
  `components/newlib/src/time.c` (`usleep`).
- At the info level that the image is built for, only the firmware's own two
  lines name a network. ESP-Hosted's host side logs an SSID only at debug and
  verbose, and esp-idf-svc logs a configuration only at debug. Checked
  2026-12-23: ESP-Hosted 1.4 `host/drivers/rpc/wrap/rpc_wrap.c:430`,
  `host/drivers/rpc/core/rpc_rsp.c:77`; esp-idf-svc 0.53.0 `src/wifi.rs:791`;
  the sdkconfig (`CONFIG_LOG_MAXIMUM_LEVEL`); `platforms/esp32p4/Cargo.toml`.
- The dump times are computed, not measured, from the golden PNGs in the dump's
  format at 11,520 characters a second. The same sum gives 3.2 s for the
  receive screen, which took 3.0 s on the board (spec 01). Computed 2026-12-23.
- ldk-node logs an invoice as "Invoice created:" or "JIT-channel invoice
  created:", and the code's text is `bitcoin:?lightning=` and the invoice in
  uppercase. Checked 2026-12-23: ldk-node 5bad9b7 `src/payment/bolt11.rs:125`,
  `src/liquidity/client/lsps2/mod.rs:472` and `:587`; Tender 1efadb0
  `crates/core/src/invoice.rs` (`receive_qr`).
- For a USB bridge such as the board's, espflash resets into the app by turning
  RTS on for 100 ms. DTR is off from the reset into the bootloader before it.
  Checked 2026-12-23: espflash 4.7.0, the dev shell's,
  `espflash/src/connection/reset.rs` (`reset_after_flash`, `ClassicReset`),
  the same code as in 4.4.0.
- espflash opens a port with `TIOCEXCL` and then
  `flock(LOCK_EX | LOCK_NB)` on it, and fails if another holds either.
  Checked 2026-12-23: serialport 4.10.1, which espflash 4.7.0 builds with, and
  4.9.0, which 4.4.0 does, `src/posix/tty.rs` (`TTYPort::open`).
- mutinynet's faucet pays before it answers `/api/lnurlw/callback`. It answers a
  payment that LND failed for good with `ERROR` and the reason
  `Payment failed: ` and LND's `PaymentFailureReason`, so
  `FailureReasonNoRoute` for no route. It takes a transport error as not
  knowing whether it paid. Checked 2026-12-23: MutinyWallet/mutinynet-faucet-rs
  1481319 `src/main.rs` (`lnurlw_callback_handler`), `src/lightning.rs`
  (`pay_lightning`).
- On the board, shots took 1.6 to 13.2 s, an invoice's shot the longest, and a
  tap was answered in about 0.1 s. Opening the port with `CLOCAL` set and
  `HUPCL` clear did not reset the board, and the first line read after one open
  arrived damaged. Measured 2026-12-23 with a script on the port, not the host
  program.
- In manual remote checks on the board (2026-12-23), the board read commands
  from stdin and answered `ok`, `withheld`, `busy` and `error` with no task
  watchdog trips. That earlier build hit two `main` stack protection faults
  during Wi-Fi scans (fixed separately, spec 02). `just receive-test`
  (2026-12-23, lowest internal heap 114,028 B), `just regtest-smoke` and
  `just regtest-force-close` (2026-12-25) then drove `emlit-remote-host`
  (`just remote`) end-to-end on the board without tripping the task watchdog.
  Opening and closing the port did not reset the board, and `reset` (DTR off,
  RTS on 100 ms) reset the board into the app (`rst:0x1 (POWERON)`).

## Open Questions

- **Remote thread stack headroom:** the periodic least-free-stack log (spec 00,
  Constraints) does not include the remote thread's 16 KiB PSRAM stack, so its
  high-water mark during a shot dump is unmeasured on the board. To settle this,
  add the remote thread to that line and read it after a shot.
