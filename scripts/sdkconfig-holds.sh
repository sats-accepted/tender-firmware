#!/usr/bin/env bash
# sdkconfig-holds.sh <sdkconfig> <defaults>: fails unless a build's sdkconfig holds every default,
# as esp-idf-sys skips a defaults file it does not find without an error (spec 04, Evidence).
set -euo pipefail

sdkconfig=$1 defaults=$2
[ -r "$sdkconfig" ] || { echo "no sdkconfig to check at $sdkconfig" >&2; exit 1; }
# Kconfig writes an option set to n as "# CONFIG_X is not set".
wanted=$(sed -nE 's/^(CONFIG_[A-Z0-9_]+)=n$/# \1 is not set/p; t; /^CONFIG_/p' "$defaults")
[ -n "$wanted" ] || { echo "no defaults in $defaults" >&2; exit 1; }
missing=$(grep -vxFf "$sdkconfig" <<< "$wanted") && rc=0 || rc=$?
case $rc in
    0) printf '%s lacks these defaults:\n%s\n' "$sdkconfig" "$missing" >&2; exit 1 ;;
    1) ;;
    *) echo "comparing $sdkconfig with $defaults failed with $rc" >&2; exit "$rc" ;;
esac
