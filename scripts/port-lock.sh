#!/usr/bin/env bash
# port-lock.sh <port> [command...]: run the command holding the port's lock, or with none only check
# that nobody has it, as espflash takes the same lock itself when it opens the port (spec 05).
set -euo pipefail
port=${1:?no port given}
shift
exec 9<"$port"
if ! flock --nonblock 9; then
    echo "$port is held by another: the remote host program or a recipe (spec 05)" >&2
    exit 1
fi
if (($#)); then
    exec "$@"
fi
