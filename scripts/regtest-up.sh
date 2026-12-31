#!/usr/bin/env bash
# Spec 05, Image: start a regtest-vm flake app on the host LAN IPv4 and write .env.regtest.
set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)
repo_root=$(cd "$script_dir/.." && pwd)

offset="1000"
flake="${TENDER_FW_REGTEST_FLAKE:-}"
bind=""
out="$repo_root/.env.regtest"
from_env=""
local_env="$repo_root/.env.local"
tmp_out=""

cleanup() {
    if [ -n "$tmp_out" ]; then
        rm -f "$tmp_out"
    fi
}
trap cleanup EXIT

usage() {
    cat >&2 <<'EOF'
usage: regtest-up.sh [--flake DIR] [--offset N] [--bind IPV4] [--out FILE] [--from-env FILE] [--local-env FILE]
EOF
    exit 2
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --flake)
            [ "$#" -ge 2 ] || usage
            flake=$2
            shift 2
            ;;
        --offset)
            [ "$#" -ge 2 ] || usage
            offset=$2
            shift 2
            ;;
        --bind)
            [ "$#" -ge 2 ] || usage
            bind=$2
            shift 2
            ;;
        --out)
            [ "$#" -ge 2 ] || usage
            out=$2
            shift 2
            ;;
        --from-env)
            [ "$#" -ge 2 ] || usage
            from_env=$2
            shift 2
            ;;
        --local-env)
            [ "$#" -ge 2 ] || usage
            local_env=$2
            shift 2
            ;;
        -h | --help)
            usage
            ;;
        *)
            echo "regtest-up: unknown argument: $1" >&2
            usage
            ;;
    esac
done

detect_lan_ipv4() {
    local ip=""
    if command -v ip >/dev/null 2>&1; then
        ip=$(ip -4 route get 1.1.1.1 2>/dev/null | awk '{for (i = 1; i < NF; i++) if ($i == "src") { print $(i + 1); exit }}' || true)
    fi
    if [ -z "$ip" ] && command -v hostname >/dev/null 2>&1; then
        ip=$(hostname -I 2>/dev/null | awk '{for (i = 1; i <= NF; i++) if ($i ~ /^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$/ && $i !~ /^127\./) { print $i; exit }}' || true)
    fi
    if [ -z "$ip" ]; then
        echo "regtest-up: could not detect a host LAN IPv4 address; pass --bind IPV4" >&2
        exit 1
    fi
    printf '%s\n' "$ip"
}

validate_ipv4() {
    local ip=$1
    python3 - "$ip" <<'PY'
import ipaddress, sys
try:
    addr = ipaddress.IPv4Address(sys.argv[1])
except ValueError:
    print(f"regtest-up: invalid IPv4 address for --bind: {sys.argv[1]}", file=sys.stderr)
    sys.exit(1)
if addr.is_unspecified:
    print("regtest-up: --bind refuses 0.0.0.0: name a specific interface address", file=sys.stderr)
    sys.exit(1)
PY
}

render_regtest_env() {
    local src=$1 dst=$2
    python3 - "$src" "$dst" <<'PY'
import os, shlex, sys

src, dst = sys.argv[1], sys.argv[2]
MAPPING = (
    ("REGTEST_VSS_URL", "TENDER_FW_VSS_URL"),
    ("REGTEST_ESPLORA_URL", "TENDER_FW_ESPLORA_URL"),
    ("REGTEST_RGS_URL", "TENDER_FW_RGS_URL"),
    ("REGTEST_LSP_NODE_ID", "TENDER_FW_LSP_NODE_ID"),
    ("REGTEST_LSP_P2P", "TENDER_FW_LSP_ADDRESS"),
)

if not os.path.lexists(src):
    print(f"regtest-up: regtest env file not found: {src}", file=sys.stderr)
    sys.exit(1)

try:
    with open(src, encoding="utf-8") as handle:
        content = handle.read()
except UnicodeDecodeError:
    print(f"regtest-up: cannot decode {src} as UTF-8", file=sys.stderr)
    sys.exit(1)
except OSError as exc:
    print(f"regtest-up: cannot read {src}: {exc.strerror or exc}", file=sys.stderr)
    sys.exit(1)

values = {}
for lineno, line in enumerate(content.splitlines(), 1):
    stripped = line.strip()
    if not stripped or stripped.startswith("#"):
        continue
    if stripped.startswith("export "):
        stripped = stripped[7:].lstrip()
    key, sep, rest = stripped.partition("=")
    if not sep:
        continue
    try:
        tokens = shlex.split(rest)
    except ValueError as exc:
        print(f"regtest-up: {src}:{lineno}: invalid quoting: {exc}", file=sys.stderr)
        sys.exit(1)
    values[key.strip()] = tokens[0] if tokens else ""

missing = [src_key for src_key, _ in MAPPING if not values.get(src_key)]
if missing:
    print(f"regtest-up: {src}: missing required keys: {', '.join(missing)}", file=sys.stderr)
    sys.exit(1)

try:
    with open(dst, "w", encoding="utf-8") as handle:
        for src_key, dst_key in MAPPING:
            val = values[src_key]
            if "'" in val:
                print(f"regtest-up: {src_key} contains a single quote", file=sys.stderr)
                sys.exit(1)
            handle.write(f"{dst_key}='{val}'\n")
except OSError as exc:
    print(f"regtest-up: cannot write {dst}: {exc.strerror or exc}", file=sys.stderr)
    sys.exit(1)
PY
}

if [ -n "$from_env" ]; then
    env_file=$from_env
else
    if ! [[ $offset =~ ^[0-9]+$ ]]; then
        echo "regtest-up: --offset must be a non-negative integer, not $offset" >&2
        exit 2
    fi
    if [ -z "$bind" ]; then
        bind=$(detect_lan_ipv4)
    fi
    validate_ipv4 "$bind"

    if [ -z "$flake" ]; then
        echo "regtest-up: pass --flake DIR or set TENDER_FW_REGTEST_FLAKE to the flake directory providing #regtest-vm" >&2
        exit 2
    fi
    case "$flake" in
        /*) resolved_flake=$flake ;;
        *) resolved_flake="$repo_root/$flake" ;;
    esac
    if [ ! -d "$resolved_flake" ] || [ ! -f "$resolved_flake/flake.nix" ]; then
        echo "regtest-up: regtest flake not found at $resolved_flake" >&2
        exit 1
    fi

    echo "regtest-up: starting regtest-vm from $resolved_flake (--client-bind $bind --offset $offset)..." >&2
    env_file=$(nix run "$resolved_flake#regtest-vm" -- up --client-bind "$bind" --offset "$offset" | tail -n 1)
    if [ -z "$env_file" ] || [ ! -f "$env_file" ]; then
        echo "regtest-up: regtest-vm did not report a readable env file" >&2
        exit 1
    fi
fi

# Resolve a symlinked .env.regtest (as in a git worktree) so mv updates its target without breaking the link.
target=$out
if [ -L "$out" ]; then
    target=$(realpath -m "$out")
fi
tmp_out="${target}.tmp.$$"

render_regtest_env "$env_file" "$tmp_out"

if [ -e "$local_env" ]; then
    "$script_dir/regtest-env.sh" "$tmp_out" "$local_env" >/dev/null
else
    "$script_dir/regtest-env.sh" "$tmp_out" >/dev/null
fi

mv "$tmp_out" "$target"
tmp_out=""

echo "wrote $out from $env_file"
