#!/usr/bin/env bash
# ShadowBrowser packaging: source tarball + binary tarball(s) with checksums.
#
#   scripts/package.sh                  source + full binary (Servo + CEF)
#   scripts/package.sh --source         source only (~2 MiB)
#   scripts/package.sh --binary --engines none|servo|cef|full
#   scripts/package.sh --dry-run        inventory + sizes, writes nothing
#   scripts/package.sh --check          inventory only, exit 1 if incomplete
#
# Safety properties (see docs/PACKAGING.md):
#   * Never publishes, pushes, or uploads anything.
#   * Never deletes recursively; refuses to overwrite an archive unless
#     --force is given, and then only replaces that one file.
#   * Does not copy the ~1.5 GiB CEF runtime into a staging tree: tar reads
#     it in place and stores dist/cef/* as the relative symlinks they are,
#     so libcef.so is stored exactly once.
#   * Staging (MANIFEST.txt/SHA256SUMS, optional stripped binary copy) lives
#     inside the output directory, never in /tmp: /tmp may be a small tmpfs
#     and a failed run must not leave a partial archive behind.
#   * Every archive gets a "<archive>.sha256" sidecar, verified after write.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD

# ---------------------------------------------------------------- options
want_source=0
want_binary=0
engines=full
format=gz
out_dir="dist/packages"
version=""
allow_debug=0
do_build=0
do_strip=0
dry_run=0
check_only=0
force=0
verify=1

usage() {
  cat <<'EOF'
Usage: scripts/package.sh [options]

  --source            build the source tarball
  --binary            build the binary tarball
  --all               both (default when neither --source nor --binary)
  --engines MODE      binary engines: full (default) | servo | cef | none
                      none = shadowbrowser only, WebKitGTK from the system
  --format FMT        gz (default) | zst | xz
  --out DIR           output directory (default: dist/packages)
  --version VER       override version (default: workspace.package in Cargo.toml)
  --build             run `cargo build --release -p shadowbrowser --locked` first
  --strip             package a stripped copy of the binary (original untouched)
  --allow-debug       fall back to target/debug/shadowbrowser (not for release)
  --dry-run           print inventory, sizes and planned files; write nothing
  --check             inventory only; exit 1 when a required piece is missing
  --force             replace an existing archive of the same name
  --no-verify         skip post-write checksum + tar listing verification
  -h, --help          this help

Environment: SOURCE_DATE_EPOCH pins tar mtimes for reproducible archives.
EOF
}

die() { printf 'package: %s\n' "$*" >&2; exit 1; }
warn() { printf 'package: warning: %s\n' "$*" >&2; }
info() { printf '%s\n' "$*"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --source) want_source=1 ;;
    --binary) want_binary=1 ;;
    --all) want_source=1; want_binary=1 ;;
    --engines)
      [ $# -ge 2 ] || die "--engines needs a value (full|servo|cef|none)"
      engines=$2; shift ;;
    --engines=*) engines=${1#--engines=} ;;
    --format)
      [ $# -ge 2 ] || die "--format needs a value (gz|zst|xz)"
      format=$2; shift ;;
    --format=*) format=${1#--format=} ;;
    --out)
      [ $# -ge 2 ] || die "--out needs a directory"
      out_dir=$2; shift ;;
    --out=*) out_dir=${1#--out=} ;;
    --version)
      [ $# -ge 2 ] || die "--version needs a value"
      version=$2; shift ;;
    --version=*) version=${1#--version=} ;;
    --build) do_build=1 ;;
    --strip) do_strip=1 ;;
    --allow-debug) allow_debug=1 ;;
    --dry-run) dry_run=1 ;;
    --check) check_only=1 ;;
    --force) force=1 ;;
    --no-verify) verify=0 ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1 (try --help)" ;;
  esac
  shift
done

[ "$want_source" -eq 1 ] || [ "$want_binary" -eq 1 ] || { want_source=1; want_binary=1; }

