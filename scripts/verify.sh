#!/bin/sh
# Engine verification: run the real-engine integration tests and FAIL
# (instead of skipping) when Servo/CEF are not built on this machine.
# Referenced by crates/shadowbrowser/tests/engines.rs.
#
#   scripts/verify.sh            engines tests only
#   scripts/verify.sh --full     full QA first, then engines with requirement
set -eu
cd "$(dirname "$0")/.."

CARGO="${CARGO:-}"
if [ -z "$CARGO" ]; then
  if command -v cargo >/dev/null 2>&1; then
    CARGO=cargo
  elif [ -x "$HOME/.cargo/bin/cargo" ]; then
    CARGO="$HOME/.cargo/bin/cargo"
  else
    echo "verify: cargo not found (install rustup or set CARGO)" >&2
    exit 1
  fi
fi

if [ "${1:-}" = "--full" ]; then
  shift
  python3 scripts/qa.py --require-engines "$@"
  exit $?
fi

# CEF's CefInitialize fails without a display; give it Xvfb when headless.
if [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ] \
   && command -v xvfb-run >/dev/null 2>&1; then
  SHADOW_REQUIRE_ENGINES=1 xvfb-run -a -s "-screen 0 1280x800x24" \
    "$CARGO" test -p shadowbrowser --test engines -- --nocapture
else
  SHADOW_REQUIRE_ENGINES=1 "$CARGO" test -p shadowbrowser --test engines -- --nocapture
fi
