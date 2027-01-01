#!/usr/bin/env bash
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
target=${1:?no target triple given for the firmware}

status=0

fail() {
    printf '%s\n' "$@" >&2
    status=1
}

# matches <rule> <git grep args>: fails under rule on any match, exits on a grep error.
matches() {
    local rule=$1 out rc
    shift
    out=$(git grep -nIE "$@") && rc=0 || rc=$?
    case $rc in
        0) fail "$rule:" "$out" ;;
        1) ;;
        *) printf 'git grep %s failed with %d\n' "$*" "$rc" >&2; exit "$rc" ;;
    esac
}

# esptool 4.9.0's espefuse/efuse/{base_operations,esp32p4/operations}.py and write_mem, and
# ESP-IDF v5.5.6's idf.py eFuse commands in tools/idf_py_actions/serial_ext.py.
commands='\b(burn[_-](bit|block[_-]data|custom[_-]mac|efuse|key|key[_-]digest)|execute[_-]scripts|read[_-]protect[_-]efuse|set[_-]flash[_-]voltage|write[_-](mem|protect[_-]efuse))\b|\bcheck[_-]error\b.*--recovery|\befuse-(burn|read-protect|write-protect)\b'
# ESP-IDF v5.5.6's calls that burn eFuses: efuse's esp_efuse.h and private esp_efuse_utility.h,
# bootloader_support's esp_flash_encrypt.h and esp_secure_boot.h, app_update's esp_ota_ops.h,
# nvs_sec_provider.h, the P4's rom/efuse.h, hal/efuse_hal.h and hal/efuse_ll.h, and the register
# values that start a burn, in its soc/efuse_defs.h and soc/efuse_reg.h.
calls='\bets_efuse_(program|write_key)\b|\befuse_hal_program\b|\befuse_ll_set_(conf_write_op_code|pgm_cmd)\b|\bEFUSE_(PGM_CMD[A-Z_]*|WRITE_OP_CODE)\b|\besp_efuse_(batch_write|destroy|disable|enable|set|update|utility|write)[a-z0-9_]*|\besp_flash_encrypt(_check_and_update|_enable|_init)\b|\besp_flash_encryption_(enable_key_mgr|enable_secure_features|init_checks|set_release_mode)\b|\besp_flash_write_protect_crypt_cnt\b|\besp_ota_revoke_secure_boot_public_key\b|\besp_secure_boot_(enable_secure_features|init_checks|permanently_enable|v2_permanently_enable)\b|\bnvs_sec_provider_register_hmac\b'
# ESP-IDF v5.5.6's options under which its bootloader, startup code or nvs_flash_init calls the
# eFuse write API (efuse/src/esp_efuse_startup.c, esp_security/src/init.c, bootloader_support,
# app_update, nvs_flash, nvs_sec_provider); a bool set to n, or "# ... is not set", enables nothing.
options='\bCONFIG_(BOOT_ROM_LOG_(ALWAYS_OFF|ON_GPIO_HIGH|ON_GPIO_LOW)|BOOTLOADER_APP_ANTI_ROLLBACK|ESP32_DISABLE_BASIC_ROM_CONSOLE|ESP_CRYPTO_FORCE_ECC_CONSTANT_TIME_POINT_MUL|ESP_ECDSA_ENABLE_P192_CURVE|NVS_ENCRYPTION|NVS_SEC_KEY_PROTECT_USING_HMAC|SECURE_BOOT[A-Z0-9_]*|SECURE_DISABLE_ROM_DL_MODE|SECURE_ENABLE_SECURE_ROM_DL_MODE|SECURE_FLASH_ENC[A-Z0-9_]*)=[^n]'
efuse_code=(-e "$commands" -e "$calls")
efuse_opts=(-e "$options")
rule="eFuse write (only the maintainer burns eFuses)"
flashed=(-- . ':!*.md' ':!scripts/guard.sh')
# eFuse write commands and API calls are forbidden everywhere.
matches "$rule" --untracked "${efuse_code[@]}" "${flashed[@]}"
matches "$rule" --cached "${efuse_code[@]}" "${flashed[@]}"
# Declarative eFuse Kconfig options are forbidden everywhere except the opt-in fused overlay.
flashed_opts=(-- . ':!*.md' ':!scripts/guard.sh' ':!platforms/esp32p4/sdkconfig.fused')
matches "$rule" --untracked "${efuse_opts[@]}" "${flashed_opts[@]}"
matches "$rule" --cached "${efuse_opts[@]}" "${flashed_opts[@]}"
# Positive unfused isolation checks: default/dev configs and justfile never load the fused profile.
unfused_files=(
    .cargo/config.toml
    platforms/esp32p4/Cargo.toml
    platforms/esp32p4/updater/Cargo.toml
    platforms/esp32p4/sdkconfig.defaults
    platforms/esp32p4/updater/sdkconfig.defaults
    justfile
)
matches "default/dev config references fused profile" --cached -e 'sdkconfig\.fused|partitions-secure\.csv|\bflash-fused\b' -- "${unfused_files[@]}"
matches "default/dev config references fused profile" --untracked -e 'sdkconfig\.fused|partitions-secure\.csv|\bflash-fused\b' -- "${unfused_files[@]}"
# Verify sdkconfig.fused keeps Release-mode unsigned-build invariants (never Development/Insecure).
check_fused_overlay() {
    local label=$1 content=$2
    for required in \
        CONFIG_PARTITION_TABLE_OFFSET=0x10000 \
        CONFIG_PARTITION_TABLE_MD5=y \
        CONFIG_SECURE_BOOT=y \
        CONFIG_SECURE_BOOT_V2_ENABLED=y \
        CONFIG_SECURE_SIGNED_APPS_RSA_SCHEME=y \
        CONFIG_SECURE_BOOT_BUILD_SIGNED_BINARIES=n \
        CONFIG_SECURE_BOOT_ENABLE_AGGRESSIVE_KEY_REVOKE=n \
        CONFIG_SECURE_FLASH_ENC_ENABLED=y \
        CONFIG_SECURE_FLASH_ENCRYPTION_MODE_RELEASE=y \
        CONFIG_SECURE_FLASH_ENCRYPTION_AES256=y \
        CONFIG_SECURE_FLASH_CHECK_ENC_EN_IN_APP=y \
        CONFIG_SECURE_FLASH_ENCRYPT_ONLY_IMAGE_LEN_IN_APP_PART=y \
        CONFIG_SECURE_DISABLE_ROM_DL_MODE=y \
        CONFIG_NVS_ENCRYPTION=y \
        CONFIG_NVS_SEC_KEY_PROTECT_USING_FLASH_ENC=y \
        CONFIG_BOOTLOADER_APP_ANTI_ROLLBACK=n; do
        grep -qx "$required" <<< "$content" \
            || fail "$label missing $required"
    done
    if grep -qE 'CONFIG_SECURE_(BOOT_INSECURE|BOOT_ALLOW_[A-Z0-9_]+|BOOT_V2_ALLOW_[A-Z0-9_]+|INSECURE_ALLOW_[A-Z0-9_]+|FLASH_ENCRYPTION_MODE_DEVELOPMENT|FLASH_UART_BOOTLOADER_ALLOW_[A-Z0-9_]+)=y' <<< "$content"; then
        fail "$label must never enable INSECURE, ALLOW, or DEVELOPMENT mode"
    fi
}
if [ -f platforms/esp32p4/sdkconfig.fused ]; then
    check_fused_overlay "platforms/esp32p4/sdkconfig.fused" "$(cat platforms/esp32p4/sdkconfig.fused)"
