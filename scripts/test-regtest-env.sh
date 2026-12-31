#!/usr/bin/env bash
# Spec 05, Image: unit tests for scripts/regtest-env.sh and scripts/regtest-up.sh.
set -euo pipefail

script=$(cd "$(dirname "$0")" && pwd)/regtest-env.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

passed=0
fail() {
    echo "FAIL: $*" >&2
    exit 1
}

ok() {
    passed=$((passed + 1))
}

run_case() {
    out_file="$tmp/out"
    err_file="$tmp/err"
    rc=0
    "$script" "$@" >"$out_file" 2>"$err_file" || rc=$?
    out=$(<"$out_file")
    err=$(<"$err_file")
}

node_a=0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798
node_b=02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5

write_valid_regtest() {
    cat >"$1" <<EOF
# Comment line
TENDER_FW_VSS_URL='http://192.0.2.1:11111/vss'
TENDER_FW_ESPLORA_URL='http://192.0.2.1:11112'
TENDER_FW_RGS_URL='http://192.0.2.1:11113/snapshot/v2'
TENDER_FW_LSP_NODE_ID='$node_a'
TENDER_FW_LSP_ADDRESS='192.0.2.1:11114'
EOF
}

write_valid_local() {
    cat >"$1" <<EOF
TENDER_FW_VSS_URL='http://192.0.2.1:22221/vss'
TENDER_FW_ESPLORA_URL='http://192.0.2.1:22222'
TENDER_FW_RGS_URL='http://192.0.2.1:22223/snapshot/v2'
TENDER_FW_LSP_NODE_ID='$node_b'
TENDER_FW_LSP_ADDRESS='192.0.2.1:22224'
EOF
}

write_valid_regtest "$tmp/regtest"
write_valid_local "$tmp/local"
run_case "$tmp/regtest" "$tmp/local"
[ "$rc" -eq 0 ] || fail "case 1 exit $rc: $err"
expected=$(cat <<EOF
TENDER_FW_ESPLORA_URL=http://192.0.2.1:11112
TENDER_FW_LSP_ADDRESS=192.0.2.1:11114
TENDER_FW_LSP_NODE_ID=$node_a
TENDER_FW_RGS_URL=http://192.0.2.1:11113/snapshot/v2
TENDER_FW_VSS_URL=http://192.0.2.1:11111/vss
EOF
)
[ "$out" = "$expected" ] || fail "case 1 stdout mismatch: $out"
ok

run_case "$tmp/regtest" "$tmp/missing-local"
[ "$rc" -eq 0 ] || fail "case 2 exit $rc: $err"
ok

cat >"$tmp/local-vss" <<EOF
TENDER_FW_VSS_URL='http://192.0.2.1:11111/secret-path'
TENDER_FW_ESPLORA_URL='http://198.51.100.1:22222'
TENDER_FW_RGS_URL='http://198.51.100.1:22223/snapshot/v2'
TENDER_FW_LSP_NODE_ID='$node_b'
TENDER_FW_LSP_ADDRESS='198.51.100.1:22224'
EOF
run_case "$tmp/regtest" "$tmp/local-vss"
[ "$rc" -eq 1 ] || fail "case 3 expected exit 1, got $rc"
[[ $err == *TENDER_FW_VSS_URL* ]] || fail "case 3 missing var name: $err"
[[ $err != *secret-path* ]] || fail "case 3 leaked local value: $err"
ok

cat >"$tmp/regtest-norm" <<EOF
TENDER_FW_VSS_URL='http://192.0.2.1:11111/vss'
TENDER_FW_ESPLORA_URL='http://EXAMPLE.TEST.:80'
TENDER_FW_RGS_URL='http://192.0.2.1:11113/snapshot/v2'
TENDER_FW_LSP_NODE_ID='$node_a'
TENDER_FW_LSP_ADDRESS='192.0.2.1:11114'
EOF
cat >"$tmp/local-norm" <<EOF
TENDER_FW_ESPLORA_URL='http://example.test'
EOF
run_case "$tmp/regtest-norm" "$tmp/local-norm"
[ "$rc" -eq 1 ] || fail "case 4 expected exit 1, got $rc"
[[ $err == *TENDER_FW_ESPLORA_URL* ]] || fail "case 4 missing var name: $err"
ok

cat >"$tmp/local-node" <<EOF
TENDER_FW_LSP_NODE_ID='${node_a^^}'
EOF
run_case "$tmp/regtest" "$tmp/local-node"
[ "$rc" -eq 1 ] || fail "case 5 expected exit 1, got $rc"
[[ $err == *TENDER_FW_LSP_NODE_ID* ]] || fail "case 5 missing var name: $err"
ok

