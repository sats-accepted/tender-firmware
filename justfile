# EMLIT_WIFI_SSID and EMLIT_WIFI_PASSWORD, compiled into the firmware; gitignored.
# Single-quote the values: unquoted and double-quoted ones expand `$`.
set dotenv-filename := ".env.local"

# The P4's HP cores under ESP-IDF; tier 3, so std is built from source
target := "riscv32imafc-esp-espidf"
firmware := "--release -p emlit-firmware --target " + target + " -Zbuild-std=std,panic_abort"
out := "target/" + target + "/release"

default:
    @just --list

# Run all checks: the commit gate, also run by the pre-commit hook
check:
    nix flake check
    @just check-nix
    cargo fmt --check
    @just lint
    @just audit

# Supply-chain audit: RustSec advisories, yanked crates, dep sources,
# licenses (policy in deny.toml)
audit:
    cargo deny check

# Check Nix code formatting and lint
check-nix:
    #!/usr/bin/env bash
    set -euo pipefail
    mapfile -t files < <(just nix-files)
    nixfmt --check "${files[@]}"
    for f in "${files[@]}"; do statix check "$f"; done
    deadnix --fail "${files[@]}"

# Build the firmware
build:
    cargo build {{firmware}}

# Lint the firmware with clippy
lint:
    cargo clippy {{firmware}} -- --deny warnings

# Auto-fix lint issues
fix:
    cargo clippy {{firmware}} --fix --allow-dirty --allow-staged

# Read the chip, revision, flash and MAC from the ROM bootloader; writes nothing
board-info port="/dev/ttyACM0":
    espflash board-info --port {{quote(port)}}

# Flash the firmware with the bootloader and partition table ESP-IDF built for it
flash port="/dev/ttyACM0" *flags: build
    espflash flash {{flags}} --port {{quote(port)}} --bootloader {{out}}/build/bootloader.bin \
        --partition-table {{out}}/build/partition-table.bin {{out}}/emlit-firmware

# Flash, then print the console from the first boot until interrupted
run port="/dev/ttyACM0": (flash port "--monitor")

# Reset the board and print its console until interrupted
monitor port="/dev/ttyACM0":
    espflash monitor --port {{quote(port)}} --elf {{out}}/emlit-firmware

# Format code
fmt:
    cargo fmt
    @just fmt-nix

# Format Nix code
fmt-nix:
    just nix-files | xargs -d '\n' nixfmt

# Tracked and untracked Nix files that exist, ignored ones excluded
[private]
nix-files:
    @git ls-files -co --exclude-standard '*.nix' | while read -r f; do [ ! -e "$f" ] || echo "$f"; done

# Untracked files a worktree links from the main checkout: one plan tracks them all
wt_links := ".claude/settings.local.json .env.local .isolate PLAN.md"

# Worktree at .worktrees/<branch> (branch reused, else made from base), local files linked, direnv allowed
wt branch base="HEAD":
    #!/usr/bin/env bash
    set -euo pipefail
    branch="{{branch}}"; base="{{base}}"
    case "$branch" in *..*|-*) echo "invalid branch name: $branch" >&2; exit 1;; esac
    main="$(git rev-parse --path-format=absolute --git-common-dir)"; main="${main%/.git}"
    dir="$main/.worktrees/$branch"
    if [ -e "$dir" ]; then echo "worktree already exists at $dir" >&2; exit 1; fi
    if git show-ref --verify --quiet "refs/heads/$branch"; then
        git worktree add "$dir" "$branch"
    else
        git worktree add -b "$branch" "$dir" "$base"
    fi
    for f in {{wt_links}}; do
        [ -e "$main/$f" ] || continue
        mkdir -p "$dir/$(dirname "$f")"
        ln -s "$main/$f" "$dir/$f"
    done
    if command -v direnv > /dev/null; then direnv allow "$dir"; fi
    echo "worktree ready: cd $dir"

# List worktrees
wt-list:
    @git worktree list

# Remove the worktree at .worktrees/<branch>; deletes the branch too if merged
wt-rm branch:
    #!/usr/bin/env bash
    set -euo pipefail
    branch="{{branch}}"
    case "$branch" in *..*|-*) echo "invalid branch name: $branch" >&2; exit 1;; esac
    main="$(git rev-parse --path-format=absolute --git-common-dir)"; main="${main%/.git}"
    dir="$main/.worktrees/$branch"
    for f in {{wt_links}}; do
        if [ -L "$dir/$f" ]; then rm "$dir/$f"; fi
    done
    git worktree remove "$dir"
    echo "removed worktree $dir"
    if git branch -d "$branch" 2> /dev/null; then
        echo "deleted branch $branch"
    else
        echo "branch $branch kept (unmerged); force-delete with: git branch -D $branch"
    fi
