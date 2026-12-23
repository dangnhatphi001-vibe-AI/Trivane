#!/bin/sh
# ShadowBrowser QA runner wrapper. All options pass through to qa.py.
#   scripts/qa.sh              full QA (build, tests, probe, GUI + RAM/CPU)
#   scripts/qa.sh --quick      env + fixture + CLI smoke only
# See docs/QA.md.
set -eu
cd "$(dirname "$0")/.."
exec python3 scripts/qa.py "$@"