fi
staged_fused=$(git ls-files -s -- platforms/esp32p4/sdkconfig.fused)
if [ -n "$staged_fused" ]; then
    read -r _ fused_obj fused_stage <<< "$staged_fused"
    if [ "$fused_stage" = 0 ]; then
        check_fused_overlay "staged platforms/esp32p4/sdkconfig.fused" "$(git cat-file blob "$fused_obj")"
    fi
fi
# grep, not git grep, which skips symlinks `just wt` makes; -q, as env files hold secrets.
efuse=(-e "$commands" -e "$calls" -e "$options")
for env_file in .env.local .env.regtest; do
    if [ -e "$env_file" ]; then
        grep -qE "${efuse[@]}" "$env_file" && rc=0 || rc=$?
        case $rc in
            0) fail "$rule: $env_file" ;;
            1) ;;
            *) printf 'grep %s failed with %d\n' "$env_file" "$rc" >&2; exit "$rc" ;;
        esac
    fi
done

# The index, so the pre-commit hook checks what it commits.
hygiene=(--cached -- .)
# [/] keeps the pattern from matching this line.
matches "home path" -e '/(home|Users)/[A-Za-z0-9._-]+' -e '(^|[^A-Za-z0-9._-])[/]root/' "${hygiene[@]}"
matches "MAC address" -e '(^|[^0-9A-Fa-f:-])[0-9A-Fa-f]{2}([:-])[0-9A-Fa-f]{2}(\2[0-9A-Fa-f]{2}){4}([^0-9A-Fa-f:-]|$)' "${hygiene[@]}"
# BIP 32, Serialization format: an extended private key is 111 Base58 characters from "xprv" or "tprv".
matches "private key" -e '-----BEGIN ([A-Z0-9]+ )*PRIVATE KEY-----' \
    -e '\b[tx]prv[1-9A-HJ-NP-Za-km-z]{107}\b' "${hygiene[@]}"
env_files=$(git ls-files -- '.env*' '**/.env*' ':!:.envrc' ':!:**/.envrc')
if [ -n "$env_files" ]; then
    fail "tracked env file (secrets live in the gitignored .env.local):" "$env_files"
fi