sed "s|snapshot/v2'|snapshot/v2/'|" "$tmp/regtest" >"$tmp/regtest-rgs-slash"
run_case "$tmp/regtest-rgs-slash" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 6 expected exit 1, got $rc"
[[ $err == *TENDER_FW_RGS_URL* && $err == *"trailing '/'"* ]] || fail "case 6 unexpected err: $err"
ok

sed "s|11112'|11112/'|" "$tmp/regtest" >"$tmp/regtest-esplora-slash"
run_case "$tmp/regtest-esplora-slash" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 7 expected exit 1, got $rc"
[[ $err == *TENDER_FW_ESPLORA_URL* && $err == *"trailing '/'"* ]] || fail "case 7 unexpected err: $err"
ok

grep -v '^TENDER_FW_RGS_URL=' "$tmp/regtest" >"$tmp/regtest-missing"
run_case "$tmp/regtest-missing" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 8a expected exit 1, got $rc"
[[ $err == *TENDER_FW_RGS_URL* ]] || fail "case 8a missing var name: $err"
sed "s|^TENDER_FW_RGS_URL=.*|TENDER_FW_RGS_URL=''|" "$tmp/regtest" >"$tmp/regtest-empty"
run_case "$tmp/regtest-empty" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 8b expected exit 1, got $rc"
[[ $err == *TENDER_FW_RGS_URL* ]] || fail "case 8b missing var name: $err"
ok

run_case "$tmp/does-not-exist" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 9 expected exit 1, got $rc"
[[ $err == *"not found"* ]] || fail "case 9 unexpected err: $err"
ok

printf "TENDER_FW_VSS_URL='http://198.51.100.1:22221/vss\n" >"$tmp/local-bad-quote"
run_case "$tmp/regtest" "$tmp/local-bad-quote"
[ "$rc" -eq 1 ] || fail "case 10a expected exit 1, got $rc"
[[ $err == *"unclosed single quote"* ]] || fail "case 10a unexpected err: $err"
printf "TENDER_FW_VSS_URL='not-a-url'\n" >"$tmp/local-bad-url"
run_case "$tmp/regtest" "$tmp/local-bad-url"
[ "$rc" -eq 1 ] || fail "case 10b expected exit 1, got $rc"
[[ $err == *TENDER_FW_VSS_URL* ]] || fail "case 10b unexpected err: $err"
ok

cat >"$tmp/regtest-dollar" <<EOF

  # indented comment
export TENDER_FW_VSS_URL='http://192.0.2.1:11111/vss\$literal'
TENDER_FW_ESPLORA_URL="http://192.0.2.1:11112" # inline comment
TENDER_FW_RGS_URL='http://192.0.2.1:11113/snapshot/v2'
TENDER_FW_LSP_NODE_ID='$node_a'
TENDER_FW_LSP_ADDRESS=192.0.2.1:11114
EOF
run_case "$tmp/regtest-dollar" "$tmp/local"
[ "$rc" -eq 0 ] || fail "case 11 exit $rc: $err"
eval "set -a; $out; set +a"
[ "$TENDER_FW_VSS_URL" = 'http://192.0.2.1:11111/vss$literal' ] || fail "case 11 literal \$ mismatch: $TENDER_FW_VSS_URL"
ok

cat >"$tmp/regtest-v6" <<EOF
TENDER_FW_VSS_URL='http://[::1]:11111/vss'
TENDER_FW_ESPLORA_URL='http://192.0.2.1:11112'
TENDER_FW_RGS_URL='http://192.0.2.1:11113/snapshot/v2'
TENDER_FW_LSP_NODE_ID='$node_a'
TENDER_FW_LSP_ADDRESS='192.0.2.1:11114'
EOF
cat >"$tmp/local-v6" <<EOF
TENDER_FW_VSS_URL='http://[0:0:0:0:0:0:0:1]:11111/vss'
EOF
run_case "$tmp/regtest-v6" "$tmp/local-v6"
[ "$rc" -eq 1 ] || fail "case 12 expected exit 1, got $rc"
[[ $err == *TENDER_FW_VSS_URL* ]] || fail "case 12 missing var name: $err"
ok

sed "s|http://192.0.2.1:11111|http://user@192.0.2.1:11111|" "$tmp/regtest" >"$tmp/regtest-userinfo-vss"
run_case "$tmp/regtest-userinfo-vss" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 13a expected exit 1, got $rc"
[[ $err == *TENDER_FW_VSS_URL* && $err == *userinfo* ]] || fail "case 13a unexpected err: $err"
sed "s|http://192.0.2.1:11112|http://user@192.0.2.1:11112|" "$tmp/regtest" >"$tmp/regtest-userinfo-esp"
run_case "$tmp/regtest-userinfo-esp" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 13b expected exit 1, got $rc"
[[ $err == *TENDER_FW_ESPLORA_URL* && $err == *userinfo* ]] || fail "case 13b unexpected err: $err"
ok

