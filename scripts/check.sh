#!/bin/sh
# Says whether the project is in order. The steps live in scripts/check.d/*.sh, sourced in name order, and use
# `run ID COMMAND...`; `full` is true when everything was asked for.
#
#   scripts/check.sh --fast    before committing: format, lint, types, unit tests, leaks
#   scripts/check.sh           everything
#   SKIP="web-visual" scripts/check.sh    leaves steps out, and says so
#
# A step whose tool is missing fails: nothing passes by not running.
LC_ALL=C; export LC_ALL
NO_COLOR=1; CARGO_TERM_COLOR=never; export NO_COLOR CARGO_TERM_COLOR
cd "$(dirname -- "$0")/.." || exit 2
case "${1:-}" in
  --fast) fast=1 ;;
  "") fast=0 ;;
  *) echo "usage: check.sh [--fast]" >&2; exit 2 ;;
esac
# Windows runners may only have `python`.
PYTHON=$(command -v python3 || command -v python || echo python3)
PYTHONUTF8=1; export PYTHONUTF8
failed=0
log=$(mktemp) || exit 2
trap 'rm -f "$log"' EXIT

full() { [ "$fast" = 0 ]; }

run() {
  id=$1; shift
  case " ${SKIP:-} " in *" $id "*) echo "skip  $id"; return 0 ;; esac
  if "$@" >"$log" 2>&1; then
    echo "ok    $id"
  else
    echo "FAIL  $id"
    tail -n 30 "$log" | sed 's/^/      /'
    failed=$((failed + 1))
  fi
}

for step in scripts/check.d/*.sh; do
  # shellcheck disable=SC1090
  [ -f "$step" ] && . "./$step"
done

[ "$failed" -eq 0 ] && { echo "all checks passed"; exit 0; }
echo "$failed check(s) failed"
exit 1