# read_index <path>: sets blob to the path's stage 0 blob, or fails naming why the index holds
# none and returns 1; exits on a git error.
read_index() {
    local entries object
    entries=$(git ls-files -s -- ":(literal)$1") || exit
    object=$(awk '$3 == 0 { print $2 }' <<< "$entries")
    if [ -z "$object" ] && [ -n "$entries" ]; then
        fail "unmerged, so unchecked: $1"
        return 1
    elif [ -z "$object" ]; then
        fail "not in the index: $1"
        return 1
    fi
    blob=$(git cat-file blob "$object") || exit
}

header='^//! (Spec ([0-9]{2})|Specs ([0-9]{2}(, [0-9]{2})* and [0-9]{2}))[,:]'
# Mode, object, stage and path; a conflicted file has stages 1 to 3 and no stage 0.
staged=$(git ls-files -s -- '*.rs' ':!:build.rs' ':!:**/build.rs')
while IFS=$'\t' read -r entry file; do
    [ -n "$file" ] || continue
    read -r _ object stage <<< "$entry"
    if [ "$stage" != 0 ]; then
        fail "unmerged, so its spec header is unchecked: $file"
        continue
    fi
    first=$(git cat-file blob "$object" | sed -n 1p)
    if [[ ! $first =~ $header ]]; then
        fail "no spec header (AGENTS.md, Guidelines) on line 1 of $file"
        continue
    fi
    for spec in $(grep -oE '[0-9]{2}' <<< "${BASH_REMATCH[1]}"); do
        [ -n "$(git ls-files -- "specs/$spec-*.md")" ] || fail "no spec $spec, named by $file"
    done
done <<< "$staged"

# Clippy reads only the first clippy.toml up from a crate (Clippy book, Configuration), so a
# crate's repeats the root's lines after a comment line, adding only list entries or a tail.
configs=$(git ls-files -- '*/clippy.toml' | sort -u)
if read_index clippy.toml; then
    root=$blob
    while IFS= read -r config; do
        [ -n "$config" ] || continue
        read_index "$config" || continue
        awk 'NR == FNR { root[++n] = $0; next }
            FNR == 1 { if ($0 !~ /^#/) misplaced = 1; next }
            held < n && $0 == root[held + 1] { held++; next }
            held < n && root[held + 1] != "]" { misplaced = 1 }
            held < n && ($0 !~ /^([ \t]+[^ \t]|[ \t]*#)/ || $0 ~ /]|"""|'"'''"'/) { misplaced = 1 }
            END { exit misplaced || held < n }' <(printf '%s\n' "$root") <(printf '%s\n' "$blob") ||
            fail "$config does not extend clippy.toml from its line 2"
    done <<< "$configs"
fi

unset shared
for config in crates/{boot,config,pin,remote,seed,ui,update,wifi}/clippy.toml; do
    read_index "$config" || continue
    for key in disallowed-methods disallowed-types; do
        grep -qx "$key = \\[" <<< "$blob" || fail "$config sets no $key"
    done
    if [ -z "${shared+set}" ]; then
        shared=$blob
        reference=$config
    fi
    [ "$blob" = "$shared" ] || fail "$config differs from $reference"
done

# links <crate> <target> [cargo tree args]: whether the firmware's dependencies hold <crate>.
links() {
    local tree
    tree=$(cargo tree --locked --offline -p tender-fw-esp32p4 --target "$2" --prefix none "${@:3}") || exit
    grep -q "^$1 " <<< "$tree"
}
# firmware_features <target> [cargo tree args]: comma-wrapped resolved feature list of tender-fw-esp32p4.
firmware_features() {
    local target=$1 line
    shift
    line=$(cargo tree --locked --offline -p tender-fw-esp32p4 --target "$target" --depth 0 --edges normal -f "{f}" "$@" | sed -n 1p) || exit
    printf ',%s,\n' "$line"
}
default_features=$(firmware_features "$target")
if [[ $default_features == *,remote,* || $default_features == *,regtest,* || $default_features == *,fused,* ]]; then
    fail "the node's default build enables remote, regtest or fused ($default_features) (spec 05, Image)"
fi
if links tender-fw-remote "$target"; then
    fail "the node's image links tender-fw-remote (spec 05, Image)"
fi
# The same look with the features on, so a renamed crate or dropped implication cannot pass unseen.
links tender-fw-remote "$target" --features remote || fail "tender-fw-remote not found behind the remote feature"
regtest_features=$(firmware_features "$target" --features regtest)
if [[ $regtest_features != *,regtest,* || $regtest_features != *,remote,* ]]; then
    fail "the regtest feature does not enable both regtest and remote ($regtest_features) (spec 05, Image)"
fi
links tender-fw-remote "$target" --features regtest || fail "tender-fw-remote not found behind the regtest feature"
if links tender-fw-sim "$target" --all-features; then
    fail "the firmware links tender-fw-sim, the host's fake board (spec 00)"
fi
# A renamed simulator would pass the look above unseen.
cargo pkgid --locked --offline -p tender-fw-sim > /dev/null || fail "no package tender-fw-sim"

exit "$status"