case "$engines" in full|servo|cef|none) ;; *) die "invalid --engines: $engines" ;; esac
case "$format" in gz|zst|xz) ;; *) die "invalid --format: $format" ;; esac
[ "$(uname -s)" = "Linux" ] || die "only Linux packages are supported (uname: $(uname -s))"
arch=$(uname -m)

# ---------------------------------------------------------------- version
if [ -z "$version" ]; then
  version=$(awk '
    /^\[workspace\.package\]/ { in_pkg = 1; next }
    /^\[/                     { in_pkg = 0 }
    in_pkg && /^version[[:space:]]*=/ {
      gsub(/[" ]/, "", $3); print $3; exit
    }' Cargo.toml)
fi
[ -n "$version" ] || die "could not read workspace.package version from Cargo.toml"
case "$version" in
  *[!0-9A-Za-z.+-]*) die "unsafe version string: $version" ;;
esac

ext="tar.$format"
case "$engines" in
  full)  engine_suffix="" ;;
  servo) engine_suffix="-servo" ;;
  cef)   engine_suffix="-cef" ;;
  none)  engine_suffix="-webkit" ;;
esac
source_name="shadowbrowser-${version}-source.${ext}"
binary_name="shadowbrowser-${version}-linux-${arch}${engine_suffix}.${ext}"
source_prefix="shadowbrowser-${version}-source"
binary_prefix="shadowbrowser-${version}-linux-${arch}${engine_suffix}"

# ---------------------------------------------------------------- helpers
human() { # bytes -> human readable
  awk -v b="$1" 'BEGIN {
    split("B KiB MiB GiB TiB", u, " "); i = 1
    while (b >= 1024 && i < 5) { b /= 1024; i++ }
    if (i == 1) printf "%d %s", b, u[i]; else printf "%.2f %s", b, u[i]
  }'
}

# Sum of regular-file sizes under the given paths (symlinks count as 0,
# which is exactly how tar stores them without -h).
tree_bytes() {
  find "$@" -type f ! -path '*/__pycache__/*' ! -name '*.pyc' ! -name '.DS_Store' \
    -printf '%s\n' 2>/dev/null | awk '{ s += $1 } END { print s + 0 }'
}

file_bytes() { stat -c '%s' "$1"; }

missing=0
require_file() { # path label
  if [ -f "$1" ]; then
    info "  ok      $2 ($1, $(human "$(file_bytes "$1")"))"
  else
    info "  MISSING $2 ($1)"
    missing=1
  fi
}
require_exec() { # path label
  if [ -x "$1" ]; then
    info "  ok      $2 ($1, $(human "$(file_bytes "$1")"))"
  else
    info "  MISSING $2 ($1, missing or not executable)"
    missing=1
  fi
}
require_dir() { # path label
  if [ -d "$1" ]; then
    info "  ok      $2 ($1, $(human "$(tree_bytes "$1")"))"
  else
    info "  MISSING $2 ($1)"
    missing=1
  fi
}

# ---------------------------------------------------------------- inventory
info "ShadowBrowser packaging inventory"
info "  root:    $ROOT"
info "  version: $version   arch: $arch   format: $ext   engines: $engines"
info "  out:     $out_dir"

source_paths=(.gitignore Cargo.toml Cargo.lock README.md crates docs native scripts)
source_bytes=0
if [ "$want_source" -eq 1 ]; then
  info "Source package: $source_name"
  for p in "${source_paths[@]}"; do
    if [ -e "$p" ]; then
      b=$(tree_bytes "$p"); source_bytes=$((source_bytes + b))
      info "  ok      $p ($(human "$b"))"
    else
      info "  MISSING $p"; missing=1
    fi
  done
  info "  excluded: target/ engines/ dist/ artifacts/ skills/ .git/ __pycache__/"
  info "  source payload (uncompressed): $(human "$source_bytes")"
  [ -f LICENSE ] || [ -f LICENSE.md ] || \
    warn "no LICENSE file in repo root (Cargo.toml declares MIT); add one before publishing"
fi

