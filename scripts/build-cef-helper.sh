#!/usr/bin/env bash
# ShadowBrowser CEF helper rebuild: native/cef/shadow_cef.cc -> dist/cef/shadow-cef
#
#   scripts/build-cef-helper.sh              rebuild + install + checksum
#   scripts/build-cef-helper.sh --check      preflight only (writes nothing)
#   scripts/build-cef-helper.sh --dry-run    print the plan (writes nothing)
#   scripts/build-cef-helper.sh --jobs 4     parallel compile jobs
#
# Safety properties (see docs/CEF-HELPER-BUILD.md):
#   * Validates the CEF distribution (include/, libcef_dll/, Release/libcef.so)
#     before compiling anything.
#   * Builds into a fresh temp dir under target/ and links to a temp file in
#     the output directory; the installed helper is replaced by an atomic
#     rename only after the new binary passes ELF/RUNPATH/checksum checks.
#     A failed build never touches the previously installed helper.
#   * Never deletes recursively: cleanup removes only files inside the
#     validated temp build dir it created, plus its own temp output file.
#   * Runtime symlinks next to the helper (dist/cef/libcef.so -> engines/...)
#     are only created when missing; existing entries are never overwritten.
#   * Writes dist/cef/shadow-cef.sha256 and verifies it with sha256sum -c.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD
SRC_REL="native/cef/shadow_cef.cc"
OUT_REL="dist/cef/shadow-cef"

# ---------------------------------------------------------------- options
check_only=0
dry_run=0
link_runtime=1
checksum_libcef=0
write_checksum=1
jobs=""
cxx=${CXX:-g++}
cef_root_opt=${CEF_ROOT:-}
out_opt=""

usage() {
  cat <<'EOF'
Usage: scripts/build-cef-helper.sh [options]

  --check              preflight only: validate CEF tree, print checksums
  --dry-run            print build plan; write nothing
  --jobs N             parallel compile jobs (default: nproc, capped at 8)
  --cxx CMD            C++ compiler command (default: $CXX or g++)
  --cef-root DIR       CEF binary distribution dir
                       (default: $CEF_ROOT, else first sorted
                        engines/chromium/cef_binary_* with Release/libcef.so)
  --out PATH           output helper path inside the repo
                       (default: dist/cef/shadow-cef)
  --no-link-runtime    do not create missing runtime symlinks next to helper
  --checksum-libcef    also SHA-256 the ~1.4 GiB libcef.so (slow-ish, opt-in)
  --no-checksum-file   do not write <out>.sha256 sidecar
  -h, --help           this help

Environment:
  CXX                          compiler (same as --cxx)
  CEF_ROOT                     CEF distribution dir (same as --cef-root)
  SHADOW_CEF_LIBCEF_SHA256     if set, libcef.so must match this SHA-256
EOF
}

die()  { printf 'build-cef-helper: %s\n' "$*" >&2; exit 1; }
warn() { printf 'build-cef-helper: warning: %s\n' "$*" >&2; }
info() { printf '%s\n' "$*"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --check) check_only=1 ;;
    --dry-run) dry_run=1 ;;
    --jobs)
      [ $# -ge 2 ] || die "--jobs needs a number"
      jobs=$2; shift ;;
    --jobs=*) jobs=${1#--jobs=} ;;
    --cxx)
      [ $# -ge 2 ] || die "--cxx needs a command"
      cxx=$2; shift ;;
    --cxx=*) cxx=${1#--cxx=} ;;
    --cef-root)
      [ $# -ge 2 ] || die "--cef-root needs a directory"
      cef_root_opt=$2; shift ;;
    --cef-root=*) cef_root_opt=${1#--cef-root=} ;;
    --out)
      [ $# -ge 2 ] || die "--out needs a path"
      out_opt=$2; shift ;;
    --out=*) out_opt=${1#--out=} ;;
    --no-link-runtime) link_runtime=0 ;;
    --checksum-libcef) checksum_libcef=1 ;;
    --no-checksum-file) write_checksum=0 ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1 (try --help)" ;;
  esac
  shift
