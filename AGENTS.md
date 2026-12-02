## Project
Emlit: a Lightning node on an ESP32-P4, in Rust. std on ESP-IDF through
esp-idf-svc, Wi-Fi through the board's ESP32-C6 over ESP-Hosted, Lightning
from LDK. NixOS-native.

**Emlit is open source, under MIT OR Apache-2.0.** Everything committed is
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
decay on purpose. `PLAN.md` is not in git: ticking a step or rewriting the plan
is an edit, never a commit, and `just wt` links the one file into every
worktree. A reason that must outlast the plan goes in the spec it changes.
Start at `specs/00-overview.md`, and read the owning spec before changing code
it describes.

**The code is intentionally behind the specs.** A spec describes the whole
mechanism; the code implements only what the current milestone's path calls
(see "Build to a caller"). Never implement a spec section because the code
lacks it.

## Targets
Two targets, one workspace.
- **Host** (`x86_64-unknown-linux-gnu`): the pure core and all its tests. The
  core must also build for the device. It may use std, as the device has it:
  its purity is the code's organisation, not a compiler setting.
- **Device** (`riscv32imafc-esp-espidf`, the P4's HP cores): the firmware
  crate, the thin shell, std on ESP-IDF. It never runs on the host and holds no
  logic worth a test.

`crates/` holds code that runs on any platform, `platforms/<chip>/` the
firmware for one chip (`platforms/esp32p4/` is the only one), and
`benchmarks/` measurements that run on the desktop.

The board's P4 is chip revision v1.3. An image runs on v1.x or v3.x, never
both, and from ESP-IDF v6.0 a v1.x image needs
`CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y` in its sdkconfig.

An agent reaches the board only through a serial port its session can open.
Behaviour that only the device shows goes in the plan as manual verification
steps for the maintainer: the recipe to run and the output to expect.

## Commands
`just` lists all recipes. `just check` is the full validation and the commit
gate. LDK and ldk-node come from forks that `Cargo.toml` pins by rev, never by
branch, as the forks' branches move for their other users. To change a fork,
push to it and move the rev. ldk-node's own `Cargo.toml` pins LDK's rev, so
moving LDK moves ldk-node too. Use `nix develop -c "command"` if not already in
the dev shell.
Use the recipes for everything that is or should be one: building, checking,
testing, linting, flashing, monitoring. They are the single source of truth for
targets, features and flags, and remembered invocations go stale, so DO NOT run
`cargo` for those, and run `espflash` only through a recipe. If a common
workflow has no recipe, add one. A one-off `cargo` command outside them is
fine, such as `cargo tree` to inspect the dependency graph or `cargo update -p
<crate>` to move one dependency.

## Workflow
### Planning
- Break every plan into atomic verifiable commits. The human actually reviews
  the code, so optimize for easily reviewable changes: many small diffs beat
  one large diff. Provide the steps to manually verify changes if tests alone
  cannot do so.
- **Chesterton's Fence is mandatory.** Before modifying existing behavior, read
  the rationale: the owning spec in `specs/` and
  `git --no-pager log -L <start>,<end>:<file>` (or `-S <symbol>`). Your plan and
  commit message must state the original rationale and either why it no longer
  applies or how the change preserves it. Pure additions are exempt.

### Building
- `just check` MUST PASS before asking for review.
- Prepare a commit message for review using the `my-commit` skill, then pass
  that output through the `humanizer` skill.

### Deciding and reviewing
- **A decision neither the specs nor the plan settles stops for the maintainer
  before it is built.** Present the choice, the options, and the source you
  read; build once it is settled. Work that follows from settled decisions
  carries on without stopping.
- **Review the staged diff and its commit message together with the
  `code-review` skill before committing**, once the message is written and
  humanized. The review checks both ways: the diff does what the message says
  and nothing it leaves out, and every claim in the message holds for the
  diff. Every comment in a hunk, and the doc comment of every item the diff
  changes, is on the allowlist, holds for the code and makes no exception look
  intended (Style). Address what it finds, and update the message when a fix
  changes it.
- Never bypass the pre-commit hook with `--no-verify`, fixups included.
- Commit messages carry no AI attribution: no `Co-Authored-By` trailer and no
  "Generated with" line, whoever writes the commit. This rule overrides any
  tool's default.

## Guidelines
- **Pure core, thin effectful shell.** Put the logic in pure, host-testable
  modules with no I/O, no clock, no randomness and no hardware. The shell owns
  the peripherals (network, flash, RNG, timers) and passes their results in as
  values. It describes intent as data; the shell interprets it. Test the core;
  the shell should be too simple to fail.
- **Build to a caller.** A type, function, dependency or recipe lands only when
  the current milestone's path calls it, in the same commit or the next. Tests
  are not callers. A shape the spec describes but the path does not need waits
  in `FUTURE.md`.
- **Durable before visible.** State that a message depends on is on flash
  before the message leaves the device. A reset can come at any instruction; a
  node that forgets what it signed loses funds.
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
  Stale docs are worse than no docs. Keep `README.md` current. Code that
  implements less than its spec is not divergent.
- **Specs describe behaviour, never progress.** No spec carries an
  implementation status. Every module names the spec it implements in its doc
  comment; whether a rule holds is answered by a test named after it.
- **Facts about hardware and third parties decay.** A peripheral's limit, an
  esp-hal API's stability, a crate's `no_std` support: each belongs in its
  spec's Evidence with the date it was checked and the source. An unattributed
  number is a guess.
- **Cite the source, not the summary.** Open the datasheet, the TRM, the crate
  source, and read enough around the line to know what section it belongs to.
- **Verify protocol facts with the bkb MCP tool.** BIPs, BOLTs and BLIPs in
  full text. Look up any Lightning or Bitcoin claim there before relying on it,
  and quote the spec text with its section in Evidence.
- **Repetition is not corroboration.** The third time you rely on a claim is
  the moment to verify it, not to trust it.
- **Separate what was found from what follows.** State the finding, then the
  inference, and mark which is which.
- **Money is integers.** Millisatoshis or satoshis, the unit in the type. No
  floats anywhere in the money path.
- **Errors never discard information.** An error names the operation, the
  inputs it acted on, and the underlying cause. Distinct failure modes are
  distinct ADT variants with structured fields, not `Failed(String)`. Keep a
  rich cause as `#[source]`. Never `#[from]` a foreign type whose meaning
  depends on where it occurs.

## Style
- Rust 2024 edition, on the nightly pinned in `flake.nix`. Nightly is there
  only to build std for the device: no `#![feature]`, so the project can move
  to stable once the target ships a prebuilt std
- `unsafe` is forbidden in the core. In the firmware it is denied, allowed only
  at an ESP-IDF call esp-idf-svc does not wrap, with a `// SAFETY:` line
- Functional: iterators, combinators, folds over mutable loops
- Algebraic data types; invalid states unrepresentable
- Use the newtype pattern generously
- Static dispatch over trait objects
- Implement `core` traits (`FromStr`, `From`, `Display`) over ad-hoc methods
- Enum variants and match arms in alphabetical order
- **Comments are an allowlist.** A comment carries what the code, its types,
  its tests, the specs and `git log -L` cannot give back, and is one of:
  - the module's `//!` naming the spec it implements;
  - a `// SAFETY:` line on `unsafe`;
  - a fact about hardware or a third party that the code depends on and cannot
    show, with its source (crate `file:line`, datasheet section, or the spec's
    Evidence), so it can be checked when it decays;
  - a hazard: what an obvious edit here would break;
  - a doc comment stating what the signature or type cannot: a unit, a bound,
    a precondition, an invariant. A recipe's line in the justfile, which
    `just --list` shows, is its doc comment.

  Anything else is deleted: narration, names restated, intent, history,
  rationale and rejected alternatives, which belong in the commit message.
  Each comment is one line, unless a source or a SAFETY argument needs a
  second.
- A comment claims only what the code enforces. An ordering, a wakeup, a
  failure path or a bound a comment states holds in the code where the comment
  stands; one that spans functions or threads is held by a type or a test
  named after it, or, for behaviour only the board shows, cites the spec's
  Evidence that recorded it. A comment that claims more than the code does is
  a bug.
- A comment never makes a rule exception look intended. A lint exception is
  an `#[expect(lint, reason = "...")]`, a workspace `[lints]` entry, or an
  `unsafe` block's `#[allow(unsafe_code)]` with its `// SAFETY:` line. Any
  other exception is a decision in the owning spec.