# Binary pieces, resolved once so dry-run/check/build share the same facts.
bin_path=""
bin_kind=""
cef_dir=""
binary_bytes=0
if [ "$want_binary" -eq 1 ]; then
  info "Binary package: $binary_name"
  if [ -x target/release/shadowbrowser ]; then
    bin_path=target/release/shadowbrowser; bin_kind=release
  elif [ "$allow_debug" -eq 1 ] && [ -x target/debug/shadowbrowser ]; then
    bin_path=target/debug/shadowbrowser; bin_kind=debug
    warn "using DEBUG binary (--allow-debug); do not publish this as a release"
  elif [ "$do_build" -eq 1 ] && [ "$dry_run" -eq 0 ] && [ "$check_only" -eq 0 ]; then
    bin_path=target/release/shadowbrowser; bin_kind=release
    info "  build   cargo build --release -p shadowbrowser (--build)"
  else
    info "  MISSING shadowbrowser binary (target/release/shadowbrowser)"
    info "          build it with: cargo build --release -p shadowbrowser"
    info "          or re-run with --build, or --allow-debug for a test package"
    missing=1
  fi
  if [ -n "$bin_path" ] && [ -x "$bin_path" ]; then
    b=$(file_bytes "$bin_path"); binary_bytes=$((binary_bytes + b))
    info "  ok      shadowbrowser ($bin_path, $bin_kind, $(human "$b"))"
  fi

  if [ "$engines" = full ] || [ "$engines" = servo ]; then
    require_exec engines/servo/servo/servoshell "Servo servoshell"
    require_dir  engines/servo/servo/resources  "Servo resources"
    if [ -d engines/servo/servo ]; then
      binary_bytes=$((binary_bytes + $(tree_bytes engines/servo/servo)))
    fi
  fi

  if [ "$engines" = full ] || [ "$engines" = cef ]; then
    # Same choice as shadow-core EnginePaths::find_cef_root: first
    # engines/chromium/cef_binary_* (sorted) containing Release/libcef.so.
    for d in engines/chromium/cef_binary_*; do
      if [ -f "$d/Release/libcef.so" ]; then cef_dir=$d; break; fi
    done
    if [ -z "$cef_dir" ]; then
      info "  MISSING CEF runtime (engines/chromium/cef_binary_*/Release/libcef.so)"
      missing=1
    else
      info "  ok      CEF runtime dir ($cef_dir)"
      require_file "$cef_dir/Release/libcef.so"        "libcef.so"
      require_file "$cef_dir/Resources/icudtl.dat"     "CEF icudtl.dat"
      require_file "$cef_dir/Resources/resources.pak"  "CEF resources.pak"
      require_dir  "$cef_dir/Resources/locales"        "CEF locales"
      require_dir  "$cef_dir/Release"                  "CEF Release/"
      require_dir  "$cef_dir/Resources"                "CEF Resources/"
      binary_bytes=$((binary_bytes + $(tree_bytes "$cef_dir/Release" "$cef_dir/Resources")))
      for lic in LICENSE.txt CREDITS.html README.txt; do
        if [ -f "$cef_dir/$lic" ]; then
          binary_bytes=$((binary_bytes + $(file_bytes "$cef_dir/$lic")))
        else
          warn "CEF $lic not found in $cef_dir (redistribution notices)"
        fi
      done
    fi
    require_exec dist/cef/shadow-cef "CEF helper (dist/cef/shadow-cef)"
    if [ -x dist/cef/shadow-cef ]; then
      binary_bytes=$((binary_bytes + $(file_bytes dist/cef/shadow-cef)))
    fi
    # The helper has RUNPATH=$ORIGIN and NEEDs libcef.so, so dist/cef must
    # contain libcef.so next to it. In this tree it is a relative symlink
    # into engines/; tar stores the symlink, keeping the package ~1.4 GiB
    # smaller than a dereferenced copy. Absolute symlinks would break on
    # the target machine, so refuse them.
    if [ -L dist/cef/libcef.so ]; then
      target=$(readlink dist/cef/libcef.so)
      case "$target" in
        /*) info "  MISSING dist/cef/libcef.so is an ABSOLUTE symlink ($target)"; missing=1 ;;
        *)  if [ -e dist/cef/libcef.so ]; then
              info "  ok      dist/cef/libcef.so -> $target (symlink, stored once)"
            else
              info "  MISSING dist/cef/libcef.so -> $target (dangling)"; missing=1
            fi ;;
      esac
    elif [ -f dist/cef/libcef.so ]; then
      warn "dist/cef/libcef.so is a real file; the binary package will contain libcef.so twice"
      binary_bytes=$((binary_bytes + $(file_bytes dist/cef/libcef.so)))
    else
      info "  MISSING dist/cef/libcef.so (helper needs it via RUNPATH=\$ORIGIN)"
      missing=1
    fi
  fi

  # Always shipped with the binary, whatever the engine selection.
  require_file README.md          "README.md"
  require_file docs/PACKAGING.md  "docs/PACKAGING.md"
  if [ -f README.md ]; then binary_bytes=$((binary_bytes + $(file_bytes README.md))); fi
  if [ -f docs/PACKAGING.md ]; then binary_bytes=$((binary_bytes + $(file_bytes docs/PACKAGING.md))); fi
  info "  binary payload (uncompressed, symlinks counted once): $(human "$binary_bytes")"
  info "  note: WebKitGTK/GTK3 are system libraries, not bundled (see docs/PACKAGING.md)"
fi

if [ "$check_only" -eq 1 ]; then
  if [ "$missing" -eq 1 ]; then
    info "check: INCOMPLETE (see MISSING above)"
    exit 1
  fi
  info "check: complete"
  exit 0
fi

if [ "$dry_run" -eq 1 ]; then
  info "Dry run: nothing written. Planned output:"
  [ "$want_source" -eq 1 ] && info "  $out_dir/$source_name (+ .sha256)  payload $(human "$source_bytes")"
  [ "$want_binary" -eq 1 ] && info "  $out_dir/$binary_name (+ .sha256)  payload $(human "$binary_bytes")"
  if [ "$missing" -eq 1 ]; then
    info "Dry run: INCOMPLETE inventory (see MISSING above); a real run would fail."
    exit 1
  fi
  info "Dry run: inventory complete."
  exit 0
fi

[ "$missing" -eq 0 ] || die "inventory incomplete (see MISSING above); nothing written"

# ---------------------------------------------------------------- build
if [ "$do_build" -eq 1 ] && [ "$want_binary" -eq 1 ] && [ "$bin_kind" = release ] \
   && [ ! -x target/release/shadowbrowser ]; then
  cargo_bin=${CARGO:-cargo}
  command -v "$cargo_bin" >/dev/null 2>&1 || cargo_bin="$HOME/.cargo/bin/cargo"
  [ -x "$(command -v "$cargo_bin" 2>/dev/null || echo "$cargo_bin")" ] \
    || die "cargo not found (install rustup or set CARGO)"
  info "Building: $cargo_bin build --release -p shadowbrowser --locked"
  "$cargo_bin" build --release -p shadowbrowser --locked
  [ -x target/release/shadowbrowser ] || die "build finished but target/release/shadowbrowser is missing"
fi

mkdir -p "$out_dir"
out_abs=$(cd "$out_dir" && pwd)

# Small staging dir for the generated files (MANIFEST.txt, SHA256SUMS, and
# the optional stripped binary copy). It lives inside the output directory,
# not /tmp: /tmp may be a small tmpfs, and staging next to the archives
# keeps everything on one filesystem. The engines themselves are tarred in
# place, never copied.
stage=$(mktemp -d "$out_abs/.shadowbrowser-stage.XXXXXX")
tmp_archive=""
cleanup_stage() {
  rm -f "$stage/MANIFEST.txt" "$stage/SHA256SUMS" "$stage/shadowbrowser"
  rmdir "$stage" 2>/dev/null || true
  # A failed tar/compress must not leave a partial ".tmp" archive behind.
  [ -z "$tmp_archive" ] || rm -f "$tmp_archive"
}
trap cleanup_stage EXIT

# Optional stripped copy: the packaged binary is stripped, the build output
# in target/ is never modified. Adjust the payload accounting to match.
bin_pkg_path=""   # real path whose bytes/hash go into the package
bin_stripped=0
if [ "$want_binary" -eq 1 ]; then
  bin_pkg_path=$bin_path
  if [ "$do_strip" -eq 1 ]; then
    command -v strip >/dev/null 2>&1 || die "--strip given but strip not found in PATH"
    cp "$bin_path" "$stage/shadowbrowser"
    chmod +x "$stage/shadowbrowser"
    strip "$stage/shadowbrowser"
    orig_bytes=$(file_bytes "$bin_path")
    stripped_bytes=$(file_bytes "$stage/shadowbrowser")
    binary_bytes=$((binary_bytes - orig_bytes + stripped_bytes))
    bin_pkg_path="$stage/shadowbrowser"
    bin_stripped=1
    info "Stripped copy: $(human "$orig_bytes") -> $(human "$stripped_bytes") (target/ untouched)"
  fi
fi

mtime_epoch=${SOURCE_DATE_EPOCH:-$(date +%s)}
case "$mtime_epoch" in *[!0-9]*) die "SOURCE_DATE_EPOCH must be a number: $mtime_epoch" ;; esac

compress_cmd() {
  case "$format" in
    gz)  gzip -n -9 ;;
    zst) zstd -q -T0 -19 ;;
    xz)  xz -T0 -6 ;;
  esac
}
command -v "$(case "$format" in gz) echo gzip ;; zst) echo zstd ;; xz) echo xz ;; esac)" \
  >/dev/null 2>&1 || die "compressor for .$format not found in PATH"

# write_archive NAME PREFIX PAYLOAD_BYTES -- tar args (paths relative to ROOT,
# plus the generated files from $stage). Refuses to overwrite without --force;
# writes to a temp name in the output dir, then renames into place.
write_archive() {
  local name=$1 prefix=$2 payload=$3; shift 3
  local final="$out_abs/$name"
  if [ -e "$final" ] && [ "$force" -eq 0 ]; then
    die "$final already exists (use --force to replace just that file)"
  fi
  local tmp="$out_abs/.${name}.tmp.$$"
  tmp_archive=$tmp
  info "Writing $final (payload $(human "$payload")) ..."
  # --transform order matters: the binary rename must run before the
  # prefix is prepended. Generated files arrive via -C "$stage".
  tar --sort=name --owner=0 --group=0 --numeric-owner \
      --mtime="@$mtime_epoch" \
      --exclude='__pycache__' --exclude='*.pyc' --exclude='.DS_Store' \
      --transform 's,^target/\(release\|debug\)/shadowbrowser$,shadowbrowser,' \
      --transform "s,^,${prefix}/," \
      -cf - "$@" -C "$stage" MANIFEST.txt SHA256SUMS \
    | compress_cmd > "$tmp"
  mv -f "$tmp" "$final"
  tmp_archive=""
  ( cd "$out_abs" && sha256sum "$name" > "$name.sha256" )
  info "  archive: $(human "$(file_bytes "$final")")  $final"
  info "  sha256:  $(cut -d' ' -f1 "$final.sha256")"
  if [ "$verify" -eq 1 ]; then
    ( cd "$out_abs" && sha256sum -c "$name.sha256" >/dev/null ) \
      || die "checksum verification failed for $name"
    local count
    count=$(tar -tf "$final" | wc -l)
    info "  verified: sha256sum -c ok, tar lists $count entries"
  fi
}

write_manifest() { # kind payload extra-lines...
  local kind=$1 payload=$2; shift 2
  {
    printf 'ShadowBrowser %s (%s package)\n' "$version" "$kind"
    printf 'arch: %s\n' "$arch"
    printf 'engines: %s\n' "$engines"
    printf 'payload-uncompressed-bytes: %s\n' "$payload"
    printf 'created-utc: %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    printf 'source-date-epoch: %s\n' "$mtime_epoch"
    for line in "$@"; do printf '%s\n' "$line"; done
    printf 'runtime: WebKitGTK 4.1 + GTK 3 from the system (not bundled)\n'
    printf 'verify: sha256sum -c <archive>.sha256 ; internal sums in SHA256SUMS\n'
  } > "$stage/MANIFEST.txt"
}

# Internal per-file sums for the pieces that matter most. Paths are the
# paths inside the archive, so `sha256sum -c SHA256SUMS` works after
# extracting and cd-ing into the top-level directory.
sum_line() { # real-path archive-path
  printf '%s  %s\n' "$(sha256sum "$1" | cut -d' ' -f1)" "$2"
}

if [ "$want_source" -eq 1 ]; then
  write_manifest source "$source_bytes" \
    "contents: Cargo workspace, native/cef, scripts, docs (no engines/target/dist)"
  {
    sum_line Cargo.toml Cargo.toml
    sum_line Cargo.lock Cargo.lock
    sum_line README.md README.md
    sum_line scripts/package.sh scripts/package.sh
  } > "$stage/SHA256SUMS"
  write_archive "$source_name" "$source_prefix" "$source_bytes" \
    -C "$ROOT" "${source_paths[@]}"
fi

if [ "$want_binary" -eq 1 ]; then
  binary_paths=(README.md docs/PACKAGING.md)
  binary_extra_args=()
  if [ "$bin_stripped" -eq 1 ]; then
    # Staged stripped copy arrives via -C "$stage", already named right.
    binary_extra_args=(-C "$stage" shadowbrowser)
    manifest_extra=("binary: $bin_path ($bin_kind, stripped copy packaged)")
  else
    binary_paths=("$bin_path" "${binary_paths[@]}")
    manifest_extra=("binary: $bin_path ($bin_kind, not stripped)")
  fi
  if [ "$engines" = full ] || [ "$engines" = servo ]; then
    binary_paths+=(engines/servo/servo/servoshell engines/servo/servo/resources)
    manifest_extra+=("servo: engines/servo/servo/servoshell + resources/")
  fi
  if [ "$engines" = full ] || [ "$engines" = cef ]; then
    binary_paths+=(
      "$cef_dir/Release" "$cef_dir/Resources"
      dist/cef/shadow-cef
    )
    # Flat dist/cef symlinks (relative, stored as symlinks). libcef.so is
    # required (checked above); the rest mirror the dev tree so CEF finds
    # its sandbox/paks next to the helper exactly as it does today.
    for entry in libcef.so chrome-sandbox chrome_100_percent.pak \
                 chrome_200_percent.pak icudtl.dat libvk_swiftshader.so \
                 libvulkan.so.1 locales resources.pak Resources \
                 v8_context_snapshot.bin vk_swiftshader_icd.json; do
      if [ -e "dist/cef/$entry" ] || [ -L "dist/cef/$entry" ]; then
        binary_paths+=("dist/cef/$entry")
      else
        warn "dist/cef/$entry absent; not included"
      fi
    done
    for lic in LICENSE.txt CREDITS.html README.txt; do
      [ -f "$cef_dir/$lic" ] && binary_paths+=("$cef_dir/$lic")
    done
    manifest_extra+=("cef: $cef_dir (Release/ + Resources/), helper dist/cef/shadow-cef")
    manifest_extra+=("cef-layout: nested Release/Resources + flat dist/cef symlinks")
  fi
  write_manifest binary "$binary_bytes" "${manifest_extra[@]}"
  {
    sum_line "$bin_pkg_path" shadowbrowser
    if [ "$engines" = full ] || [ "$engines" = servo ]; then
      sum_line engines/servo/servo/servoshell engines/servo/servo/servoshell
    fi
    if [ "$engines" = full ] || [ "$engines" = cef ]; then
      sum_line dist/cef/shadow-cef dist/cef/shadow-cef
      sum_line "$cef_dir/Release/libcef.so" "$cef_dir/Release/libcef.so"
    fi
  } > "$stage/SHA256SUMS"
  write_archive "$binary_name" "$binary_prefix" "$binary_bytes" \
    -C "$ROOT" "${binary_paths[@]}" "${binary_extra_args[@]}"
fi

info "Done. Nothing was published or uploaded."
