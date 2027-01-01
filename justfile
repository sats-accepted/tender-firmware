# TENDER_FW_VSS_URL, TENDER_FW_ESPLORA_URL, TENDER_FW_RGS_URL, TENDER_FW_LSP_NODE_ID and
# TENDER_FW_LSP_ADDRESS, flashed into the config partition (spec 00); gitignored. The seed is
# set up and Wi-Fi credentials entered on the board (specs 02 and 03).
# Single-quote the values: unquoted and double-quoted ones expand `$`.
set dotenv-filename := ".env.local"

# The P4's HP cores under ESP-IDF; tier 3, so std is built from source
target := "riscv32imafc-esp-espidf"
build_std_base := "-Zbuild-std=std,panic_abort -Zbuild-std-features=backtrace-trace-only -Zpanic-immediate-abort"
build_std := build_std_base + " --config 'profile.firmware.panic=\"immediate-abort\"'"
build_std_dev := build_std_base + " --config 'profile.firmware-dev.panic=\"immediate-abort\"'"
firmware := "--profile firmware -p tender-fw-esp32p4 --target " + target + " " + build_std
firmware_dev := "--profile firmware-dev -p tender-fw-esp32p4 --target " + target + " " + build_std_dev
out := "target/" + target + "/firmware"
out_dev := "target/" + target + "/firmware-dev"
host := "--workspace --exclude tender-fw-board --exclude tender-fw-esp32p4 --exclude tender-fw-updater"
# The gates build the simulator's live node, which `just sim` leaves out
sim_live := "--features tender-fw-sim/live"
# Without CARGO_WORKSPACE_DIR the build under target/updater drops sdkconfig.defaults unsaid (spec
# 04, Evidence)
updater_env := "ESP_IDF_SYS_ROOT_CRATE=tender-fw-updater CARGO_WORKSPACE_DIR=" + quote(justfile_directory())
updater := "--profile firmware -p tender-fw-updater --target " + target + " " + build_std + " --target-dir target/updater"
updater_out := "target/updater/" + target + "/firmware"
# As for updater_env; the remote and regtest images never share a directory with the node's (spec 05, Image)
remote_env := "CARGO_WORKSPACE_DIR=" + quote(justfile_directory())
remote := firmware + " --features remote --target-dir target/remote"
remote_out := "target/remote/" + target + "/firmware"
regtest_env := "CARGO_WORKSPACE_DIR=" + quote(justfile_directory())
regtest_out := "target/regtest/" + target + "/firmware"
regtest_dev_out := "target/regtest/" + target + "/firmware-dev"
# Shell text, expanded where a recipe line runs: espflash's console fails without a
# controlling terminal
tty := "(: </dev/tty) 2>/dev/null"
# Any fixed value; just test-explore runs on random ones
proptest_seed := "1"
# The space after "$(" keeps sh from reading "$((" as arithmetic
headless := "$( " + tty + " || echo --non-interactive)"
# Flashing resets the board already; a headless console would reset it a second time
headless_after_flash := "$( " + tty + " || echo --non-interactive --no-reset)"
# The board's USB port is a CH343 bridge; espflash's default 115,200 baud takes 11 minutes
flash_baud := "2000000"
# The firmware's console rate (spec 01, Evidence)
console_baud := "115200"
partitions := "platforms/esp32p4/partitions.csv"
# --flash-freq 80mhz stops espflash overwriting bootloader.bin's 80 MHz header (0x4f) with 40 MHz (0x40)
espflash_flash := "espflash flash --baud " + flash_baud + " --flash-freq 80mhz --partition-table " + partitions + " --partition-table-offset 0x8000"
flash_node := espflash_flash + " --bootloader " + out + "/build/bootloader.bin --target-app-partition node"
flash_node_dev := espflash_flash + " --bootloader " + out_dev + "/build/bootloader.bin --target-app-partition node"
flash_remote := espflash_flash + " --bootloader " + remote_out + "/build/bootloader.bin --target-app-partition node"
flash_updater := espflash_flash + " --bootloader " + updater_out + "/build/bootloader.bin --target-app-partition updater"
# Shell text, as for tty: the config partition's offset
config_offset := "$(awk -F ',' '$1 == \"config\" { gsub(/[[:space:]]/, \"\", $4); print $4 }' " + partitions + ")"
encode_config := "cargo run -q -p tender-fw-config-host --"
write_config := "espflash write-bin --baud " + flash_baud
# The lock on the port's device node (spec 05). espflash takes it itself when it opens the port,
# so its recipes only check it is free, to say who holds it.
port_lock := "scripts/port-lock.sh"
# Refuses factory-locked boards over USB before any write or erase (spec 04).
check_unfused := "python3 -B scripts/check-unfused-board.py --port"

default:
    @just --list

# Run all checks: full validation and merge gate (adds devShell evaluation and network audit)
check:
    @just guard
    nix eval .#devShells.x86_64-linux.default.drvPath
    nix eval .#packages.x86_64-linux.tender-fw-frames.drvPath
    nix eval .#packages.x86_64-linux.tender-fw-node.drvPath
    nix eval .#packages.x86_64-linux.tender-fw-updater.drvPath
    @just check-nix
    cargo fmt --check
    @just lint
    @just test
    @just audit

# Fast offline local commit gate, run by the pre-commit hook
pre-commit:
    @just guard
    @just check-nix
    cargo fmt --check
    @just lint
    @just test
    @just deny-offline

# Bans, licenses and sources, without fetching advisories
deny-offline:
    cargo deny --offline check --hide-inclusion-graph bans licenses sources

# Fail on an eFuse write, a committed home path, MAC, key or env file, a specless module, a stale or missing clippy.toml, or remote/regtest or the simulator drifting into the node's image
guard:
    scripts/guard.sh {{target}}

