#!/usr/bin/env bash
# Unit tests and shellcheck for .githooks/commit-msg.
set -euo pipefail
# Clear GIT_EDITOR so running under git commit -m/-F (which exports GIT_EDITOR=:) matches the default editor mode.
unset GIT_EDITOR

root=$(cd "$(dirname "$0")/.." && pwd)
hook="$root/.githooks/commit-msg"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

[ -x "$hook" ] || { echo "FAIL: $hook is not executable" >&2; exit 1; }
shellcheck "$hook" "$0"

passed=0
check() {
  local name=$1 want=$2 stderr=$3 status=0
  shift 3
  "$hook" "$@" 2>"$tmp/err" || status=$?
  if [ "$status" -ne "$want" ] || ! diff -u <(printf '%s' "$stderr") "$tmp/err"; then
    echo "FAIL: $name (${LC_ALL:-unset}): exit $status, wanted $want" >&2
    exit 1
  fi
  passed=$((passed + 1))
}

check_msg() {
  local name=$1 want=$2 stderr=$3 msg=$4
  printf '%b' "$msg" >"$tmp/msg"
  check "$name" "$want" "$stderr" "$tmp/msg"
}

repeat() {
  local count=$1 unit=$2 out='' i
  for ((i = 0; i < count; i++)); do
    out+="$unit"
  done
  printf '%s' "$out"
}

em_dash='\xe2\x80\x94'
e_acute='\xc3\xa9'
scissors='# ------------------------ >8 ------------------------'
a72="A$(repeat 71 a)"
a73="A$(repeat 72 a)"
a80="A$(repeat 79 a)"
e72=$(repeat 72 "$e_acute")
e73=$(repeat 73 "$e_acute")