done

[ "$(uname -s)" = "Linux" ] || die "only Linux is supported (uname: $(uname -s))"

if [ -z "$jobs" ]; then
  jobs=$(nproc 2>/dev/null || echo 2)
  [ "$jobs" -gt 8 ] && jobs=8
fi
case "$jobs" in
  ''|*[!0-9]*) die "--jobs must be a positive integer: $jobs" ;;
esac
[ "$jobs" -ge 1 ] || die "--jobs must be >= 1"

command -v sha256sum >/dev/null 2>&1 || die "sha256sum not found in PATH"
command -v "$cxx" >/dev/null 2>&1 || \
  die "C++ compiler not found: $cxx (install g++ or set CXX / --cxx)"

sha256_of() { sha256sum "$1" | cut -d' ' -f1; }
human() {
  awk -v b="$1" 'BEGIN {
    split("B KiB MiB GiB TiB", u, " "); i = 1
    while (b >= 1024 && i < 5) { b /= 1024; i++ }
    if (i == 1) printf "%d %s", b, u[i]; else printf "%.2f %s", b, u[i]
  }'
}

# ---------------------------------------------------------------- CEF tree
# Same discovery rule as shadow-core EnginePaths::find_cef_root and
# scripts/package.sh: first sorted engines/chromium/cef_binary_* that
# contains Release/libcef.so.
cef_root=""
if [ -n "$cef_root_opt" ]; then
  cef_root=$cef_root_opt
else
  for d in engines/chromium/cef_binary_*; do
    if [ -f "$d/Release/libcef.so" ]; then cef_root=$d; break; fi
  done
  [ -n "$cef_root" ] || die "no CEF distribution found under engines/chromium/cef_binary_*/Release/libcef.so (set CEF_ROOT or --cef-root)"
fi
[ -d "$cef_root" ] || die "CEF root is not a directory: $cef_root"
cef_root=$(cd "$cef_root" && pwd)

missing=0
require_file() { # path label
  if [ -f "$1" ]; then
    info "  ok      $2 ($1)"
  else
    info "  MISSING $2 ($1)"
    missing=1
  fi
}

info "ShadowBrowser CEF helper build"
info "  root:     $ROOT"
info "  source:   $SRC_REL"
info "  cef root: $cef_root"
info "  compiler: $cxx ($("$cxx" --version 2>/dev/null | head -n 1))"
info "  jobs:     $jobs"

require_file "$ROOT/$SRC_REL" "helper source"
require_file "$ROOT/native/cef/third_party/nlohmann/json.hpp" "nlohmann/json.hpp"
for h in cef_app.h cef_browser.h cef_client.h cef_version.h \
         base/cef_bind.h wrapper/cef_helpers.h wrapper/cef_closure_task.h; do
  require_file "$cef_root/include/$h" "CEF header include/$h"
done
require_file "$cef_root/libcef_dll/wrapper/libcef_dll_wrapper.cc" "libcef_dll wrapper"
require_file "$cef_root/libcef_dll/transfer_util.cc" "libcef_dll transfer_util"
require_file "$cef_root/Release/libcef.so" "libcef.so"
require_file "$cef_root/Resources/icudtl.dat" "CEF icudtl.dat"
require_file "$cef_root/Resources/resources.pak" "CEF resources.pak"
[ "$missing" -eq 0 ] || die "preflight incomplete (see MISSING above); nothing written"

cef_version=$(sed -n 's/^#define CEF_VERSION "\([^"]*\)".*/\1/p' \
  "$cef_root/include/cef_version.h" | head -n 1)
[ -n "$cef_version" ] || cef_version="(unknown, no CEF_VERSION in cef_version.h)"
info "  cef:      $cef_version"
info "  libcef:   $(human "$(stat -c '%s' "$cef_root/Release/libcef.so")")"

