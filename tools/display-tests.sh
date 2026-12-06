#!/usr/bin/env bash
# Run the tests marked #[ignore = "needs a GTK display"], each in a process of
# its own: GTK refuses to be initialised from a second test thread, so one
# `cargo test -- --ignored` run fails every one of them after the first.
# The ordinary `cargo test` gate skips them, which is how the #40 focus
# regression went unnoticed.
#
#   tools/display-tests.sh                 every GTK display test, once
#   tools/display-tests.sh focus           only those whose name contains "focus"
#   tools/display-tests.sh --repeat 10 …   each one ten times (flakes show up)
#   tools/display-tests.sh --xvfb …        under a private Xvfb even with a display
#
# With no DISPLAY and no WAYLAND_DISPLAY (or with --xvfb), each run gets its
# own `xvfb-run`. Otherwise the tests use the display already there: a nested
# or headless compositor such as `cage`, never the desktop you work in.
# Extra cargo flags go in CARGO_TEST_FLAGS, e.g. CARGO_TEST_FLAGS=--offline.
set -euo pipefail
cd "$(dirname "$0")/.."

repeat=1
xvfb=
filters=()
while [ $# -gt 0 ]; do
  case "$1" in
    --repeat) repeat="$2"; shift 2 ;;
    --xvfb) xvfb=1; shift ;;
    -h|--help) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) filters+=("$1"); shift ;;
  esac
done
if [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
  xvfb=1
fi

read -r -a flags <<<"${CARGO_TEST_FLAGS:-}"
export GTK_A11Y=${GTK_A11Y:-none}

# The functions carrying the marker, matched against the harness's full names
# so a new display test is picked up without being listed here. Each is kept
# as "<module of its file>|<fn>": a test elsewhere that happens to share the
# function's name is not a display test and must not be picked up with it.
marked=()
while read -r file fn; do
  mod=${file#src/}
  mod=${mod%/mod}
  case "$mod" in main | lib) mod= ;; esac
  marked+=("${mod//\//::}|$fn")
done < <(grep -rnA3 --include='*.rs' '#\[ignore = "needs a GTK display"\]' src \
  | sed -nE 's/^(src\/.+)\.rs-[0-9]+-\s*(pub(\([a-z]+\))? )?fn ([a-z0-9_]+).*/\1 \4/p' \
  | sort -u)
[ ${#marked[@]} -gt 0 ] || { echo "no GTK display tests found" >&2; exit 1; }

# A harness name belongs to a marked function when it ends in that function
# and sits under the module of the file that marks it (an inline `mod tests`
# adds its own segment in between).
is_marked() {
  local m mod fn
  for m in "${marked[@]}"; do
    mod=${m%%|*} fn=${m#*|}
    if [ -z "$mod" ]; then
      [[ "$1" == "$fn" || "$1" == *"::$fn" ]] && return 0
    else
      [[ "$1" == "$mod::"* && "$1" == *"::$fn" ]] && return 0
    fi
  done
  return 1
}

cargo test "${flags[@]}" --no-run
mapfile -t all < <(cargo test "${flags[@]}" -q -- --ignored --list 2>/dev/null | sed -n 's/: test$//p')

tests=()
for name in "${all[@]}"; do
  is_marked "$name" || continue
  if [ ${#filters[@]} -gt 0 ]; then
    hit=
    for f in "${filters[@]}"; do [[ "$name" == *"$f"* ]] && hit=1; done
    [ -n "$hit" ] || continue
  fi
  tests+=("$name")
done
[ ${#tests[@]} -gt 0 ] || { echo "no GTK display test matches: ${filters[*]}" >&2; exit 1; }

# -a probes for a free number and can race another xvfb-run started at the
# same moment, landing two runs on one server; -d (where xvfb-run has it)
# lets Xvfb pick the number itself.
# The help text is captured rather than piped into `grep -q`: under pipefail
# grep's early exit leaves xvfb-run with SIGPIPE, and the pipeline then fails
# even when the option is there.
auto=-a
case "$(xvfb-run --help 2>&1 || true)" in
  *--auto-display*) auto=-d ;;
esac

run() {
  if [ -n "$xvfb" ]; then
    xvfb-run "$auto" -s '-screen 0 1280x1024x24' "$@"
  else
    "$@"
  fi
}

log=$(mktemp)
trap 'rm -f "$log"' EXIT
failed=()
passes=0
for ((i = 1; i <= repeat; i++)); do
  for t in "${tests[@]}"; do
    if run cargo test "${flags[@]}" -q -- --ignored --exact "$t" >"$log" 2>&1 \
      && grep -q '^test result: ok\. 1 passed' "$log"; then
      passes=$((passes + 1))
      echo "ok      [$i/$repeat] $t"
    else
      failed+=("[$i/$repeat] $t")
      echo "FAILED  [$i/$repeat] $t"
      sed -n '/^---- .* stdout ----$/,/^failures:$/p' "$log" | sed 's/^/        /'
    fi
  done
done

echo "$passes passed, ${#failed[@]} failed (${#tests[@]} tests x $repeat)"
[ ${#failed[@]} -eq 0 ]