for locale in C C.UTF-8; do
  export LC_ALL=$locale

  check_msg "plain subject" 0 "" "Add a hook\n"
  check_msg "subject and body" 0 "" "Add a hook\n\nIt checks messages.\n"
  check_msg "no final newline" 0 "" "Add a hook"
  check_msg "72 characters" 0 "" "${a72}\n"
  check_msg "72 two-byte characters" 0 "" "${e72}\n"
  check_msg "leading comment and blank line" 0 "" "# a comment\n\nAdd a hook\n"
  check_msg "comment on line 2" 0 "" "Add a hook\n# a comment\n\nBody\n"
  check_msg "rejected text in comments" 0 "" "Add a hook\n\n# ${em_dash} Generated with\n"
  check_msg "rejected text below scissors" 0 "" "Add a hook\n${scissors}\ndiff ${em_dash}\n+Co-Authored-By: Claude\n+Generated with\n"
  check_msg "human co-author" 0 "" "Add a hook\n\nCo-Authored-By: Alice <alice@example.com>\n"
  check_msg "prose generated with" 0 "" "Add a hook\n\nKeys are generated with the hardware RNG.\n"

  check_msg "colon after prose words" 0 "" "Update Spec 05: document socket transport\n"

  for prefix in 'fixup! ' 'squash! ' 'amend! ' 'Merge ' 'Revert "'; do
    check_msg "exempt ${prefix}" 0 "" "${prefix}${a80}.\n"
    check_msg "exempt lowercase/tag ${prefix}" 0 "" "${prefix}boot: add a hook\n"
  done

  check_msg "empty file" 1 $'commit-msg: subject line is empty\n' ""
  check_msg "comments only" 1 $'commit-msg: subject line is empty\n' "# a comment\n\n${scissors}\ndiff\n"
  check_msg "73 characters" 1 $'commit-msg: subject line is 73 characters, over 72\n' "${a73}\n"
  check_msg "73 two-byte characters" 1 $'commit-msg: subject line is 73 characters, over 72\n' "${e73}\n"
  check_msg "trailing period" 1 $'commit-msg: subject line ends with a period\n' "Add a hook.\n"
  check_msg "trailing period before whitespace" 1 $'commit-msg: subject line ends with a period\n' "Add a hook. \r\n"
  check_msg "lowercase subject start" 1 $'commit-msg: subject line starts with a lowercase letter\n' "add a hook\n"
  check_msg "capitalized prefix tag" 1 $'commit-msg: subject line has a conventional or subsystem prefix\n' "Fix: add a hook\n"
  check_msg "capitalized breaking tag" 1 $'commit-msg: subject line has a conventional or subsystem prefix\n' "Feat(ui)!: add a hook\n"
  check_msg "lowercase prefix tag" 1 \
    $'commit-msg: subject line starts with a lowercase letter\ncommit-msg: subject line has a conventional or subsystem prefix\n' \
    "boot: add a hook\n"
  check_msg "multi-subsystem prefix tag" 1 \
    $'commit-msg: subject line starts with a lowercase letter\ncommit-msg: subject line has a conventional or subsystem prefix\n' \
    "ui,boot: add a hook\n"
  check_msg "conventional type(scope) tag" 1 \
    $'commit-msg: subject line starts with a lowercase letter\ncommit-msg: subject line has a conventional or subsystem prefix\n' \
    "feat(ui): add a hook\n"
  for lead in '-' '/' ','; do
    check_msg "leading ${lead} is not a prefix" 0 "" "${lead}x: add a hook\n"
  done
  for lead in . _ 9; do
    check_msg "leading ${lead} is a prefix" 1 $'commit-msg: subject line has a conventional or subsystem prefix\n' \
      "${lead}x: add a hook\n"
  done
  check_msg "body on line 2" 1 $'commit-msg: line 2 is not blank\n' "Add a hook\nBody\n"
  check_msg "em dash in subject" 1 $'commit-msg: message contains an em dash (U+2014)\n' "Add ${em_dash} hook\n"
  check_msg "em dash in body" 1 $'commit-msg: message contains an em dash (U+2014)\n' "Add a hook\n\nBody ${em_dash} more\n"
  check_msg "generated with" 1 $'commit-msg: message contains \x27Generated with\x27\n' "Add a hook\n\ngenerated WITH a tool\n"
  check_msg "generated with emoji" 1 $'commit-msg: message contains \x27Generated with\x27\n' "Add a hook\n\n\xf0\x9f\xa4\x96 Generated with Claude\n"
  check_msg "fixup keeps the other rules" 1 \
    $'commit-msg: line 2 is not blank\ncommit-msg: message contains an em dash (U+2014)\ncommit-msg: message has an AI Co-Authored-By trailer\ncommit-msg: message contains \x27Generated with\x27\n' \
    "fixup! Add ${em_dash} hook\nGenerated with x\nCo-Authored-By: Claude\n"
  check_msg "amend keeps the other rules" 1 \
    $'commit-msg: line 2 is not blank\ncommit-msg: message contains an em dash (U+2014)\ncommit-msg: message has an AI Co-Authored-By trailer\ncommit-msg: message contains \x27Generated with\x27\n' \
    "amend! Add ${em_dash} hook\nGenerated with x\nCo-Authored-By: Claude\n"
  check_msg "every subject rule at once" 1 \
    $'commit-msg: subject line is 73 characters, over 72\ncommit-msg: subject line ends with a period\ncommit-msg: line 2 is not blank\n' \
    "${a72}.\nBody\n"

  for who in Claude Anthropic Gemini Google OpenAI Codex Cursor Copilot noreply@anthropic.com; do
    check_msg "co-author ${who}" 1 $'commit-msg: message has an AI Co-Authored-By trailer\n' \
      "Add a hook\n\nco-authored-by: ${who} <bot@example.com>\n"
  done
done

check "no argument" 1 $'commit-msg: usage: commit-msg <message-file>\n'
check "missing file" 1 $'commit-msg: cannot read message file: '"$tmp"$'/absent\n' "$tmp/absent"
check "directory" 1 $'commit-msg: cannot read message file: '"$tmp"$'\n' "$tmp"

# Non-interactive (-m/-F) commits pass GIT_EDITOR=: and keep '#' and scissors lines.
GIT_EDITOR=: check_msg "non-interactive hash on line 2" 1 $'commit-msg: line 2 is not blank\n' "Add a hook\n#[inline(never)]\n"
GIT_EDITOR=: check_msg "non-interactive hash em dash" 1 $'commit-msg: message contains an em dash (U+2014)\n' "Add a hook\n\n# ${em_dash}\n"
GIT_EDITOR=: check_msg "non-interactive scissors kept" 1 $'commit-msg: message contains an em dash (U+2014)\n' "Add a hook\n\n${scissors}\n${em_dash}\n"
GIT_EDITOR=: check_msg "non-interactive rust attribute body" 0 "" "Add a hook\n\n#[inline(never)] stays out of the frame.\n"

echo "commit-msg tests: $passed passed"