# Wrapper translation units: the whole libcef_dll tree, exactly like the
# upstream libcef_dll_wrapper static library. Unused parts are dropped at
# link time via -ffunction-sections + --gc-sections.
mapfile -t wrapper_srcs < <(find "$cef_root/libcef_dll" -name '*.cc' -type f | sort)
[ "${#wrapper_srcs[@]}" -ge 50 ] || \
  die "suspiciously few libcef_dll sources (${#wrapper_srcs[@]}); wrong CEF tree?"
info "  wrapper:  ${#wrapper_srcs[@]} libcef_dll .cc files + $SRC_REL"

# ---------------------------------------------------------------- output
out_rel=${out_opt:-$OUT_REL}
case "$out_rel" in
  /*) out_abs=$out_rel ;;
  *)  out_abs="$ROOT/$out_rel" ;;
esac
# Normalise without requiring the file to exist, then confine to the repo:
# this script must never overwrite anything outside the ShadowBrowser tree.
out_dir=$(dirname "$out_abs")
out_base=$(basename "$out_abs")
out_dir_abs=$(realpath -m "$out_dir")
out_abs="$out_dir_abs/$out_base"
case "$out_abs" in
  "$ROOT"/*) ;;
  *) die "--out must stay inside the repo ($ROOT): $out_abs" ;;
esac
[ "$out_abs" != "$ROOT/$SRC_REL" ] || die "--out must not overwrite the source"
if [ -L "$out_abs" ]; then
  die "--out is a symlink ($out_abs -> $(readlink "$out_abs")); refusing to replace it"
fi
info "  output:   ${out_abs#"$ROOT"/}"

# ---------------------------------------------------------------- checksums (inputs)
src_sha=$(sha256_of "$ROOT/$SRC_REL")
ver_sha=$(sha256_of "$cef_root/include/cef_version.h")
info "  sha256 $SRC_REL: $src_sha"
info "  sha256 include/cef_version.h: $ver_sha"
if [ -f "$out_abs" ]; then
  info "  sha256 current ${out_abs#"$ROOT"/}: $(sha256_of "$out_abs")"
fi

if [ "$checksum_libcef" -eq 1 ] || [ -n "${SHADOW_CEF_LIBCEF_SHA256:-}" ]; then
  info "  hashing libcef.so (opt-in / pinned) ..."
  libcef_sha=$(sha256_of "$cef_root/Release/libcef.so")
  info "  sha256 Release/libcef.so: $libcef_sha"
  if [ -n "${SHADOW_CEF_LIBCEF_SHA256:-}" ] && \
     [ "$libcef_sha" != "$SHADOW_CEF_LIBCEF_SHA256" ]; then
    die "libcef.so checksum mismatch: got $libcef_sha, expected $SHADOW_CEF_LIBCEF_SHA256"
  fi
fi

# ------------------------------------------------- runtime symlinks (plan)
# The helper NEEDs libcef.so and has RUNPATH=$ORIGIN, so the runtime files
# must sit next to it. In the dev tree they are relative symlinks into
# engines/ (libcef.so stored once); see docs/PACKAGING.md.
runtime_entries=(
  "libcef.so:Release/libcef.so"
  "chrome-sandbox:Release/chrome-sandbox"
  "libvk_swiftshader.so:Release/libvk_swiftshader.so"
  "libvulkan.so.1:Release/libvulkan.so.1"
  "v8_context_snapshot.bin:Release/v8_context_snapshot.bin"
  "vk_swiftshader_icd.json:Release/vk_swiftshader_icd.json"
  "icudtl.dat:Resources/icudtl.dat"
  "resources.pak:Resources/resources.pak"
  "chrome_100_percent.pak:Resources/chrome_100_percent.pak"
  "chrome_200_percent.pak:Resources/chrome_200_percent.pak"
  "locales:Resources/locales"
  "Resources:Resources"
)

plan_runtime_links() {
  local entry name rel target link
  for entry in "${runtime_entries[@]}"; do
    name=${entry%%:*}; rel=${entry#*:}
    target="$cef_root/$rel"
    link="$out_dir_abs/$name"
    [ -e "$target" ] || { warn "CEF runtime piece absent, skipping: $rel"; continue; }
    if [ -L "$link" ]; then
      if [ -e "$link" ]; then
        info "  ok      $name -> $(readlink "$link")"
      else
        die "$link is a dangling symlink (-> $(readlink "$link")); fix or remove it manually, refusing to overwrite"
      fi
    elif [ -e "$link" ]; then
      info "  ok      $name (real file/dir, left as-is)"
    elif [ "$link_runtime" -eq 1 ]; then
      info "  link    $name -> $(realpath -m --relative-to="$out_dir_abs" "$target") (will create)"
    else
      warn "$name missing next to helper and --no-link-runtime given; helper may not start"
    fi
  done
}

info "Runtime layout next to helper:"
plan_runtime_links

if [ "$check_only" -eq 1 ]; then
  info "check: preflight complete, nothing written"
  exit 0
fi

if [ "$dry_run" -eq 1 ]; then
  info "Dry run: nothing written. Planned build:"
  info "  compile ${#wrapper_srcs[@]} wrapper files + $SRC_REL with $cxx -std=c++20 -O2 (jobs=$jobs)"
  info "  link    -L$cef_root/Release -lcef -Wl,-rpath,\$ORIGIN -> temp file in ${out_dir_abs#"$ROOT"/}/"
  info "  verify  ELF NEEDED libcef.so, RUNPATH \$ORIGIN, ldd clean, sha256"
  info "  install atomic rename -> ${out_abs#"$ROOT"/} (+ .sha256 sidecar)"
  exit 0
fi

# ---------------------------------------------------------------- build
mkdir -p "$ROOT/target" "$out_dir_abs"
build_dir=$(mktemp -d "$ROOT/target/.cef-helper-build.XXXXXX")
tmp_out="$out_dir_abs/.${out_base}.tmp.$$"
tmp_sum="$out_dir_abs/.${out_base}.sha256.tmp.$$"

cleanup() {
  # Only ever delete inside the temp dir this run created (pattern-checked),
  # plus this run's own temp files. No recursive delete of anything else.
  case "$build_dir" in
    "$ROOT"/target/.cef-helper-build.*)
      if [ -d "$build_dir" ]; then
        find "$build_dir" -type f -delete
        find "$build_dir" -depth -type d -empty -delete
      fi
      ;;
    *) warn "refusing cleanup of unexpected build dir: $build_dir" ;;
  esac
  rm -f "$tmp_out" "$tmp_sum"
}
trap cleanup EXIT

# Create missing runtime symlinks (never overwrite; checked again here
# because plan_runtime_links only reported).
if [ "$link_runtime" -eq 1 ]; then
  for entry in "${runtime_entries[@]}"; do
    name=${entry%%:*}; rel=${entry#*:}
    target="$cef_root/$rel"; link="$out_dir_abs/$name"
    [ -e "$target" ] || continue
    if [ ! -e "$link" ] && [ ! -L "$link" ]; then
      ln -s "$(realpath -m --relative-to="$out_dir_abs" "$target")" "$link"
      info "  linked  $name -> $(readlink "$link")"
    fi
  done
fi

export ROOT cef_root build_dir cxx
compile_one() {
  local src=$1 obj
  obj="$build_dir/$(printf '%s' "$src" | sha256sum | cut -c1-16)-$(basename "$src" .cc).o"
  # CEF wrapper flags follow cmake/cef_variables.cmake (C++20, hidden
  # visibility, fortify, stack protector) except -fno-exceptions/-fno-rtti:
  # shadow_cef.cc and nlohmann/json need exceptions, so the whole helper is
  # built with them enabled, like the previously shipped binary.
  "$cxx" -std=c++20 -O2 -DNDEBUG \
    -DWRAPPING_CEF_SHARED -D__STDC_CONSTANT_MACROS -D__STDC_FORMAT_MACROS \
    -D_FILE_OFFSET_BITS=64 \
    -U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=2 \
    -fPIC -fvisibility=hidden -fvisibility-inlines-hidden \
    -fno-strict-aliasing -fstack-protector --param=ssp-buffer-size=4 \
    -funwind-tables -ffunction-sections -fdata-sections \
    -pthread -pipe \
    -Wall -Wno-unused-parameter -Wno-missing-field-initializers \
    -Wno-comment -Wno-deprecated-declarations \
    -I"$cef_root" -I"$ROOT/native/cef" \
    -c "$src" -o "$obj"
}
export -f compile_one

info "Compiling $(( ${#wrapper_srcs[@]} + 1 )) translation units (jobs=$jobs) ..."
start_s=$(date +%s)
printf '%s\0' "${wrapper_srcs[@]}" "$ROOT/$SRC_REL" \
  | xargs -0 -P "$jobs" -n 1 bash -c 'compile_one "$1"' _
mapfile -t objects < <(find "$build_dir" -name '*.o' -type f | sort)
[ "${#objects[@]}" -eq $(( ${#wrapper_srcs[@]} + 1 )) ] || \
  die "expected $(( ${#wrapper_srcs[@]} + 1 )) objects, got ${#objects[@]}"
info "  compiled in $(( $(date +%s) - start_s ))s"

info "Linking ${out_abs#"$ROOT"/} ..."
"$cxx" -pthread -fPIC \
  -Wl,-rpath,'$ORIGIN' -Wl,-z,relro -Wl,-z,now -Wl,-z,noexecstack \
  -Wl,--as-needed -Wl,--gc-sections -Wl,-O1 \
  "${objects[@]}" \
  -L"$cef_root/Release" -lcef -ldl \
  -o "$tmp_out"
chmod +x "$tmp_out"

# ---------------------------------------------------------------- verify
info "Verifying new helper before install ..."
if command -v readelf >/dev/null 2>&1; then
  dyn=$(readelf -d "$tmp_out")
  printf '%s\n' "$dyn" | grep -q 'NEEDED.*\[libcef\.so\]' \
    || die "new helper does not NEED libcef.so; not installed"
  printf '%s\n' "$dyn" | grep -q 'RUNPATH.*\[\$ORIGIN\]' \
    || die "new helper RUNPATH is not \$ORIGIN; not installed"
  info "  ok      NEEDED libcef.so, RUNPATH \$ORIGIN"
else
  warn "readelf not found; skipping ELF checks"
fi
if command -v ldd >/dev/null 2>&1; then
  # tmp_out sits in the output dir, so $ORIGIN resolution is the real one.
  if ldd "$tmp_out" 2>/dev/null | grep -q 'not found'; then
    ldd "$tmp_out" | grep 'not found' >&2 || true
    die "new helper has unresolved libraries (see above); not installed"
  fi
  info "  ok      ldd: no unresolved libraries"
fi

new_sha=$(sha256_of "$tmp_out")
new_size=$(stat -c '%s' "$tmp_out")
info "  ok      sha256 $new_sha ($(human "$new_size"))"

# ---------------------------------------------------------------- install
mv -f "$tmp_out" "$out_abs"
info "Installed ${out_abs#"$ROOT"/} ($(human "$new_size"), CEF $cef_version)"

if [ "$write_checksum" -eq 1 ]; then
  printf '%s  %s\n' "$new_sha" "$out_base" > "$tmp_sum"
  mv -f "$tmp_sum" "$out_abs.sha256"
  ( cd "$out_dir_abs" && sha256sum -c "$out_base.sha256" >/dev/null ) \
    || die "checksum verification failed for $out_base.sha256"
  info "Checksum ${out_abs#"$ROOT"/}.sha256 verified (sha256sum -c ok)"
fi

info "Done. Probe it with: shadowbrowser probe cef <url> --out /tmp/probe-cef.png (see docs/CEF-HELPER-BUILD.md)"