cat >"$tmp/regtest-https" <<EOF
TENDER_FW_VSS_URL='https://example.test:443/vss'
TENDER_FW_ESPLORA_URL='http://192.0.2.1:11112'
TENDER_FW_RGS_URL='http://192.0.2.1:11113/snapshot/v2'
TENDER_FW_LSP_NODE_ID='$node_a'
TENDER_FW_LSP_ADDRESS='192.0.2.1:11114'
EOF
cat >"$tmp/local-https" <<EOF
TENDER_FW_VSS_URL='https://example.test/vss'
EOF
run_case "$tmp/regtest-https" "$tmp/local-https"
[ "$rc" -eq 1 ] || fail "case 14 expected exit 1, got $rc"
[[ $err == *TENDER_FW_VSS_URL* ]] || fail "case 14 missing var name: $err"
ok

{
    cat "$tmp/regtest"
    echo "TENDER_FW_VSS_URL='http://192.0.2.1:11119/vss'"
} >"$tmp/regtest-dup"
run_case "$tmp/regtest-dup" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 15 expected exit 1, got $rc"
[[ $err == *duplicate* && $err == *TENDER_FW_VSS_URL* ]] || fail "case 15 unexpected err: $err"
ok

bad_prefix="04${node_a:2}"
sed "s|$node_a|$bad_prefix|" "$tmp/regtest" >"$tmp/regtest-bad-prefix"
run_case "$tmp/regtest-bad-prefix" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 16a expected exit 1, got $rc"
[[ $err == *TENDER_FW_LSP_NODE_ID* ]] || fail "case 16a unexpected err: $err"
sed "s|$node_a|02abcd|" "$tmp/regtest" >"$tmp/regtest-short-node"
run_case "$tmp/regtest-short-node" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 16b expected exit 1, got $rc"
[[ $err == *TENDER_FW_LSP_NODE_ID* ]] || fail "case 16b unexpected err: $err"
ok

sed "s|'http://192.0.2.1:11111/vss'|\"http://192.0.2.1:11111/\$FOO\"|" "$tmp/regtest" >"$tmp/regtest-dq-dollar"
run_case "$tmp/regtest-dq-dollar" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 17a expected exit 1, got $rc"
[[ $err == *TENDER_FW_VSS_URL* && $err == *"\$"* ]] || fail "case 17a unexpected err: $err"
sed "s|'http://192.0.2.1:11111/vss'|http://192.0.2.1:11111/\$FOO|" "$tmp/regtest" >"$tmp/regtest-uq-dollar"
run_case "$tmp/regtest-uq-dollar" "$tmp/local"
[ "$rc" -eq 1 ] || fail "case 17b expected exit 1, got $rc"
[[ $err == *TENDER_FW_VSS_URL* && $err == *"\$"* ]] || fail "case 17b unexpected err: $err"
printf "TENDER_FW_VSS_URL=\"http://198.51.100.1:22221/\$SECRET\"\n" >"$tmp/local-dq-dollar"
run_case "$tmp/regtest" "$tmp/local-dq-dollar"
[ "$rc" -eq 1 ] || fail "case 17c expected exit 1, got $rc"
[[ $err == *TENDER_FW_VSS_URL* && $err == *"\$"* ]] || fail "case 17c unexpected err: $err"
[[ $err != *SECRET* ]] || fail "case 17c leaked local value: $err"
printf "TENDER_FW_VSS_URL=http://198.51.100.1:22221/\$SECRET\n" >"$tmp/local-uq-dollar"
run_case "$tmp/regtest" "$tmp/local-uq-dollar"
[ "$rc" -eq 1 ] || fail "case 17d expected exit 1, got $rc"
[[ $err == *TENDER_FW_VSS_URL* && $err == *"\$"* ]] || fail "case 17d unexpected err: $err"
[[ $err != *SECRET* ]] || fail "case 17d leaked local value: $err"
ok

printf "TENDER_FW_LSP_ADDRESS='198.51.100.1:١١١١'\n" >"$tmp/local-unicode-port"
run_case "$tmp/regtest" "$tmp/local-unicode-port"
[ "$rc" -eq 1 ] || fail "case 18a expected exit 1, got $rc"
[[ $err == *TENDER_FW_LSP_ADDRESS* && $err != *Traceback* ]] || fail "case 18a unexpected err: $err"
printf "TENDER_FW_VSS_URL='\xff\xfe'\n" >"$tmp/local-bad-utf8"
run_case "$tmp/regtest" "$tmp/local-bad-utf8"
[ "$rc" -eq 1 ] || fail "case 18b expected exit 1, got $rc"
[[ $err == *UTF-8* && $err != *Traceback* ]] || fail "case 18b unexpected err: $err"
ok

