## Project
Tender firmware: a Lightning node on an ESP32-P4, in Rust. std on ESP-IDF through
esp-idf-svc, Wi-Fi through the board's ESP32-C6 over ESP-Hosted, Lightning
from LDK. NixOS-native.

**Tender firmware is open source, under MIT OR Apache-2.0.** Everything committed is
public and permanent: code, specs, commit messages and their history.
- Nothing that identifies a person or a machine goes in: no secrets or Wi-Fi
  credentials, home paths, MAC addresses or serial numbers, and no names of
  private projects, hosts or tooling.
- A reader must be able to follow every reason from the repo and the public
  sources it cites. A pointer to something they cannot open is not a reason.
- Code from elsewhere enters only under a license compatible with both, and
  its commit names the source.

`specs/` is the design documentation, one spec per mechanism, following
`specs/template.md`, mechanisms only. `PLAN.md` (what ships next) and
`FUTURE.md` (what was deferred) sit at the root because they are not specs and
decay on purpose. Neither is in git: ticking a step or rewriting them
is an edit, never a commit, and they live only in the main checkout: a session in
a worktree edits them there by path. A reason that must outlast the plan goes in
the spec it changes.
Start at `specs/00-overview.md`, and read the owning spec before changing code
it describes.

**The code is intentionally behind the specs.** A spec describes the whole
mechanism; the code implements only what the current milestone's path calls.
Shapes the spec describes but the path does not need wait in `FUTURE.md`.
Never implement a spec section because the code lacks it.

## Targets
Two targets, one workspace.
- **Host** (`x86_64-unknown-linux-gnu`): the pure core and all its tests, and
  `crates/ui-png`, which writes the UI's frames as PNG files, and
  `platforms/sim`. The core must also build for the device. It may use std, as
  the device has it: its purity is the code's organisation, not a compiler
  setting.