# Supply-chain audit: RustSec advisories, yanked crates, dep sources,
# licenses (policy in deny.toml)
audit:
    cargo deny check

# Pin devShell, crane dependency closures, and ESP-IDF components in gitignored .gcroots/ so Nix GC keeps warm builds
warm:
    #!/usr/bin/env bash
    set -euo pipefail
    system=$(nix config show system)
    mkdir -p .gcroots
    nix build --out-link .gcroots/devShell ".#devShells.${system}.default"
    nix build --out-link .gcroots/host-deps ".#checks.${system}.test.cargoArtifacts"
    nix build --out-link .gcroots/host-vendor ".#checks.${system}.test.cargoVendorDir"
    nix build --out-link .gcroots/esp-idf-components ".#packages.${system}.esp-idf-components"
    nix build --out-link .gcroots/firmware-vendor ".#packages.${system}.tender-fw-frames.cargoVendorDir"

# Move one dependency in Cargo.lock, passing cargo update's flags (e.g. --precise <version>)
[positional-arguments]
update crate *flags:
    cargo update -p "$@"

# Check Nix code formatting and lint
check-nix:
    #!/usr/bin/env bash
    set -euo pipefail
    mapfile -t files < <(just nix-files)
    nixfmt --check "${files[@]}"
    for f in "${files[@]}"; do statix check "$f"; done
    deadnix --fail "${files[@]}"

# Build the firmware, failing on a stack frame of our own past its limit (spec 00)
build:
    cargo build {{firmware}}
    @just frames

# Build the node image with the fast dev profile (no LTO, 16 CGUs); skips stack-frame gate
build-fast:
    cargo build {{firmware_dev}} --bin tender-fw-esp32p4

# A node or remote image's largest stack frames; fails when one of our own passes its limit
frames elf=(out + "/tender-fw-esp32p4"):
    #!/usr/bin/env bash
    set -euo pipefail
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    riscv32-esp-elf-objcopy --dump-section .stack_sizes="$tmp/sizes" {{quote(elf)}} /dev/null
    # objcopy reports a missing section and still exits 0
    [ -e "$tmp/sizes" ] || { echo "no .stack_sizes section: was it built with -Zemit-stack-sizes?" >&2; exit 1; }
    riscv32-esp-elf-nm -C --defined-only {{quote(elf)}} | cargo run -q --release -p tender-fw-frames -- "$tmp/sizes"

