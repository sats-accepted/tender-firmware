#!/usr/bin/env bash
# Unit tests for scripts/guard.sh eFuse and fused-profile isolation rules.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
target="riscv32imafc-esp-espidf"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

shellcheck --severity=warning "$root/scripts/guard.sh" "$0"

passed=0

repo="$tmp/repo"
mkdir -p "$repo"
git -C "$root" checkout-index -a --prefix="$repo/"
# Clear hook-inherited GIT_* vars so operations on the temp repo never touch the outer index or hooks.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars)
cp "$root/scripts/guard.sh" "$repo/scripts/guard.sh"
cp "$root/platforms/esp32p4/sdkconfig.fused" "$repo/platforms/esp32p4/sdkconfig.fused"
cp "$root/platforms/esp32p4/partitions-secure.csv" "$repo/platforms/esp32p4/partitions-secure.csv"
cp "$root/justfile" "$repo/justfile"
git -C "$repo" init -q
git -C "$repo" add -A -f
git -C "$repo" -c core.hooksPath=/dev/null -c user.name=test -c user.email=test@example.invalid commit -q -m "Baseline"

reset_repo() {
    git -C "$repo" reset -q --hard HEAD
    git -C "$repo" clean -qfd
}

run_guard() {
    local name=$1 want=$2 needle=$3 status=0
    (cd "$repo" && scripts/guard.sh "$target") >"$tmp/out" 2>"$tmp/err" || status=$?
    if [ "$status" -ne "$want" ]; then
        echo "FAIL: $name: exit $status, wanted $want" >&2
        cat "$tmp/err" >&2
        exit 1
    fi
    if [ -n "$needle" ] && ! grep -qF -- "$needle" "$tmp/err"; then
        echo "FAIL: $name: stderr missing '$needle'" >&2
        cat "$tmp/err" >&2
        exit 1
    fi
    passed=$((passed + 1))
}

# Clean tree passes.
run_guard "clean tree" 0 ""

# eFuse Kconfig option outside sdkconfig.fused fails (working tree and staged).
printf '%s=%s\n' CONFIG_SECURE_BOOT y >> "$repo/platforms/esp32p4/sdkconfig.defaults"
run_guard "efuse option in sdkconfig.defaults (working tree)" 1 "eFuse write"
git -C "$repo" add platforms/esp32p4/sdkconfig.defaults
run_guard "efuse option in sdkconfig.defaults (staged)" 1 "eFuse write"
reset_repo

# eFuse burn command anywhere fails.
printf 'espefuse.py %s_%s\n' burn key > "$repo/scripts/bad.sh"
run_guard "efuse command in untracked script" 1 "eFuse write"
reset_repo

# sdkconfig.fused enabling DEVELOPMENT or ALLOW_EFUSE_RD_DIS mode fails.
printf '%s=%s\n' CONFIG_SECURE_FLASH_ENCRYPTION_MODE_DEVELOPMENT y >> "$repo/platforms/esp32p4/sdkconfig.fused"
run_guard "sdkconfig.fused development mode" 1 "INSECURE, ALLOW, or DEVELOPMENT"
reset_repo

printf '%s=%s\n' CONFIG_SECURE_BOOT_V2_ALLOW_EFUSE_RD_DIS y >> "$repo/platforms/esp32p4/sdkconfig.fused"
run_guard "sdkconfig.fused allow efuse rd_dis" 1 "INSECURE, ALLOW, or DEVELOPMENT"
reset_repo

# sdkconfig.fused dropping a required Release option fails.
rom_dl="CONFIG_SECURE_DISABLE_ROM_DL_MODE"
grep -v "^${rom_dl}" "$repo/platforms/esp32p4/sdkconfig.fused" > "$tmp/sdk.tmp"
mv "$tmp/sdk.tmp" "$repo/platforms/esp32p4/sdkconfig.fused"
run_guard "sdkconfig.fused missing required option" 1 "missing ${rom_dl}=y"
reset_repo

# Default/dev config referencing sdkconfig.fused or partitions-secure.csv fails.
printf '# %s\n' "sdkconfig.fused" >> "$repo/justfile"
run_guard "justfile referencing sdkconfig.fused" 1 "default/dev config references fused profile"
reset_repo

printf '# %s\n' "partitions-secure.csv" >> "$repo/platforms/esp32p4/Cargo.toml"
run_guard "Cargo.toml referencing partitions-secure.csv" 1 "default/dev config references fused profile"
reset_repo

# partitions-secure.csv validates with espflash (and IDF gen_esp32part.py when available).
espflash partition-table --to-binary -o "$tmp/pt-ef.bin" "$root/platforms/esp32p4/partitions-secure.csv" >/dev/null
[ "$(wc -c < "$tmp/pt-ef.bin")" -eq 3072 ] || { echo "FAIL: partition table size != 3072" >&2; exit 1; }
passed=$((passed + 1))

if [ -n "${IDF_PATH:-}" ] && [ -f "$IDF_PATH/components/partition_table/gen_esp32part.py" ]; then
    python3 "$IDF_PATH/components/partition_table/gen_esp32part.py" --secure v2 --offset 0x10000 --flash-size 16MB \
        "$root/platforms/esp32p4/partitions-secure.csv" "$tmp/pt-idf.bin" >/dev/null
    cmp -s "$tmp/pt-ef.bin" "$tmp/pt-idf.bin" || { echo "FAIL: espflash and IDF partition tables differ" >&2; exit 1; }
    passed=$((passed + 1))
fi

echo "guard tests: $passed passed"