- **Device** (`riscv32imafc-esp-espidf`, the P4's HP cores): the firmware
  crate, the thin shell, std on ESP-IDF. It never runs on the host and holds no
  logic worth a test.

`crates/` holds code that runs on any platform, `crates/runtime` among it: the
node's loop, which the firmware and the simulator both run over `tender-node`.
`platforms/<chip>/` holds the firmware for one chip (`platforms/esp32p4/` is the
only one). `platforms/sim/` is the exception, a host program that runs the
screens and remote control over a made-up node, or with `--live` over the real
node on mutinynet or regtest (specs 01 and 05). The firmware never links it.

The board's P4 is chip revision v1.3. An image runs on v1.x or v3.x, never
both. ESP-IDF v5.5.6, like v6.0, builds v3.x images by default: a v1.x image
needs `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y` in its sdkconfig, and a minimum
revision of v0.1 or v1.0 keeps the flash at 80 MHz, which v0.0 caps at 40 MHz.

An agent reaches the board only through a serial port its session can open.
Behaviour that only the device shows goes in the plan as manual verification
steps for the maintainer: the recipe to run and the output to expect.

## Commands
`just` lists all recipes. `just pre-commit` is the fast offline commit gate
(run by `.githooks/pre-commit`), and `just check` is the full validation gate
before review or merging (adds devShell evaluation and the network `just audit`).
LDK comes from a fork pinned by Tender (`tender-node` and its vendored
`tender-ldk-engine`) by rev, never by branch, as the fork's branches move for
its other users. To change a fork, push to it and move the rev. Root
`[patch.crates-io]` `lightning` and `lightning-invoice` entries follow Tender's
`rust-lightning` rev.
Use `nix develop -c "command"` if not already in the dev shell.
Use the recipes for everything that is or should be one: building, checking,
testing, linting, flashing, monitoring. They are the single source of truth for
targets, features and flags, and remembered invocations go stale, so DO NOT run
`cargo` for those, and run `espflash` only through a recipe. If a common
workflow has no recipe, add one. A one-off `cargo` command outside them is
fine, such as `cargo tree` to inspect the dependency graph or `cargo update -p
<crate>` to move one dependency.

## Guidelines
- **Durable before visible.** State that a message depends on is durable in
  the node's store, acknowledged by the VSS server, before the message leaves
  the device. A reset can come at any instruction; a node that forgets what it
  signed loses funds.
- **Bounded by construction.** Memory is finite and peers are adversarial.
  Every buffer, queue and collection fed from outside has a named limit, and
  reaching it is an error variant, never a panic, an abort or a silent drop.
- **Secrets stay in.** Key material never reaches a log, a panic message, a
  `Debug` impl or the serial console.
- **Only the maintainer burns eFuses.** An eFuse write cannot be undone, and a
  wrong one can lock the board to a key or brick it. No agent or recipe runs
  `espefuse` write commands, writes firmware that calls ESP-IDF's eFuse write
  API, or flashes an image whose sdkconfig enables secure boot or flash
  encryption, since its bootloader burns eFuses on first boot. Such steps go
  in the plan as manual steps for the maintainer.
- **The specs are contracts.** When code contradicts `specs/`, fix the spec.
  Stale docs are worse than no docs. Code that
  implements less than its spec is not divergent.
- **Specs describe behaviour, never progress.** No spec carries an
  implementation status. Every module names the spec it implements in a
  `//!` doc comment on its first line, `//! Spec NN` or
  `//! Specs NN, NN and NN` followed by a comma or a colon, which
  `just guard` checks; whether a rule holds is answered by a test named
  after it.
- **Spec structure and evidence placement.** Specs follow `specs/template.md`
  with UK spelling and sentence-case headings: `Motivation` (including
  `Rejected:`), `Behaviour` (observable rules, transitions, and invariants,
  without field-by-field copies of typed code), `Failure modes`, `Boundaries &
  constraints`, `External evidence`, and optional `Open questions` (omitted
  when empty). Split evidence by owner:
  - *Spec `External evidence`:* external and third-party pinned facts code
    cannot show (hardware schematics and datasheets, pinned upstream or fork
    internals, protocol quotes, crate licence audits), grouped under
    `### <dependency>` headings with date checked and primary source, and
    overwritten in place when pins bump (no date-grouped diaries).
  - *1-line code comments:* line-specific hazards right beside the constant or
    call.
  - *Commit messages:* dated verification runs, live hardware measurements,
    stack-frame or security numbers, and Chesterton's Fence rationale.
  - *Delete:* prose summaries of our own tests, scripts, and internal modules;
    move genuine untested gaps to `Open questions` or `Failure modes`.
- **Verify protocol facts with the `bkb` MCP tool.** BIPs, BOLTs and bLIPs in
  full text. Look up any Lightning or Bitcoin claim there before relying on it,
  and quote the spec text with its section in `External evidence`. `bkb` is an
  optional local index of those public documents: readers can verify a quote
  directly against the public BIPs (https://github.com/bitcoin/bips), BOLTs
  (https://github.com/lightning/bolts) and bLIPs
  (https://github.com/lightning/blips) repositories.
- **Money is integers.** Millisatoshis or satoshis, the unit in the type. No
  floats anywhere in the money path.
- **Layering with Tender.** Shared protocol, fee, parse, follow, and error logic
  lands in `sats-accepted/tender` first, never re-implemented in firmware. Pure
  host-tested crates (`crates/boot`) depend directly on `tender-core`; effectful
  runtime code (`crates/runtime`) uses `tender-node`; `crates/ui` and
  `crates/ui-png` keep zero `bitcoin` or `tender-core` runtime dependencies. Do
  not add 1:1 `Raw*` mirror enums of `tender-core` types in `crates/boot`, and
  never parse `.code()` strings when a typed `tender-core` enum exists. Any
  intentionally mirrored type or formula in `crates/ui` is pinned by a
  `tender-core` `dev-dependency` `proptest` oracle so drift fails `just test`.
- **Rust error conventions.** Keep rich causes as `#[source]`, use
  `#[error(transparent)]` + `#[from]` only for complete internal errors, and
  never `#[from]` a foreign type whose meaning depends on where it occurs.

## Style
- Rust 2024 edition, on the nightly pinned in `flake.nix`. Nightly is there
  only to build std for the device and to record its stack frames (spec 00):
  no `#![feature]`, so the project can move to stable once the target ships a
  prebuilt std and rustc records frames on stable
- `unsafe` is forbidden in the core. In the firmware it is denied, allowed only
  at an ESP-IDF call esp-idf-svc does not wrap, with a `// SAFETY:` line
- Functional: iterators, combinators, folds over mutable loops
- Use the newtype pattern generously
- Static dispatch over trait objects
- Implement `core` traits (`FromStr`, `From`, `Display`) over ad-hoc methods
- Enum variants and match arms in alphabetical order
- Lint exceptions use `#[expect(lint, reason = "...")]`, which for `unsafe`
  code is `unsafe_code` with its `// SAFETY:` line, workspace `[lints]`, or
  `clippy.toml`'s allowances in tests; `#[allow]` is denied, and any other
  exception is a decision in the owning spec
- A recipe's comment line in the justfile (shown by `just --list`) is its doc
  comment