# An ELF's loaded code and data by crate and slot budget, or its change from base (approximate, as LTO inlines), and its soft-float f64 use
size elf=(out + "/tender-fw-esp32p4") base="":
    #!/usr/bin/env bash
    set -euo pipefail
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    # One "crate<TAB>code<TAB>data" line per crate, and the loaded bytes no symbol covers
    by_crate() {
        riscv32-esp-elf-readelf -SW "$1" | sed -nE 's/^ *\[ *[0-9]+\] //p' \
            | awk '$2 != "NOBITS" && $7 ~ /A/ { print $3, $5, ($7 ~ /X/) }' > "$tmp/sections"
        riscv32-esp-elf-nm -SC --size-sort --defined-only "$1" | LC_ALL=C sort -k1,1 -k2,2r > "$tmp/symbols"
        : > "$tmp/addrs"
        : > "$tmp/unknown"
        : > "$tmp/known"
        gawk -v tmp="$tmp" '
            function crate(n) {
                sub(/^(<|&|mut |\*const |\*mut |dyn |\[|\()+/, "", n)
                if (match(n, /^[A-Za-z_][A-Za-z0-9_]*::/)) return substr(n, 1, RLENGTH - 2)
                if (match(n, / as [A-Za-z_][A-Za-z0-9_]*::/)) return substr(n, RSTART + 4, RLENGTH - 6)
                return ""
            }
            NR == FNR {
                lo[++s] = strtonum("0x" $1); hi[s] = lo[s] + strtonum("0x" $2)
                code[s] = $3; left[s] = hi[s] - lo[s]
                next
            }
            {
                a = strtonum("0x" $1); e = a + strtonum("0x" $2)
                for (i = 1; i <= s && !(a >= lo[i] && a < hi[i]); i++) ;
                # Symbols are sorted by address: an alias or overlap counts once
                if (i > s || e <= end) next
                if (a < end) a = end
                if (e > hi[i]) e = hi[i]
                end = e
                n = $0
                sub(/^[^ ]+ [^ ]+ [^ ]+ /, "", n)
                c = crate(n)
                if (c == "") {
                    print (code[i] ? "CODE 0x" : "DATA 0x") $1 > (tmp "/addrs")
                    print (e - a) "\t" code[i] > (tmp "/unknown")
                } else {
                    bytes[c, code[i]] += e - a; seen[c]
                }
                left[i] -= e - a
            }
            END {
                for (c in seen) print c "\t" bytes[c, 1] + 0 "\t" bytes[c, 0] + 0 > (tmp "/known")
                for (i = 1; i <= s; i++) unsymbolled[code[i]] += left[i]
                print "[no symbol]\t" unsymbolled[1] + 0 "\t" unsymbolled[0] + 0 > (tmp "/known")
            }
        ' "$tmp/sections" "$tmp/symbols"
        : > "$tmp/from_sym"
        if [ -s "$tmp/addrs" ]; then
            if ! llvm-symbolizer --no-inlines --functions=none --output-style=LLVM -e "$1" \
                < "$tmp/addrs" > "$tmp/sym.out" 2> "$tmp/sym.err"; then
                cat "$tmp/sym.err" >&2
                return 1
            fi
            # LLVM 21 llvm-symbolizer (DIPrinter.cpp): blank-line records, 1 line for CODE, 3 for DATA.
            gawk 'BEGIN { RS=""; FS="\n" } { print (NF == 1 ? $1 : (NF >= 3 ? $3 : "??:0")) }' "$tmp/sym.out" \
                | sed "s/ .*//" | paste -d "$(printf '\t')" - "$tmp/unknown" | gawk -F '\t' '
                function source(p,   m) {
                    if (match(p, /\/rust\/library\/[^/]+\//)) return substr(p, RSTART + 14, RLENGTH - 15)
                    if (match(p, /\/registry\/src\/[^/]+\/[^/]+-[0-9]+\.[0-9]+[^/]*\//)) {
                        m = substr(p, RSTART, RLENGTH)
                        sub(/^\/registry\/src\/[^/]+\//, "", m)
                        sub(/-[0-9]+\.[0-9]+[^/]*\/$/, "", m)
                        gsub(/-/, "_", m)
                        return m
                    }
                    # crane puts each source in a hashed directory under the vendor one
                    if (match(p, /^\/cargo-vendor\/([^/]+\/)?[^/]+-[0-9]+\.[0-9]+[^/]*\//)) {
                        m = substr(p, RSTART, RLENGTH - 1)
                        sub(/.*\//, "", m)
                        sub(/-[0-9]+\.[0-9]+.*$/, "", m)
                        gsub(/-/, "_", m)
                        return m
                    }
                    if (match(p, /\/managed_components\/[^/]+\//)) {
                        m = substr(p, RSTART + 20, RLENGTH - 21)
                        sub(/__/, "/", m)
                        return m
                    }
                    if (match(p, /\/components\/[^/]+\//)) return "esp-idf/" substr(p, RSTART + 12, RLENGTH - 13)
                    # IDF v5.5.6 prefix_map.cmake maps dirs as string prefixes: esp_driver_sdmmc reads SDM_DIRmc
                    if (match(p, /^\/COMPONENT_[A-Z0-9_-]+_DIR[a-z0-9_-]*\//)) {
                        m = substr(p, 12, RLENGTH - 12)
                        sub(/_DIR/, "", m)
                        m = tolower(m)
                        return sub(/__/, "/", m) ? m : "esp-idf/" m
                    }
                    if (p ~ /\/crosstool-NG\/|^\/TOOLCHAIN\//) return "[toolchain]"
                    return "[no source]"
                }
                { c = source($1); bytes[c, $3] += $2; seen[c] }
                END { for (c in seen) print c "\t" bytes[c, 1] + 0 "\t" bytes[c, 0] + 0 }
            ' > "$tmp/from_sym"
        fi
        gawk -F '\t' '
            { code[$1] += $2; data[$1] += $3; seen[$1] }
            END { for (c in seen) print c "\t" code[c] + 0 "\t" data[c] + 0 }
        ' "$tmp/known" "$tmp/from_sym"
    }
    # ROM libgcc's linker script defines every helper, called or not (ESP-IDF esp32p4.rom.libgcc.ld): count calls.
    f64_report() {
        riscv32-esp-elf-nm -SC --defined-only "$1" > "$tmp/f64_symbols"
        riscv32-esp-elf-objdump -d --no-show-raw-insn "$1" > "$tmp/disasm"
        gawk '
            NR == FNR {
                if (!match($0, /^([0-9a-f]+) (([0-9a-f]+) )?([A-Za-z]) (.*)$/, m)) next
                sym_type = m[4]
                name = m[5]
                sub(/^compiler_builtins::.*::/, "", name)
                if (name !~ /^__((add|sub|mul|div|neg|powi|eq|ne|lt|le|gt|ge|unord|cmp)df[23]|fix(uns)?df(si|di|ti)|float(un)?(si|di|ti)df|extend((hf|sf)df|dftf)2|trunc(df(hf|sf)|tfdf)2)$/) next
                at = strtonum("0x" m[1])
                if (sym_type ~ /^[TtWw]$/ && !(at in sized) && m[3] != "") {
                    bytes += strtonum("0x" m[3]); sized[at] = 1; linked[name]
                }
                helper[at] = name
                next
            }
            /^[0-9a-f]+ <.*>:$/ { caller = strtonum("0x" $1); next }
            # A helper calling another, as an alias does its body, is not a use
            $2 ~ /^(c\.)?(j|jal|jr|jalr)$/ && !(caller in helper) && match($0, /([0-9a-f]+) <.*>$/, m) {
                at = strtonum("0x" m[1])
                if (at in helper) { calls[helper[at]]++; sites++ }
            }
            END {
                for (name in calls) used[name]
                for (name in linked) used[name]
                PROCINFO["sorted_in"] = "@val_num_desc"
                for (name in calls) if (++shown <= 3) top = top (shown > 1 ? ", " : " (top: ") name " x" calls[name]
                printf "soft-float f64 helpers: %d symbols, %d call sites, %d B linked%s\n", \
                    length(used), sites, bytes, (top == "" ? "" : top ")")
            }
        ' "$tmp/f64_symbols" "$tmp/disasm"
    }
    by_crate {{quote(elf)}} > "$tmp/elf"
    if [ -n {{quote(base)}} ]; then by_crate {{quote(base)}}; fi > "$tmp/base"
    slot_name="node"
    slot_hex="0"
    if [ -z {{quote(base)}} ]; then
        if [ "$(basename {{quote(elf)}})" = "tender-fw-updater" ]; then slot_name="updater"; fi
        slot_hex=$(awk -F ',' -v name="$slot_name" '$1 == name { gsub(/[[:space:]]/, "", $5); print $5 }' {{quote(partitions)}})
        [ -n "$slot_hex" ] || { echo "no $slot_name partition in {{partitions}}" >&2; exit 1; }
    fi
    gawk -F '\t' '
        FILENAME ~ /base$/ { code[$1] -= $2; data[$1] -= $3; seen[$1]; next }
        { code[$1] += $2; data[$1] += $3; seen[$1] }
        END { for (c in seen) if (code[c] || data[c]) print code[c] + data[c] "\t" code[c] "\t" data[c] "\t" c }
    ' "$tmp/base" "$tmp/elf" | sort -t "$(printf '\t')" -k1,1nr | gawk -F '\t' \
        -v total={{quote(if base == "" { "loaded sections" } else { "change in loaded sections" })}} \
        -v is_diff={{if base == "" { "0" } else { "1" }}} \
        -v slot_name="$slot_name" \
        -v slot_hex="$slot_hex" \
        -v slot_bytes="$((slot_hex))" \
        -v dual_ota="$((0x7F0000))" '
        function budget(used, limit, label,   diff, pct) {
            diff = used - limit
            pct = (used * 100.0) / limit
            if (diff > 0)
                printf "%10d %21s  over %d B %s (%.1f%%)\n", diff, "", limit, label, pct
            else
                printf "%10d %21s  free in %d B %s (%.1f%%)\n", -diff, "", limit, label, pct
        }
        BEGIN { printf "%10s %10s %10s  %s\n", "bytes", "code", "data", "crate" }
        { printf "%10d %10d %10d  %s\n", $1, $2, $3, $4; t += $1; c += $2; d += $3 }
        END {
            printf "%10d %10d %10d  %s\n", t, c, d, total
            if (!is_diff) {
                budget(t, slot_bytes, slot_name " slot (" slot_hex ")")
                if (slot_name == "node") budget(t, dual_ota, "dual-OTA slot (spec 04, 0x7F0000)")
            }
        }
    '
    f64_report {{quote(elf)}}
    if [ -n {{quote(base)}} ]; then printf 'base '; f64_report {{quote(base)}}; fi

# Lint the firmware and the host crates with clippy
lint:
    #!/usr/bin/env bash
    set -euo pipefail
    tmp="$(mktemp -d)"
    trap 'kill ${updater_pid:-} 2>/dev/null || true; rm -rf "$tmp"' EXIT
    # Ephemeral throwaway public keys for compile-only fused clippy checks (zero eFuse sdkconfig).
    openssl genpkey -algorithm ED25519 2>/dev/null | openssl pkey -pubout -outform DER -out "$tmp/cfg1.der" 2>/dev/null
    openssl genpkey -algorithm SLH-DSA-SHA2-128s 2>/dev/null | openssl pkey -pubout -outform DER -out "$tmp/upd2.der" 2>/dev/null
    (
        {{updater_env}} cargo clippy {{updater}} -- --deny warnings
        {{updater_env}} TENDER_FW_UPDATE_KEYS="crates/update/tests/openssl/key.der,$tmp/upd2.der" \
            cargo clippy {{updater}} --features fused -- --deny warnings
    ) >"$tmp/updater.log" 2>&1 &
    updater_pid=$!
    status=0
    # Clippy links no firmware image, so remote/regtest/fused share target/ without writing tender-fw-esp32p4 (spec 05).
    cargo clippy {{firmware}} -- --deny warnings || status=$?
    TENDER_FW_CONFIG_KEY="$tmp/cfg1.der" cargo clippy {{firmware}} --features fused -- --deny warnings || status=$?
    cargo clippy {{firmware}} --features remote -- --deny warnings || status=$?
    cargo clippy {{firmware}} --features regtest -- --deny warnings || status=$?
    just lint-host || status=$?
    updater_status=0
    wait "$updater_pid" || updater_status=$?
    unset updater_pid
    cat "$tmp/updater.log"
    exit $((status != 0 ? status : updater_status))

# Lint the host crates alone with clippy
lint-host:
    cargo clippy {{host}} {{sim_live}} --all-targets -- --deny warnings

# Run the host crates' tests, the property tests on a fixed seed so the gate is reproducible
test:
    PROPTEST_RNG_SEED={{proptest_seed}} cargo test {{host}} {{sim_live}}
    scripts/test-commit-msg.sh
    scripts/test-guard.sh
    scripts/test-regtest-env.sh
    python3 -B scripts/test-regtest-board.py
    python3 -B scripts/test-release-bundle.py
    python3 -B scripts/test-provision-fused.py
    python3 -B scripts/test-check-unfused-board.py
    @if command -v node >/dev/null; then just test-web; else echo "node not found: web flasher tests skipped" >&2; fi

# Run the web flasher's tests, the cross-check against the Rust encoder needing cargo (Node 24)
test-web:
    node --test web/test/*.test.mjs

# Serve the web flasher on localhost; it reads a release bundle from web/bundle/
serve-flasher port="8080":
    python3 -m http.server --bind 127.0.0.1 {{quote(port)}} --directory web

# Run tests matching a name (e.g. just test-one password)
test-one name:
    PROPTEST_RNG_SEED={{proptest_seed}} cargo test {{host}} {{sim_live}} {{name}}

# Run the host tests with the property tests on a random seed, cases each; failures save a replayed <test>.proptest-regressions, or proptest-regressions/<module>.txt for a test in src
test-explore cases="4096":
    env -u PROPTEST_RNG_SEED PROPTEST_CASES={{quote(cases)}} cargo test {{host}}

# Run the host simulator, passing its flags (e.g. --fresh --network regtest); the browser UI is at http://127.0.0.1:8090 (spec 01)
[positional-arguments]
sim *args:
    cargo run --release -p tender-fw-sim -- "$@"

# Run the simulator over the real node on mutinynet with .env.local's endpoints, passing its flags; test seeds only (spec 05)
[positional-arguments]
sim-live *args:
    cargo run --release -p tender-fw-sim --features live -- --live --network mutinynet "$@"

# Run the simulator over the real node on regtest with .env.regtest's endpoints, checked against .env.local, passing its flags (spec 05)
[positional-arguments]
sim-regtest *args:
    #!/usr/bin/env bash
    set -euo pipefail
    unset TENDER_FW_VSS_URL TENDER_FW_ESPLORA_URL TENDER_FW_RGS_URL TENDER_FW_LSP_NODE_ID TENDER_FW_LSP_ADDRESS
    regtest_exports="$(scripts/regtest-env.sh .env.regtest .env.local)"
    set -a
    eval "$regtest_exports"
    set +a
    cargo run --release -p tender-fw-sim --features live -- --live --network regtest "$@"

# Write every sample screen as a PNG into dir, as the host renders it
screens dir="target/screens":
    cargo run --release -p tender-fw-ui-png --bin tender-fw-screens -- {{quote(dir)}}

# Benchmark UI screen drawing and frame diffing on the host
bench-ui runs="200" warmup="20":
    cargo run --release -p tender-fw-ui-png --bin tender-fw-bench-ui -- {{quote(runs)}} {{quote(warmup)}}

# Rewrite the golden PNGs the UI's tests compare against, for a screen change that is meant
golden:
    rm -f crates/ui-png/tests/golden/*.png
    @just screens crates/ui-png/tests/golden

# Auto-fix lint issues
fix:
    cargo clippy {{firmware}} --fix --allow-dirty --allow-staged
    {{updater_env}} cargo clippy {{updater}} --fix --allow-dirty --allow-staged
    cargo clippy {{firmware}} --features remote --fix --allow-dirty --allow-staged
    cargo clippy {{firmware}} --features regtest --fix --allow-dirty --allow-staged
    cargo clippy {{host}} --all-targets --fix --allow-dirty --allow-staged

# Read the chip, revision, flash and MAC from the ROM bootloader; writes nothing
board-info port="/dev/ttyACM0":
    {{port_lock}} {{quote(port)}}
    espflash board-info --port {{quote(port)}}

# Write the config partition alone, for mutinynet from .env.local, passing write-bin's flags
flash-config port="/dev/ttyACM0" *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    {{encode_config}} --network mutinynet --out "$tmp/config.bin"
    {{port_lock}} {{quote(port)}}
    {{check_unfused}} {{quote(port)}}
    {{write_config}} {{flags}} --port {{quote(port)}} "{{config_offset}}" "$tmp/config.bin"

# Flash the config partition, then the node's image with the bootloader ESP-IDF built for it and the firmware partition table
flash port="/dev/ttyACM0" *flags: build
    scripts/remote-mark.sh absent {{out}}/tender-fw-esp32p4
    @just flash-config {{quote(port)}} --after no-reset
    {{flash_node}} {{flags}} --port {{quote(port)}} {{out}}/tender-fw-esp32p4

# Flash the fast dev node image; verifies remote control is absent (spec 05)
flash-fast port="/dev/ttyACM0" *flags: build-fast
    scripts/remote-mark.sh absent {{out_dev}}/tender-fw-esp32p4
    @just flash-config {{quote(port)}} --after no-reset
    {{flash_node_dev}} {{flags}} --port {{quote(port)}} {{out_dev}}/tender-fw-esp32p4

# Flash a Nix-built node from dir (its result/), with the config partition from .env.local and never nvs
flash-prebuilt dir port="/dev/ttyACM0":
    #!/usr/bin/env bash
    set -euo pipefail
    dir={{quote(dir)}}
    for bin in bootloader.bin partition-table.bin otadata-node.bin tender-fw-node.bin; do
        [ -f "$dir/$bin" ] || { echo "missing $dir/$bin" >&2; exit 1; }
    done
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    {{port_lock}} {{quote(port)}}
    {{check_unfused}} {{quote(port)}}
    {{encode_config}} --network mutinynet --out "$tmp/config.bin"
    scripts/remote-mark.sh absent "$dir/tender-fw-node.bin"
    offset() {
        awk -F ',' -v name="$1" '$1 == name { gsub(/[[:space:]]/, "", $4); print $4; found = 1 } END { exit !found }' {{partitions}} \
            || { echo "no $1 partition in {{partitions}}" >&2; return 1; }
    }
    config=$(offset config)
    otadata=$(offset otadata)
    node=$(offset node)
    write() { {{write_config}} --port {{quote(port)}} "$@"; }
    write --after no-reset 0x2000 "$dir/bootloader.bin"
    write --after no-reset 0x8000 "$dir/partition-table.bin"
    write --after no-reset "$config" "$tmp/config.bin"
    write --after no-reset "$otadata" "$dir/otadata-node.bin"
    write "$node" "$dir/tender-fw-node.bin"

# Flash, then print the console from the first boot until interrupted
run port="/dev/ttyACM0": (flash port "--monitor" headless_after_flash)

# Build the remote image, the node's with a script on the console tapping and reading the screen (spec 05)
build-remote:
    #!/usr/bin/env bash
    set -euo pipefail
    built="$({{remote_env}} cargo build {{remote}} --bin tender-fw-esp32p4 --message-format=json-render-diagnostics)"
    # The directory this build's ESP-IDF is in, as stale ones stay beside it
    idf="$(jq -r 'select(.reason == "build-script-executed" and (.package_id | contains("esp-idf-sys"))) | .out_dir' <<< "$built")"
    scripts/sdkconfig-holds.sh "$idf/sdkconfig" platforms/esp32p4/sdkconfig.defaults
    scripts/remote-mark.sh present {{remote_out}}/tender-fw-esp32p4
    just frames {{remote_out}}/tender-fw-esp32p4

# Flash the remote image into the node's slot, with its own bootloader; just flash puts the node back
flash-remote port="/dev/ttyACM0" *flags: build-remote
    @just flash-config {{quote(port)}} --after no-reset
    {{flash_remote}} {{flags}} --port {{quote(port)}} {{remote_out}}/tender-fw-esp32p4

[private]
_build-regtest profile:
    #!/usr/bin/env bash
    set -euo pipefail
    profile={{quote(profile)}}
    out="target/regtest/{{target}}/$profile"
    built="$({{regtest_env}} cargo build --profile "$profile" -p tender-fw-esp32p4 --target {{target}} {{build_std_base}} --config "profile.${profile}.panic=\"immediate-abort\"" --features regtest --target-dir target/regtest --bin tender-fw-esp32p4 --message-format=json-render-diagnostics)"
    idf="$(jq -r 'select(.reason == "build-script-executed" and (.package_id | contains("esp-idf-sys"))) | .out_dir' <<< "$built")"
    scripts/sdkconfig-holds.sh "$idf/sdkconfig" platforms/esp32p4/sdkconfig.defaults
    scripts/remote-mark.sh present "$out/tender-fw-esp32p4"

# Build the regtest image (implies remote control; spec 05)
build-regtest: (_build-regtest "firmware")
    just frames {{regtest_out}}/tender-fw-esp32p4

# The image goes first: the resident node must never boot onto regtest endpoints (spec 05)
[private]
_flash-regtest out port *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    out={{quote(out)}}
    unset TENDER_FW_VSS_URL TENDER_FW_ESPLORA_URL TENDER_FW_RGS_URL TENDER_FW_LSP_NODE_ID TENDER_FW_LSP_ADDRESS
    regtest_exports="$(scripts/regtest-env.sh .env.regtest .env.local)"
    set -a
    eval "$regtest_exports"
    set +a
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    {{encode_config}} --network regtest --out "$tmp/config.bin"
    {{port_lock}} {{quote(port)}}
    {{check_unfused}} {{quote(port)}}
    {{espflash_flash}} --bootloader "$out/build/bootloader.bin" --target-app-partition node --after no-reset --port {{quote(port)}} "$out/tender-fw-esp32p4"
    {{write_config}} {{flags}} --port {{quote(port)}} "{{config_offset}}" "$tmp/config.bin"

# Flash the regtest image into the node's slot, then a config from .env.regtest validated against .env.local; just flash puts the node back
flash-regtest port="/dev/ttyACM0" *flags: build-regtest (_flash-regtest regtest_out port flags)

# Build the regtest image with the fast dev profile (no LTO, 16 CGUs); skips stack-frame gate (spec 05)
build-regtest-fast: (_build-regtest "firmware-dev")

# Flash the fast dev regtest image and its config, as flash-regtest does
flash-regtest-fast port="/dev/ttyACM0" *flags: build-regtest-fast (_flash-regtest regtest_dev_out port flags)

# Build the updater (spec 04)
build-updater:
    {{updater_env}} cargo build {{updater}}

# Flash the updater's image into its slot, with the bootloader and partition table as flash does
flash-updater port="/dev/ttyACM0" *flags: build-updater
    {{port_lock}} {{quote(port)}}
    {{check_unfused}} {{quote(port)}}
    {{flash_updater}} {{flags}} --port {{quote(port)}} {{updater_out}}/tender-fw-updater

# Flash the updater, then print the console from the first boot until interrupted
run-updater port="/dev/ttyACM0": (flash-updater port "--monitor" headless_after_flash)

# Save the flash that otadata and the updater take in backups/, counting the bytes not erased
read-updater-flash port="/dev/ttyACM0":
    #!/usr/bin/env bash
    set -euo pipefail
    file="$(just read-flash 0xEFE000 0x102000 {{quote(port)}} | tail -n 1)"
    written() { LC_ALL=C tr -d '\377' | wc -c; }
    echo "otadata: $(head -c 8192 "$file" | written) of 8192 B not erased"
    echo "updater: $(tail -c +8193 "$file" | written) of 1048576 B not erased"

# Save length bytes of flash from offset in backups/, writing none, then reset the board
read-flash offset length port="/dev/ttyACM0":
    #!/usr/bin/env bash
    set -euo pipefail
    offset={{quote(offset)}} length={{quote(length)}}
    number='^(0x[0-9a-fA-F]+|[0-9]+)$'
    [[ $offset =~ $number && $length =~ $number ]] || { echo "offset and length are numbers" >&2; exit 1; }
    mkdir -p backups
    file="backups/flash-$offset-$length-$(date -u +%Y%m%dT%H%M%SZ).bin"
    {{port_lock}} {{quote(port)}}
    espflash read-flash --baud {{flash_baud}} --port {{quote(port)}} "$offset" "$length" "$file"
    echo "$file"

# The maintainer's, by hand: erase config, otadata or updater, and no other partition (spec 04, Recovery)
erase-partition name port="/dev/ttyACM0":
    #!/usr/bin/env bash
    set -euo pipefail
    name={{quote(name)}}
    case "$name" in
        config|otadata|updater) ;;
        *) echo "only config, otadata or updater, not $name" >&2; exit 1;;
    esac
    {{port_lock}} {{quote(port)}}
    {{check_unfused}} {{quote(port)}}
    espflash erase-parts --baud {{flash_baud}} --port {{quote(port)}} --partition-table {{partitions}} "$name"

# Build only the UI-only image, without relinking the node's, behind a fake node following
# scenario (boot, halted, address-fails, seed, setup), or showing each sample once (samples)
build-ui scenario="boot":
    TENDER_FW_UI_SCENARIO={{quote(scenario)}} cargo build {{firmware}} --bin tender-fw-esp32p4-ui

# Flash the UI-only image for scenario: no node, no Wi-Fi, nothing secret
flash-ui scenario="boot" port="/dev/ttyACM0" *flags: (build-ui scenario)
    {{port_lock}} {{quote(port)}}
    {{check_unfused}} {{quote(port)}}
    {{flash_node}} {{flags}} --port {{quote(port)}} {{out}}/tender-fw-esp32p4-ui

# Flash the UI-only image for scenario, then print the console from the first boot until
# interrupted
run-ui scenario="boot" port="/dev/ttyACM0": (flash-ui scenario port "--monitor" headless_after_flash)

# Flash the UI-only image's samples, then save the count frames it dumps to the console as
# dir/<name>.png, each compared with the host's render of its sample
dump count="9" dir="target/dumps" port="/dev/ttyACM0": (flash-ui "samples" port)
    #!/usr/bin/env bash
    set -eu
    cargo build --release -p tender-fw-ui-png --bin tender-fw-dump
    {{port_lock}} {{quote(port)}}
    tmp="$(mktemp -d)"
    trap 'kill ${monitor:-} 2>/dev/null; rm -rf "$tmp"' EXIT
    mkfifo "$tmp/console"
    # Killed once the frames are read, as a board waiting for a tap writes nothing to end it.
    # Without --elf espflash leaves the lines unsymbolised. setsid keeps it from putting the
    # terminal in raw mode, which staircases this recipe's output.
    setsid espflash monitor --non-interactive --port {{quote(port)}} >"$tmp/console" 2>"$tmp/log" &
    monitor=$!
    if ! cargo run -q --release -p tender-fw-ui-png --bin tender-fw-dump -- {{quote(dir)}} {{quote(count)}} \
        <"$tmp/console"; then
        cat "$tmp/log" >&2
        exit 1
    fi

# Sign image (an app image, as save-image writes) or else the node, with PEM key key, into file (spec 04)
sign-update key file="target/UPDATE.BIN" image="":
    #!/usr/bin/env bash
    set -euo pipefail
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    image={{quote(image)}}
    if [[ -n $image ]]; then
        cp -- "$image" "$tmp/image"
        [[ $(head -c 1 "$tmp/image" | od -An -tx1 | tr -d ' ') == e9 ]] \
            || { echo "$image is not an app image: its first byte is not 0xE9" >&2; exit 1; }
    else
        {{just_executable()}} --justfile {{quote(justfile())}} build
        espflash save-image --chip esp32p4 --flash-size 16mb --flash-freq 80mhz --bootloader {{out}}/build/bootloader.bin {{out}}/tender-fw-esp32p4 "$tmp/image"
    fi
    scripts/remote-mark.sh absent "$tmp/image"
    { printf 'tender update v1'; openssl dgst -sha256 -binary "$tmp/image"; } > "$tmp/message"
    openssl pkeyutl -sign -rawin -inkey {{quote(key)}} -in "$tmp/message" -out "$tmp/signature"
    { printf 'TENDERUP\x01\0\0\0\0\0\0\0'; cat "$tmp/signature" "$tmp/image"; } > "$tmp/update"
    mv "$tmp/update" {{quote(file)}}
    echo "the image's SHA-256, as the updater shows it:"
    sha256sum < "$tmp/image" | grep -oE '[0-9a-f]{4}' | paste -sd ' ' | fold -sw 20

# Build the node and a keyed updater and assemble a release bundle in out, signing UPDATE.BIN with PEM sign_key if given (spec 04)
release-bundle update_key out="target/release-bundle" sign_key="":
    #!/usr/bin/env bash
    set -euo pipefail
    update_key={{quote(update_key)}} sign_key={{quote(sign_key)}}
    # -s: the updater's build takes an empty file as no key
    [[ -f $update_key && -s $update_key ]] || { echo "no update key at '$update_key'" >&2; exit 1; }
    [[ -z $sign_key || -f $sign_key ]] || { echo "no signing key at '$sign_key'" >&2; exit 1; }
    just=({{quote(just_executable())}} --justfile {{quote(justfile())}})
    "${just[@]}" --dotenv-filename .env.none build
    TENDER_FW_UPDATE_KEY="$update_key" "${just[@]}" build-updater
    node=target/{{target}}/firmware
    args=(
        --out {{quote(out)}} --partitions {{partitions}}
        --bootloader "$node/build/bootloader.bin" --node-elf "$node/tender-fw-esp32p4"
        --updater-bootloader {{updater_out}}/build/bootloader.bin --updater-elf {{updater_out}}/tender-fw-updater
        --update-key "$update_key"
    )
    [[ -z $sign_key ]] || args+=(--sign-key "$sign_key")
    python3 -B scripts/release-bundle.py assemble "${args[@]}"

# Reset the board and print its console until interrupted, symbolising with elf
monitor port="/dev/ttyACM0" elf=(out + "/tender-fw-esp32p4"):
    {{port_lock}} {{quote(port)}}
    espflash monitor {{headless}} --port {{quote(port)}} --elf {{quote(elf)}}

# Print the console until interrupted, unsymbolised, without a reset (spec 01, Evidence)
console port="/dev/ttyACM0":
    {{port_lock}} {{quote(port)}} sh -c 'exec <"$1"; stty {{console_baud}} cs8 -parenb -cstopb raw -echo; exec cat' sh {{quote(port)}}

# Hold the board's port for one run: log its console and take stdin's steps (spec 05)
remote port="/dev/ttyACM0" log="target/remote.log":
    cargo run -q --release -p tender-fw-remote-host -- {{quote(port)}} {{quote(log)}}

# The receive test on the board, paid by mutinynet's faucet; a fee_amount above the room adds the case with an LSP fee (spec 05)
receive-test amount="1000" fee_amount="0" port="/dev/ttyACM0" log="target/remote.log":
    python3 scripts/receive-test.py --amount {{quote(amount)}} --fee-amount {{quote(fee_amount)}} --ledger receive-test.paid --shots target/receive-test -- just remote {{quote(port)}} {{quote(log)}}

# Start a regtest-vm flake app on the host LAN IPv4 and write .env.regtest (spec 05); pass flake or set TENDER_FW_REGTEST_FLAKE
regtest-up flake="" offset="1000" bind="":
    scripts/regtest-up.sh --offset {{quote(offset)}} {{ if flake != "" { "--flake " + quote(flake) } else { "" } }} {{ if bind != "" { "--bind " + quote(bind) } else { "" } }}

# Regtest board smoke test: JIT receive, splice-in, and clean restart (spec 05)
regtest-smoke env_file port="/dev/ttyACM0" log="target/regtest-board.log":
    python3 scripts/regtest-board.py smoke --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Regtest board force-close test: LSP-initiated close, delay, and sweep (spec 05)
regtest-force-close env_file port="/dev/ttyACM0" log="target/regtest-board.log":
    python3 scripts/regtest-board.py force-close --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Regtest board send test: refused QRs and BOLT 11 sends; needs a funded board (spec 05)
regtest-send env_file port="/dev/ttyACM0" log="target/regtest-board.log":
    python3 scripts/regtest-board.py send --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Regtest board on-chain send test: a cancelled and a paid splice-out; needs a funded board (spec 05)
regtest-send-onchain env_file port="/dev/ttyACM0" log="target/regtest-board.log":
    python3 scripts/regtest-board.py onchain-send --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Regtest board on-chain RBF test: sub-1 sat/vB send sped up from Activity Detail (spec 05)
regtest-bump-onchain env_file port="/dev/ttyACM0" log="target/regtest-board.log":
    python3 scripts/regtest-board.py onchain-rbf --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Regtest board activity test: list, time toggle, detail and back; run after smoke and send (spec 05)
regtest-activity env_file port="/dev/ttyACM0" log="target/regtest-board.log":
    python3 scripts/regtest-board.py activity --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Regtest board PIN test: set, gate, lock out and remove the owner PIN; needs no PIN set (spec 05)
regtest-pin env_file port="/dev/ttyACM0" log="target/regtest-board.log":
    python3 scripts/regtest-board.py pin --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Regtest board sleep test: the screen sleeps, a shot leaves it so, a tap wakes it (spec 05)
regtest-sleep env_file port="/dev/ttyACM0" log="target/regtest-board.log":
    python3 scripts/regtest-board.py sleep --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Regtest simulator auto-sweep test: loopback HTTP LNURL-pay validation, clamped and full sweeps, pause/resume across restart, and Activity; requires the host simulator's remote.sock (spec 05)
regtest-sweep env_file port log="target/regtest-board.log":
    python3 scripts/regtest-board.py sweep --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Regtest simulator LNURL-pay and Lightning Send-All test: typed address, fixed QR, clamped Send-All, BelowMinimum, slow busy/superseding, Shop Till PIN-gated Send, and amountless BOLT 11 Send-All; requires the host simulator's remote.sock (spec 05)
regtest-lnurl-send env_file port log="target/regtest-board.log":
    python3 scripts/regtest-board.py lnurl-send --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Every regtest board test in order: smoke, send, onchain-send, onchain-rbf, activity, pin, force-close; needs a fresh wallet (spec 05)
regtest-suite env_file port="/dev/ttyACM0" log="target/regtest-board.log":
    python3 scripts/regtest-board.py suite --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

# Regtest board shop till test: first boot and deferred backup; needs blank NVS and REGTEST_WIFI_QR (spec 05)
regtest-onboarding env_file port="/dev/ttyACM0" log="target/regtest-board.log":
    python3 scripts/regtest-board.py onboarding --env-file {{quote(env_file)}} --port {{quote(port)}} --log {{quote(log)}} -- just remote {{quote(port)}} {{quote(log)}}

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

# Untracked files linked from main, plus the lines of main's untracked .wt-links; none may be rewritten by rename
wt_links := ".env.local .env.regtest"

[private]
wt-links main:
    @printf '%s\n' {{wt_links}}; [ ! -f "{{main}}/.wt-links" ] || grep -v '^[[:space:]]*$' "{{main}}/.wt-links" || [ $? -eq 1 ]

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
    while IFS= read -r f; do
        [ -n "$f" ] && [ -e "$main/$f" ] || continue
        mkdir -p "$dir/$(dirname "$f")"
        ln -s "$main/$f" "$dir/$f"
    done < <(just wt-links "$main")
    if command -v direnv > /dev/null; then direnv allow "$dir"; fi
    echo "worktree ready: cd $dir"

# List worktrees
wt-list:
    @git worktree list

# Remove the worktree at .worktrees/<branch>; deletes the branch too if merged into master
wt-rm branch:
    #!/usr/bin/env bash
    set -euo pipefail
    branch="{{branch}}"
    case "$branch" in *..*|-*) echo "invalid branch name: $branch" >&2; exit 1;; esac
    main="$(git rev-parse --path-format=absolute --git-common-dir)"; main="${main%/.git}"
    dir="$main/.worktrees/$branch"
    git worktree remove "$dir"
    echo "removed worktree $dir"
    if ! git show-ref --verify --quiet "refs/heads/$branch"; then
        echo "no branch $branch to delete"
    elif ! git merge-base --is-ancestor "refs/heads/$branch" refs/heads/master; then
        echo "branch $branch kept (not merged into master); force-delete with: git branch -D $branch"
    elif ! git branch -D "$branch"; then
        echo "branch $branch kept: git refused to delete it"
    fi