up_script=$(cd "$(dirname "$0")" && pwd)/regtest-up.sh
cat >"$tmp/lsp-env" <<EOF
export REGTEST_ESPLORA_URL='http://192.0.2.10:4003'
export REGTEST_RGS_URL='http://192.0.2.10:4004/snapshot/v2'
export REGTEST_VSS_URL='http://192.0.2.10:4005/vss'
export REGTEST_LSP_P2P='192.0.2.10:10735'
export REGTEST_LSP_NODE_ID='$node_a'
EOF
out_env="$tmp/generated.env.regtest"
rc=0
"$up_script" --from-env "$tmp/lsp-env" --out "$out_env" --local-env "$tmp/local" >"$tmp/up-out" 2>"$tmp/up-err" || rc=$?
[ "$rc" -eq 0 ] || fail "case 19a exit $rc: $(<"$tmp/up-err")"
expected_up=$(cat <<EOF
TENDER_FW_VSS_URL='http://192.0.2.10:4005/vss'
TENDER_FW_ESPLORA_URL='http://192.0.2.10:4003'
TENDER_FW_RGS_URL='http://192.0.2.10:4004/snapshot/v2'
TENDER_FW_LSP_NODE_ID='$node_a'
TENDER_FW_LSP_ADDRESS='192.0.2.10:10735'
EOF
)
[ "$(<"$out_env")" = "$expected_up" ] || fail "case 19a generated env mismatch: $(<"$out_env")"
ok

grep -v '^export REGTEST_LSP_P2P=' "$tmp/lsp-env" >"$tmp/lsp-env-missing"
rc=0
"$up_script" --from-env "$tmp/lsp-env-missing" --out "$tmp/missing.env" --local-env "$tmp/local" >"$tmp/up-out" 2>"$tmp/up-err" || rc=$?
[ "$rc" -eq 1 ] || fail "case 19b expected exit 1, got $rc"
[[ $(<"$tmp/up-err") == *REGTEST_LSP_P2P* ]] || fail "case 19b missing key name: $(<"$tmp/up-err")"
[ ! -e "$tmp/missing.env" ] || fail "case 19b left output file behind"
[ -z "$(find "$tmp" -maxdepth 1 -name 'missing.env.tmp.*')" ] || fail "case 19b left temp file behind"
ok

rc=0
"$up_script" --bind 0.0.0.0 --flake "$tmp/no-repo" >"$tmp/up-out" 2>"$tmp/up-err" || rc=$?
[ "$rc" -eq 1 ] || fail "case 19c expected exit 1, got $rc"
[[ $(<"$tmp/up-err") == *"0.0.0.0"* ]] || fail "case 19c expected 0.0.0.0 refusal: $(<"$tmp/up-err")"
ok

# Symlinked --out preserves the link and updates its target.
printf "old\n" >"$tmp/real.env.regtest"
ln -s "$tmp/real.env.regtest" "$tmp/link.env.regtest"
rc=0
"$up_script" --from-env "$tmp/lsp-env" --out "$tmp/link.env.regtest" --local-env "$tmp/local" >"$tmp/up-out" 2>"$tmp/up-err" || rc=$?
[ "$rc" -eq 0 ] || fail "case 19d exit $rc: $(<"$tmp/up-err")"
[ -L "$tmp/link.env.regtest" ] || fail "case 19d broke worktree symlink"
[ "$(<"$tmp/real.env.regtest")" = "$expected_up" ] || fail "case 19d target mismatch"
ok

# Validation failure leaves an existing output file untouched and cleans up temp files.
sed "s|4003'|4003/'|" "$tmp/lsp-env" >"$tmp/lsp-env-bad"
rc=0
"$up_script" --from-env "$tmp/lsp-env-bad" --out "$tmp/real.env.regtest" --local-env "$tmp/local" >"$tmp/up-out" 2>"$tmp/up-err" || rc=$?
[ "$rc" -eq 1 ] || fail "case 19e expected exit 1, got $rc"
[ "$(<"$tmp/real.env.regtest")" = "$expected_up" ] || fail "case 19e overwrote valid env on failure"
[ -z "$(find "$tmp" -maxdepth 1 -name 'real.env.regtest.tmp.*')" ] || fail "case 19e left temp file behind"
ok

# Bad quoting in source produces a clean error without a Python traceback.
printf "export REGTEST_VSS_URL='unclosed\n" >"$tmp/lsp-env-quote"
rc=0
"$up_script" --from-env "$tmp/lsp-env-quote" --out "$tmp/quote.env" --local-env "$tmp/local" >"$tmp/up-out" 2>"$tmp/up-err" || rc=$?
[ "$rc" -eq 1 ] || fail "case 19f expected exit 1, got $rc"
[[ $(<"$tmp/up-err") == *"invalid quoting"* && $(<"$tmp/up-err") != *Traceback* ]] || fail "case 19f unexpected err: $(<"$tmp/up-err")"
ok

echo "regtest-env tests: $passed passed"
