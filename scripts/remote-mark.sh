#!/usr/bin/env bash
# remote-mark.sh <absent|present> <image>: fails unless the image lacks, or holds, the remote
# image's mark (spec 05, Image), or if it cannot be read.
set -euo pipefail

want=$1 image=$2
# LC_ALL=C, as an image is no valid UTF-8.
LC_ALL=C grep -qF TENDER-FW-REMOTE -- "$image" && rc=0 || rc=$?
case $want:$rc in
    absent:1 | present:0) ;;
    absent:0) echo "$image is the remote image, never flashed as the node or signed" >&2; exit 1 ;;
    present:1) echo "$image lacks the remote image's mark, TENDER-FW-REMOTE" >&2; exit 1 ;;
    *) echo "looking for the remote image's mark, $want in $image: grep failed with $rc" >&2; exit 1 ;;
esac
