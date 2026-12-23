#!/usr/bin/env bash
# Trivane user-local installer (Linux, no sudo, no system dirs).
#
#   scripts/install.sh                    install into ~/.local
#   scripts/install.sh --dry-run          print checks + plan, write nothing
#   scripts/install.sh --check            check binary/WebKit/Servo/CEF only
#   scripts/install.sh --engines none     WebKit-only install (smallest)
#   scripts/install.sh --uninstall        remove exactly what was installed
#   scripts/install.sh --uninstall --dry-run
#
# Layout installed under the prefix (default ~/.local):
#   bin/shadowbrowser                     wrapper (sets SHADOW_ROOT, execs app)
#   lib/shadowbrowser/shadowbrowser       main binary
#   lib/shadowbrowser/engines/...         Servo and/or CEF runtime (optional)
#   lib/shadowbrowser/dist/cef/...        CEF helper + relative symlinks
#   lib/shadowbrowser/install-manifest.txt
#   share/applications/shadowbrowser.desktop
#   share/icons/hicolor/256x256/apps/shadowbrowser.png
#
# The app tree lives in lib/, NOT in share/shadowbrowser/: that directory is
# the browser's own data root (~/.local/share/shadowbrowser, database +
# vault key). Installer and uninstaller never touch user data or cache.
#
# Safety properties (see docs/INSTALL.md):
#   * User-local only: the prefix must be inside $HOME (default ~/.local).
#     No sudo, no writes to /usr, /etc or anywhere outside the prefix.
#   * Uninstall is manifest-driven: it deletes only the files/symlinks the
#     installer recorded, one by one, then tries to remove the recorded
#     directories only while they are empty. There is no recursive delete
#     anywhere in this script, and entries pointing outside the prefix or
#     through a symlinked directory are refused.
#   * Existing foreign files at target paths are never overwritten unless
#     --force is given. Re-running over a previous install (manifest
#     present) is an upgrade and also cleans up files the new plan no
#     longer ships (e.g. full -> --engines none frees the CEF runtime).
#   * --dry-run / --check write nothing at all.
#   * Free disk space on the prefix filesystem is checked before copying
#     (the full Servo+CEF payload is ~1.7 GiB).
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD

# ------------------------------------------------------------------ options
mode=install            # install | check | uninstall
dry_run=0
engines=auto            # auto | full | servo | cef | none
prefix=""
binary_override=""
allow_debug=0
force=0
ignore_missing_deps=0
verbose=0

usage() {
  cat <<'EOF'
Usage: scripts/install.sh [options]

Cài Trivane vào thư mục người dùng (mặc định ~/.local), không sudo.

  (không cờ)            cài đặt / nâng cấp bản đã cài
  --dry-run             in kiểm tra + kế hoạch cài/gỡ, không ghi gì cả
  --check               chỉ kiểm tra binary, WebKitGTK, Servo, CEF rồi thoát
  --uninstall           gỡ đúng các file trong install-manifest.txt;
                        dữ liệu người dùng (share/shadowbrowser, cache) giữ nguyên
  --engines MODE        auto (mặc định: cài nhân nào có sẵn trong cây nguồn)
                        | full | servo | cef | none (none = chỉ WebKitGTK hệ thống)
  --prefix DIR          tiền tố cài đặt (mặc định: ~/.local; phải nằm trong $HOME)
  --binary PATH         dùng binary shadowbrowser ở PATH thay vì tự tìm
  --allow-debug         cho phép lấy target/debug/shadowbrowser (chỉ để test)
  --force               ghi đè file lạ ở đường dẫn đích / prefix ngoài $HOME
  --ignore-missing-deps vẫn cài khi thiếu WebKitGTK hệ thống (binary sẽ không chạy
                        cho tới khi cài libwebkit2gtk-4.1-0)
  --verbose             in từng file khi copy
  -h, --help            trợ giúp này

Mã thoát: 0 = đạt, 1 = kiểm tra/cài đặt không đạt, 2 = dùng sai cờ.
Chi tiết: docs/INSTALL.md
EOF
}

die()  { printf 'install: %s\n' "$*" >&2; exit 1; }
warn() { printf 'install: cảnh báo: %s\n' "$*" >&2; }
info() { printf '%s\n' "$*"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) dry_run=1 ;;
    --check)
      [ "$mode" = install ] || die "--check không đi cùng --uninstall"
      mode=check ;;
    --uninstall)
      [ "$mode" = install ] || die "--uninstall không đi cùng --check"
      mode=uninstall ;;
    --engines)
      [ $# -ge 2 ] || die "--engines cần giá trị (auto|full|servo|cef|none)"
      engines=$2; shift ;;
    --engines=*) engines=${1#--engines=} ;;
    --prefix)
      [ $# -ge 2 ] || die "--prefix cần một thư mục"
      prefix=$2; shift ;;
    --prefix=*) prefix=${1#--prefix=} ;;
    --binary)
      [ $# -ge 2 ] || die "--binary cần một đường dẫn"
      binary_override=$2; shift ;;
    --binary=*) binary_override=${1#--binary=} ;;
    --allow-debug) allow_debug=1 ;;
    --force) force=1 ;;
    --ignore-missing-deps) ignore_missing_deps=1 ;;
    --verbose) verbose=1 ;;
    -h|--help) usage; exit 0 ;;
    *) printf 'install: cờ không hỗ trợ: %s (thử --help)\n' "$1" >&2; exit 2 ;;
  esac
  shift
done

case "$engines" in
  auto|full|servo|cef|none) ;;
  *) printf 'install: --engines không hợp lệ: %s\n' "$engines" >&2; exit 2 ;;
esac
[ "$(uname -s)" = "Linux" ] || die "chỉ hỗ trợ Linux (uname: $(uname -s))"
[ -n "${HOME:-}" ] || die "biến HOME chưa đặt; không xác định được thư mục người dùng"

# ------------------------------------------------------------------- prefix
# Expand a leading ~/ and make the prefix absolute + lexically clean, so the
# "inside $HOME" test and every manifest path are unambiguous.
expand_home() {
  case "$1" in
    "~") printf '%s' "$HOME" ;;
    "~/"*) printf '%s/%s' "$HOME" "${1#\~/}" ;;
    *) printf '%s' "$1" ;;
  esac
}
clean_abs() { # path -> absolute, no trailing slash, ./.. resolved lexically
  local p=$1
  case "$p" in /*) ;; *) p="$PWD/$p" ;; esac
  if command -v realpath >/dev/null 2>&1; then
    realpath -m -- "$p"
  else
    printf '%s' "${p%/}"
  fi
}

home_abs=$(clean_abs "$HOME")
if [ -z "$prefix" ]; then
  prefix="$HOME/.local"
fi
prefix=$(clean_abs "$(expand_home "$prefix")")

case "$prefix" in
  /|/usr|/usr/local|/etc|/opt|/var|/bin|/sbin|/lib|/lib64)
    die "prefix $prefix là thư mục hệ thống; installer này chỉ cài user-local (mặc định ~/.local)" ;;
esac
if [ "$prefix" = "$home_abs" ]; then
  die "prefix trùng \$HOME ($prefix) sẽ rải bin/lib/share khắp nhà; dùng ~/.local hoặc thư mục con khác"
fi
case "$prefix/" in
  "$home_abs"/*) ;;
  *)
    if [ "$force" -eq 1 ]; then
      warn "prefix $prefix nằm ngoài \$HOME — vẫn tiếp tục vì có --force"
    else
      die "prefix $prefix nằm ngoài \$HOME ($home_abs); installer user-local từ chối (thêm --force nếu thật sự muốn)"
    fi
    ;;
esac
if [ "$(id -u)" -eq 0 ]; then
  warn "đang chạy bằng root; file cài vào $prefix sẽ thuộc root. Bình thường hãy chạy bằng user của bạn, không sudo."
fi

app_rel="lib/shadowbrowser"
app_root="$prefix/$app_rel"
wrapper_rel="bin/shadowbrowser"
desktop_rel="share/applications/shadowbrowser.desktop"
icon_rel="share/icons/hicolor/256x256/apps/shadowbrowser.png"
manifest_rel="$app_rel/install-manifest.txt"
manifest_path="$prefix/$manifest_rel"

# ------------------------------------------------------------------ helpers
human() { # bytes -> human readable
  awk -v b="$1" 'BEGIN {
    split("B KiB MiB GiB TiB", u, " "); i = 1
    while (b >= 1024 && i < 5) { b /= 1024; i++ }
    if (i == 1) printf "%d %s", b, u[i]; else printf "%.2f %s", b, u[i]
  }'
}
file_bytes() { # regular file size, 0 for symlink/missing
  if [ -f "$1" ] && [ ! -L "$1" ]; then
    stat -c %s -- "$1" 2>/dev/null || printf '0'
  else
    printf '0'
  fi
}
is_exec() { [ -f "$1" ] && [ -x "$1" ]; }

# A manifest/plan relative path is only ever trusted if it is relative,
# contains no ".." component, and lands in one of the subtrees this
# installer owns. Anything else is refused, never deleted or written.
rel_is_safe() { # rel
  local rel=$1
  case "$rel" in
    ""|/*|*//*|../*|*/../*|*/..|..) return 1 ;;
  esac
  case "$rel" in
    "$wrapper_rel"|"$desktop_rel"|"$icon_rel") return 0 ;;
    "$app_rel"|"$app_rel"/*) return 0 ;;
    bin|lib|share|share/applications|share/icons|share/icons/hicolor|\
share/icons/hicolor/256x256|share/icons/hicolor/256x256/apps|share/icons/hicolor/scalable|share/icons/hicolor/scalable/apps) return 0 ;;
    *) return 1 ;;
  esac
}

# Refuse to write/delete through a symlinked directory component inside the
# prefix: a planted symlink at e.g. lib/shadowbrowser -> /elsewhere must not
# redirect the installer. The final component itself may be a symlink
# (unlinking/replacing it is safe); its parents may not.
parent_has_symlink() { # rel -> 0 if some parent component is a symlink
  local rel=$1 acc=$prefix part
  local IFS=/
  # shellcheck disable=SC2206
  local parts=($rel)
  unset IFS
  local i last=$((${#parts[@]} - 1))
  for ((i = 0; i < last; i++)); do
    part=${parts[i]}
    [ -n "$part" ] || continue
    acc="$acc/$part"
    [ -L "$acc" ] && return 0
  done
  return 1
}

# ------------------------------------------------------- source discovery
# Works from a dev tree (target/release + engines/ + dist/cef/) and from an
# extracted binary package (./shadowbrowser + engines/ + dist/cef/).
version=""
if [ -f Cargo.toml ]; then
  version=$(awk '
    /^\[workspace\.package\]/ { in_pkg = 1; next }
    /^\[/                     { in_pkg = 0 }
    in_pkg && /^version[[:space:]]*=/ { gsub(/[" ]/, "", $3); print $3; exit }
  ' Cargo.toml)
fi
if [ -z "$version" ] && [ -f MANIFEST.txt ]; then
  version=$(awk -F': *' '/^version:/ { print $2; exit }' MANIFEST.txt)
fi
[ -n "$version" ] || version="unknown"

binary_src=""
binary_kind=""
if [ -n "$binary_override" ]; then
  binary_src=$(clean_abs "$(expand_home "$binary_override")")
  binary_kind="--binary"
elif is_exec "$ROOT/shadowbrowser"; then
  binary_src="$ROOT/shadowbrowser"; binary_kind="gói binary (gốc cây)"
elif is_exec "$ROOT/target/release/shadowbrowser"; then
  binary_src="$ROOT/target/release/shadowbrowser"; binary_kind="target/release"
elif [ "$allow_debug" -eq 1 ] && is_exec "$ROOT/target/debug/shadowbrowser"; then
  binary_src="$ROOT/target/debug/shadowbrowser"; binary_kind="target/debug (--allow-debug)"
fi

servo_src="$ROOT/engines/servo/servo"
servo_bin_src="$servo_src/servoshell"
servo_present=0
is_exec "$servo_bin_src" && servo_present=1

cef_helper_src="$ROOT/dist/cef/shadow-cef"
cef_root_src=""
for cand in "$ROOT"/engines/chromium/cef_binary_*; do
  if [ -f "$cand/Release/libcef.so" ]; then
    cef_root_src=$cand
    break
  fi
done
cef_flat=0
if [ -z "$cef_root_src" ] && [ -f "$ROOT/dist/cef/libcef.so" ] && [ ! -L "$ROOT/dist/cef/libcef.so" ]; then
  cef_flat=1
fi
cef_present=0
cef_missing=""
if is_exec "$cef_helper_src"; then
  if [ -n "$cef_root_src" ]; then
    for rel in Release/libcef.so Resources/icudtl.dat Resources/resources.pak; do
      [ -e "$cef_root_src/$rel" ] || cef_missing="$cef_missing $rel"
    done
    # dist/cef/libcef.so must resolve (relative symlink into engines/):
    # the helper has RUNPATH=$ORIGIN and needs libcef.so beside it.
    [ -e "$ROOT/dist/cef/libcef.so" ] || cef_missing="$cef_missing dist/cef/libcef.so(không resolve)"
    [ -z "$cef_missing" ] && cef_present=1
  elif [ "$cef_flat" -eq 1 ]; then
    for rel in libcef.so icudtl.dat resources.pak; do
      [ -e "$ROOT/dist/cef/$rel" ] || cef_missing="$cef_missing dist/cef/$rel"
    done
    [ -z "$cef_missing" ] && cef_present=1
  else
    cef_missing=" engines/chromium/cef_binary_*/Release/libcef.so"
  fi
else
  cef_missing=" dist/cef/shadow-cef (helper chưa build)"
fi

# Which engines will this run install?
want_servo=0
want_cef=0
case "$engines" in
  full)  want_servo=1; want_cef=1 ;;
  servo) want_servo=1 ;;
  cef)   want_cef=1 ;;
  none)  ;;
  auto)  want_servo=$servo_present; want_cef=$cef_present ;;
esac

# ------------------------------------------------------------- dep checks
# WebKitGTK/GTK are linked from the system, never bundled. ldconfig is the
# primary probe; ldd on the binary is authoritative for what it links.
ldconfig_has() { # soname
  command -v ldconfig >/dev/null 2>&1 || return 1
  ldconfig -p 2>/dev/null | grep -Fq -- "$1"
}
ldd_not_found() { # file -> prints missing sonames, one per line
  command -v ldd >/dev/null 2>&1 || return 0
  [ -f "$1" ] || return 0
  ldd -- "$1" 2>/dev/null | awk '/not found/ { print $1 }' | sort -u
}

webkit_ok=0
webkit_detail=""
if ldconfig_has "libwebkit2gtk-4.1.so.0" && ldconfig_has "libjavascriptcoregtk-4.1.so.0"; then
  webkit_ok=1
  webkit_detail="libwebkit2gtk-4.1 + libjavascriptcoregtk-4.1 có trong ldconfig"
elif [ -n "$binary_src" ] && is_exec "$binary_src" \
     && ! ldd_not_found "$binary_src" | grep -Eq 'webkit|javascriptcore'; then
  # No ldconfig hit but the binary resolves its WebKit libs (e.g. custom
  # library path): trust the loader.
  if command -v ldd >/dev/null 2>&1; then
    webkit_ok=1
    webkit_detail="ldd của binary resolve được WebKitGTK"
  fi
fi
if [ "$webkit_ok" -eq 0 ]; then
  webkit_detail="không thấy libwebkit2gtk-4.1.so.0 — Debian/Ubuntu: sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0"
fi
gtk_ok=0
ldconfig_has "libgtk-3.so.0" && gtk_ok=1

check_fail=0
report_checks() {
  info "Kiểm tra môi trường (nguồn: $ROOT, version $version):"
  if [ -n "$binary_src" ] && is_exec "$binary_src"; then
    info "  [OK  ] Binary chính: $binary_src ($binary_kind, $(human "$(file_bytes "$binary_src")"))"
  else
    info "  [THIẾU] Binary chính: không thấy ./shadowbrowser hay target/release/shadowbrowser"
    info "          Build trước: cargo build --release -p shadowbrowser --locked"
    info "          (hoặc --binary PATH; bản debug cần thêm --allow-debug)"
    check_fail=1
  fi
  if [ "$webkit_ok" -eq 1 ]; then
    info "  [OK  ] WebKitGTK (hệ thống): $webkit_detail"
  else
    info "  [THIẾU] WebKitGTK (hệ thống): $webkit_detail"
    check_fail=1
  fi
  if [ "$gtk_ok" -eq 1 ]; then
    info "  [OK  ] GTK3 (hệ thống): libgtk-3.so.0"
  else
    info "  [THIẾU] GTK3 (hệ thống): không thấy libgtk-3.so.0 (Debian/Ubuntu: libgtk-3-0)"
    check_fail=1
  fi
  if [ -n "$binary_src" ] && is_exec "$binary_src"; then
    local missing
    missing=$(ldd_not_found "$binary_src" | grep -Ev 'webkit|javascriptcore' || true)
    if [ -n "$missing" ]; then
      info "  [THIẾU] Thư viện binary còn thiếu: $(printf '%s' "$missing" | tr '\n' ' ')"
      check_fail=1
    fi
  fi
  # Servo / CEF: required only when explicitly requested; in auto mode a
  # missing engine is reported and skipped, the rest still installs.
  if [ "$servo_present" -eq 1 ]; then
    local smiss
    smiss=$(ldd_not_found "$servo_bin_src" || true)
    if [ -n "$smiss" ]; then
      info "  [CẢNH BÁO] Servo: có servoshell nhưng thiếu thư viện hệ thống: $(printf '%s' "$smiss" | tr '\n' ' ')"
    else
      info "  [OK  ] Servo: $servo_bin_src"
    fi
  elif [ "$want_servo" -eq 1 ]; then
    info "  [THIẾU] Servo: không thấy $servo_bin_src (đã yêu cầu --engines $engines)"
    check_fail=1
  else
    info "  [BỎ QUA] Servo: không có trong cây nguồn, không cài nhân này"
  fi
  if [ "$cef_present" -eq 1 ]; then
    if [ "$cef_flat" -eq 1 ]; then
      info "  [OK  ] CEF: helper + runtime flat trong dist/cef/ (doctor kiểm tra layout nested có thể báo thiếu)"
    else
      info "  [OK  ] CEF: helper dist/cef/shadow-cef + runtime $cef_root_src"
    fi
    local cmiss
    cmiss=$(ldd_not_found "$cef_helper_src" || true)
    if [ -n "$cmiss" ]; then
      info "  [CẢNH BÁO] CEF helper thiếu thư viện hệ thống: $(printf '%s' "$cmiss" | tr '\n' ' ')"
    fi
  elif [ "$want_cef" -eq 1 ]; then
    info "  [THIẾU] CEF: thiếu$cef_missing (đã yêu cầu --engines $engines)"
    check_fail=1
  else
    info "  [BỎ QUA] CEF: chưa đủ helper/runtime (thiếu$cef_missing), không cài nhân này"
  fi
}

# ------------------------------------------------------------ old manifest
# Loaded for upgrade (foreign-file detection, stale cleanup) and uninstall.
old_files=()
old_dirs=()
have_old_manifest=0
load_old_manifest() {
  [ -f "$manifest_path" ] || return 0
  have_old_manifest=1
  local kind rel
  while IFS="$(printf '\t')" read -r kind rel || [ -n "$kind" ]; do
    case "$kind" in
      F) old_files+=("$rel") ;;
      D) old_dirs+=("$rel") ;;
      \#*|"") ;;
      *) warn "dòng manifest không hiểu, bỏ qua: $kind" ;;
    esac
  done < "$manifest_path"
}
in_old_files() {
  local rel=$1 o
  for o in ${old_files[@]+"${old_files[@]}"}; do
    [ "$o" = "$rel" ] && return 0
  done
  return 1
}

# ---------------------------------------------------------------- uninstall
do_uninstall() {
  load_old_manifest
  if [ "$have_old_manifest" -eq 0 ]; then
    die "không thấy $manifest_path — không có manifest thì không đoán đường dẫn để xoá. Kiểm tra --prefix, hoặc xoá tay các đường dẫn trong docs/INSTALL.md."
  fi
  if [ "$dry_run" -eq 1 ]; then
    info "DRY-RUN gỡ cài đặt khỏi $prefix (không xoá gì cả):"
  else
    info "Gỡ Trivane khỏi $prefix (chỉ xoá file trong manifest):"
  fi
  local removed=0 kept=0 refused=0 rel dest
  # Files/symlinks first, one by one. The manifest itself goes last.
  for rel in ${old_files[@]+"${old_files[@]}"}; do
    [ "$rel" = "$manifest_rel" ] && continue
    if ! rel_is_safe "$rel"; then
      warn "từ chối mục manifest ngoài phạm vi installer: $rel"
      refused=$((refused + 1)); continue
    fi
    if parent_has_symlink "$rel"; then
      warn "từ chối xoá qua thư mục symlink: $prefix/$rel"
      refused=$((refused + 1)); continue
    fi
    dest="$prefix/$rel"
    if [ -L "$dest" ] || [ -f "$dest" ]; then
      if [ "$dry_run" -eq 1 ]; then
        info "  sẽ xoá: $dest"
      else
        rm -f -- "$dest"
        [ "$verbose" -eq 1 ] && info "  đã xoá: $dest"
      fi
      removed=$((removed + 1))
    elif [ -e "$dest" ]; then
      warn "giữ lại (không phải file/symlink thường): $dest"
      kept=$((kept + 1))
    fi
  done
  # Then recorded directories, deepest first, only while empty. Shared
  # dirs (share/applications, bin, ...) normally stay because other apps
  # live there; that is expected, not an error.
  local dirs_sorted
  dirs_sorted=$(printf '%s\n' ${old_dirs[@]+"${old_dirs[@]}"} | awk '{ print length, $0 }' | sort -rn | cut -d' ' -f2-)
  local kept_dirs=0 removed_dirs=0
  while IFS= read -r rel; do
    [ -n "$rel" ] || continue
    rel_is_safe "$rel" || { refused=$((refused + 1)); continue; }
    parent_has_symlink "$rel" && { refused=$((refused + 1)); continue; }
    dest="$prefix/$rel"
    [ -d "$dest" ] && [ ! -L "$dest" ] || continue
    if [ "$dry_run" -eq 1 ]; then
      info "  sẽ thử rmdir (chỉ khi rỗng): $dest"
    elif rmdir -- "$dest" 2>/dev/null; then
      removed_dirs=$((removed_dirs + 1))
      [ "$verbose" -eq 1 ] && info "  đã rmdir: $dest"
    else
      kept_dirs=$((kept_dirs + 1))
    fi
  done <<EOF
$dirs_sorted
EOF
  if [ "$dry_run" -eq 0 ]; then
    rm -f -- "$manifest_path"
    # The app dir itself, if the manifest did not list it and it is empty.
    rmdir -- "$app_root" 2>/dev/null || true
  else
    info "  sẽ xoá: $manifest_path"
  fi
  info "Xong: $removed file/symlink, $removed_dirs thư mục rỗng đã gỡ; giữ lại $kept mục + $kept_dirs thư mục không rỗng; từ chối $refused mục không an toàn."
  info "Dữ liệu người dùng KHÔNG bị đụng: $prefix/share/shadowbrowser (database, vault) và ~/.cache/shadowbrowser vẫn còn. Muốn xoá hẳn dữ liệu thì tự xoá các thư mục đó bằng trình quản lý file."
  [ "$refused" -eq 0 ] || exit 1
}

if [ "$mode" = uninstall ]; then
  do_uninstall
  exit 0
fi

# --------------------------------------------------------------------- plan
plan_src=()    # source path, or "-" for generated content
plan_rel=()    # destination relative to prefix
plan_kind=()   # copy | wrapper | desktop | icon | manifest
plan_dirs=()

add_dir() {
  local rel=$1 d
  for d in ${plan_dirs[@]+"${plan_dirs[@]}"}; do
    [ "$d" = "$rel" ] && return 0
  done
  plan_dirs+=("$rel")
}
add_parents() { # rel of a file -> record every parent dir under prefix
  local rel=$1 acc="" part
  local IFS=/
  # shellcheck disable=SC2206
  local parts=($rel)
  unset IFS
  local i last=$((${#parts[@]} - 1))
  for ((i = 0; i < last; i++)); do
    part=${parts[i]}
    [ -n "$part" ] || continue
    if [ -z "$acc" ]; then acc=$part; else acc="$acc/$part"; fi
    add_dir "$acc"
  done
}
add_entry() { # src rel kind
  local src=$1 rel=$2 kind=$3
  case "$rel" in
    *$'\t'*|*$'\n'*) die "đường dẫn chứa tab/newline, không ghi manifest an toàn được: $rel" ;;
  esac
  rel_is_safe "$rel" || die "đường dẫn đích ngoài phạm vi installer: $rel"
  add_parents "$rel"
  plan_src+=("$src"); plan_rel+=("$rel"); plan_kind+=("$kind")
}
add_tree() { # src_dir rel_dir [exclude-basename-glob]
  local src_dir=$1 rel_dir=$2 exclude=${3:-}
  [ -d "$src_dir" ] || die "không thấy thư mục nguồn: $src_dir"
  add_dir "$rel_dir"
  local entry rel
  while IFS= read -r -d '' entry; do
    rel="$rel_dir/${entry#"$src_dir"/}"
    if [ -d "$entry" ] && [ ! -L "$entry" ]; then
      add_dir "$rel"
    else
      if [ -n "$exclude" ]; then
        # shellcheck disable=SC2254
        case "$(basename -- "$entry")" in $exclude) continue ;; esac
      fi
      add_entry "$entry" "$rel" copy
    fi
  done < <(find "$src_dir" -mindepth 1 \( -type d -o -type f -o -type l \) -print0 | sort -z)
}

build_plan() {
  [ -n "$binary_src" ] && is_exec "$binary_src" || return 0
  add_entry "$binary_src" "$app_rel/shadowbrowser" copy
  # engines/ must exist even WebKit-only: EnginePaths::discover accepts
  # SHADOW_ROOT / ancestor roots only when engines/ is a directory.
  add_dir "$app_rel/engines"
  if [ "$want_servo" -eq 1 ] && [ "$servo_present" -eq 1 ]; then
    add_tree "$servo_src" "$app_rel/engines/servo/servo"
  fi
  if [ "$want_cef" -eq 1 ] && [ "$cef_present" -eq 1 ]; then
    if [ "$cef_flat" -eq 0 ]; then
      local cef_name
      cef_name=$(basename -- "$cef_root_src")
      # Runtime only: Release + Resources + licence files. The CEF dist
      # headers/CMake (include/, libcef_dll/, cmake/, bazel/) are build
      # inputs for the helper, not runtime, and stay out of the install.
      add_tree "$cef_root_src/Release"   "$app_rel/engines/chromium/$cef_name/Release"
      add_tree "$cef_root_src/Resources" "$app_rel/engines/chromium/$cef_name/Resources"
      local f
      for f in LICENSE.txt CREDITS.html README.txt; do
        [ -f "$cef_root_src/$f" ] && add_entry "$cef_root_src/$f" "$app_rel/engines/chromium/$cef_name/$f" copy
      done
    fi
    # Helper + its relative symlinks, preserved as symlinks so libcef.so
    # exists exactly once on disk. The stale .sha256 sidecar stays out.
    add_tree "$ROOT/dist/cef" "$app_rel/dist/cef" '*.sha256'
  fi
  add_entry "-" "$wrapper_rel" wrapper
  add_entry "-" "$desktop_rel" desktop
  if [ -f "$ROOT/assets/icons/hicolor/256x256/apps/shadowbrowser.png" ]; then
    add_entry "$ROOT/assets/icons/hicolor/256x256/apps/shadowbrowser.png" "$icon_rel" copy
  else
    add_entry "-" "$icon_rel" icon
  fi
  add_entry "-" "$manifest_rel" manifest
}

payload_bytes=0
largest_file=0
new_bytes=0
compute_sizes() {
  local i b
  for i in "${!plan_rel[@]}"; do
    if [ "${plan_kind[i]}" = copy ]; then
      b=$(file_bytes "${plan_src[i]}")
    else
      b=4096
    fi
    payload_bytes=$((payload_bytes + b))
    [ "$b" -gt "$largest_file" ] && largest_file=$b
    if [ ! -e "$prefix/${plan_rel[i]}" ] && [ ! -L "$prefix/${plan_rel[i]}" ]; then
      new_bytes=$((new_bytes + b))
    fi
  done
}

free_bytes() { # free space on the filesystem that will hold the prefix
  local probe=$prefix
  while [ ! -d "$probe" ] && [ "$probe" != "/" ]; do
    probe=$(dirname -- "$probe")
  done
  df -Pk -- "$probe" 2>/dev/null | awk 'NR == 2 { print $4 * 1024 }'
}

# ------------------------------------------------------- generated content
sq() { # single-quote a string for POSIX sh
  printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}
desktop_exec_quote() { # quote one argument for a .desktop Exec line
  printf '"%s"' "$(printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/\$/\\$/g' -e 's/`/\\`/g')"
}
gen_wrapper() {
  cat <<EOF
#!/bin/sh
# shadowbrowser-installer-wrapper v1 — managed by scripts/install.sh.
# Re-running the installer regenerates this file; edits here are lost.
SHADOW_ROOT=\${SHADOW_ROOT:-$(sq "$app_root")}
export SHADOW_ROOT
exec $(sq "$app_root/shadowbrowser") "\$@"
EOF
}
gen_desktop() {
  cat <<EOF
[Desktop Entry]
Type=Application
Name=Trivane
GenericName=Web Browser
Comment=Trình duyệt lai Servo / WebKitGTK / Chromium (CEF)
Exec=$(desktop_exec_quote "$prefix/$wrapper_rel") %u
TryExec=$prefix/$wrapper_rel
Icon=shadowbrowser
Terminal=false
Categories=Network;WebBrowser;
MimeType=text/html;text/xml;application/xhtml+xml;x-scheme-handler/http;x-scheme-handler/https;
Keywords=Trivane;browser;web;servo;webkit;chromium;
StartupNotify=true
StartupWMClass=shadowbrowser
EOF
}
gen_icon() {
  cat <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
  <rect x="4" y="4" width="120" height="120" rx="24" fill="#171a21"/>
  <circle cx="58" cy="64" r="34" fill="#e8e6df"/>
  <circle cx="76" cy="52" r="30" fill="#171a21"/>
  <circle cx="92" cy="88" r="5" fill="#e8e6df"/>
</svg>
EOF
}
gen_manifest() {
  printf '# Trivane install manifest v1\n'
  printf '# version: %s\n' "$version"
  printf '# prefix: %s\n' "$prefix"
  printf '# source: %s\n' "$ROOT"
  printf '# engines: %s (servo=%s cef=%s)\n' "$engines" "$want_servo" "$want_cef"
  printf '# installed: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || printf unknown)"
  printf '# Format: F<TAB>relative-path (file/symlink), D<TAB>relative-path (dir).\n'
  printf '# Uninstall deletes only these entries; user data is not listed.\n'
  local i d
  for i in "${!plan_rel[@]}"; do
    printf 'F\t%s\n' "${plan_rel[i]}"
  done
  for d in ${plan_dirs[@]+"${plan_dirs[@]}"}; do
    printf 'D\t%s\n' "$d"
  done
}

# ------------------------------------------------------------------- install
report_checks
if [ "$mode" = check ]; then
  if [ "$check_fail" -eq 0 ]; then
    info "Kiểm tra đạt: sẵn sàng cài (scripts/install.sh --dry-run để xem kế hoạch)."
    exit 0
  fi
  info "Kiểm tra chưa đạt — xem các mục [THIẾU] ở trên."
  exit 1
fi

load_old_manifest
build_plan
if [ "${#plan_rel[@]}" -eq 0 ]; then
  die "không có binary để cài; build trước (cargo build --release -p shadowbrowser --locked) hoặc dùng --binary PATH"
fi
compute_sizes

# Foreign-file + symlinked-parent guard, before writing anything.
foreign=()
for i in "${!plan_rel[@]}"; do
  rel=${plan_rel[i]}
  if parent_has_symlink "$rel"; then
    die "thư mục cha của $prefix/$rel là symlink; từ chối ghi qua symlink (kiểm tra lại prefix)"
  fi
  dest="$prefix/$rel"
  if { [ -e "$dest" ] || [ -L "$dest" ]; } && ! in_old_files "$rel"; then
    # A wrapper we generated earlier (partial install, manifest lost) is
    # recognisable by its marker and safe to replace.
    if [ "$rel" = "$wrapper_rel" ] && [ -f "$dest" ] && grep -q 'shadowbrowser-installer-wrapper' "$dest" 2>/dev/null; then
      :
    else
      foreign+=("$dest")
    fi
  fi
done
if [ "${#foreign[@]}" -gt 0 ] && [ "$force" -eq 0 ]; then
  printf 'install: các file đích sau đã tồn tại và không thuộc bản cài trước:\n' >&2
  printf '  %s\n' "${foreign[@]}" >&2
  die "không ghi đè file lạ; kiểm tra chúng là gì, hoặc thêm --force để thay thế đúng các file này"
fi

# Stale files from a previous install that this plan no longer ships.
stale=()
if [ "$have_old_manifest" -eq 1 ]; then
  for rel in ${old_files[@]+"${old_files[@]}"}; do
    [ "$rel" = "$manifest_rel" ] && continue
    found=0
    for i in "${!plan_rel[@]}"; do
      [ "${plan_rel[i]}" = "$rel" ] && { found=1; break; }
    done
    [ "$found" -eq 0 ] && stale+=("$rel")
  done
fi

free=$(free_bytes); free=${free:-0}
# Copying goes through a temp file beside each destination, so the peak
# extra space is the largest single file (libcef.so) plus all brand-new
# files — not the whole payload again on an upgrade.
need=$new_bytes
[ "$largest_file" -gt "$need" ] && need=$largest_file

engine_label="WebKitGTK hệ thống"
[ "$want_servo" -eq 1 ] && [ "$servo_present" -eq 1 ] && engine_label="$engine_label + Servo"
[ "$want_cef" -eq 1 ] && [ "$cef_present" -eq 1 ] && engine_label="$engine_label + CEF/Chromium"

info ""
if [ "$dry_run" -eq 1 ]; then
  info "DRY-RUN — kế hoạch cài đặt (không ghi gì cả):"
else
  info "Kế hoạch cài đặt:"
fi
info "  Prefix:        $prefix"
info "  Binary:        $prefix/$app_rel/shadowbrowser"
info "  Lệnh chạy:     $prefix/$wrapper_rel"
info "  Desktop entry: $prefix/$desktop_rel"
info "  Icon:          $prefix/$icon_rel"
info "  Nhân:          $engine_label (--engines $engines)"
info "  Số file:       ${#plan_rel[@]} file/symlink, ${#plan_dirs[@]} thư mục"
info "  Dung lượng:    payload $(human "$payload_bytes"), cần trống thêm khoảng $(human "$need"), đĩa còn trống $(human "$free")"
if [ "$have_old_manifest" -eq 1 ]; then
  info "  Bản cũ:        có manifest — đây là nâng cấp; ${#stale[@]} file cũ không còn trong kế hoạch sẽ bị gỡ sau khi copy xong"
fi
if [ "$verbose" -eq 1 ] || [ "$dry_run" -eq 1 ]; then
  info "  Danh sách file:"
  for i in "${!plan_rel[@]}"; do
    info "    ${plan_kind[i]}  $prefix/${plan_rel[i]}"
  done
fi
case ":$PATH:" in
  *":$prefix/bin:"*) ;;
  *) info "  Lưu ý PATH: $prefix/bin chưa có trong PATH; thêm: export PATH=\"$prefix/bin:\$PATH\"" ;;
esac

if [ "$check_fail" -eq 1 ]; then
  if [ "$webkit_ok" -eq 0 ] && [ "$ignore_missing_deps" -eq 1 ] && [ -n "$binary_src" ]; then
    warn "thiếu WebKitGTK nhưng vẫn cài vì có --ignore-missing-deps; binary sẽ không chạy cho tới khi cài libwebkit2gtk-4.1-0"
  elif [ "$dry_run" -eq 1 ]; then
    info "Dry-run xong: kế hoạch ở trên, nhưng kiểm tra chưa đạt nên cài thật sẽ dừng. Sửa các mục [THIẾU] trước."
    exit 1
  else
    die "kiểm tra chưa đạt (xem [THIẾU] ở trên); chưa ghi gì cả"
  fi
fi
if [ "$free" -gt 0 ] && [ "$free" -lt "$need" ]; then
  if [ "$dry_run" -eq 1 ]; then
    info "Dry-run xong: đĩa không đủ chỗ (cần khoảng $(human "$need"), còn $(human "$free")). Cân nhắc --engines none hoặc servo."
    exit 1
  fi
  die "đĩa không đủ chỗ: cần khoảng $(human "$need"), còn $(human "$free"). Cân nhắc --engines none/servo hoặc dọn đĩa trước."
fi

if [ "$dry_run" -eq 1 ]; then
  info "Dry-run xong: không ghi gì cả. Cài thật: scripts/install.sh --engines $engines"
  exit 0
fi

# Copy phase. The manifest is written FIRST (planned entries), so an
# interrupted install can still be cleaned up exactly by --uninstall.
current_tmp=""
cleanup_tmp() {
  if [ -n "$current_tmp" ] && { [ -e "$current_tmp" ] || [ -L "$current_tmp" ]; }; then
    rm -f -- "$current_tmp"
  fi
}
trap cleanup_tmp EXIT

install_one() { # index
  local i=$1 rel=${plan_rel[i]} kind=${plan_kind[i]} src=${plan_src[i]}
  local dest="$prefix/$rel"
  mkdir -p -- "$(dirname -- "$dest")"
  current_tmp="$dest.shadow-tmp.$$"
  rm -f -- "$current_tmp"
  case "$kind" in
    copy)     cp -a -- "$src" "$current_tmp" ;;
    wrapper)  gen_wrapper  > "$current_tmp"; chmod 755 "$current_tmp" ;;
    desktop)  gen_desktop  > "$current_tmp"; chmod 644 "$current_tmp" ;;
    icon)     gen_icon     > "$current_tmp"; chmod 644 "$current_tmp" ;;
    manifest) gen_manifest > "$current_tmp"; chmod 644 "$current_tmp" ;;
    *) die "loại mục kế hoạch không hiểu: $kind" ;;
  esac
  # mv within the same directory replaces the destination atomically and
  # never writes through an existing symlink at the destination.
  mv -f -- "$current_tmp" "$dest"
  current_tmp=""
  [ "$verbose" -eq 1 ] && info "  đã cài: $dest"
  return 0
}

# Every planned directory first (engines/ may legitimately stay empty in a
# WebKit-only install, but it must exist for engine discovery), then the
# manifest, then the files.
for d in ${plan_dirs[@]+"${plan_dirs[@]}"}; do
  mkdir -p -- "$prefix/$d"
done
for i in "${!plan_rel[@]}"; do
  [ "${plan_kind[i]}" = manifest ] && install_one "$i"
done
for i in "${!plan_rel[@]}"; do
  [ "${plan_kind[i]}" = manifest ] && continue
  if [ "${plan_rel[i]}" = "$app_rel/shadowbrowser" ]; then
    info "Đang copy binary + nhân ($engine_label, payload $(human "$payload_bytes"))…"
  fi
  install_one "$i"
done
chmod 755 "$app_root/shadowbrowser" "$prefix/$wrapper_rel"

# Remove stale files from the previous install (validated like uninstall),
# then prune now-empty recorded directories deepest-first.
if [ "${#stale[@]}" -gt 0 ]; then
  removed_stale=0
  for rel in "${stale[@]}"; do
    if rel_is_safe "$rel" && ! parent_has_symlink "$rel"; then
      dest="$prefix/$rel"
      if [ -L "$dest" ] || [ -f "$dest" ]; then
        rm -f -- "$dest"
        removed_stale=$((removed_stale + 1))
      fi
    else
      warn "giữ lại file cũ không an toàn để tự gỡ: $rel"
    fi
  done
  info "Đã gỡ $removed_stale file của bản cũ không còn trong kế hoạch mới."
  dirs_sorted=$(printf '%s\n' ${old_dirs[@]+"${old_dirs[@]}"} | awk '{ print length, $0 }' | sort -rn | cut -d' ' -f2-)
  while IFS= read -r rel; do
    [ -n "$rel" ] || continue
    # Never prune a directory the new plan still uses (engines/ stays even
    # when downgrading full -> none, it is just empty afterwards).
    keep=0
    for d in ${plan_dirs[@]+"${plan_dirs[@]}"}; do
      [ "$d" = "$rel" ] && { keep=1; break; }
    done
    [ "$keep" -eq 1 ] && continue
    if rel_is_safe "$rel" && ! parent_has_symlink "$rel"; then
      rmdir -- "$prefix/$rel" 2>/dev/null || true
    fi
  done <<EOF
$dirs_sorted
EOF
fi

trap - EXIT
info ""
info "Đã cài Trivane $version vào $prefix"
info "  Chạy:          $prefix/$wrapper_rel"
info "  Kiểm tra nhân: $prefix/$wrapper_rel doctor"
info "  Gỡ cài đặt:    scripts/install.sh --uninstall   (dữ liệu người dùng được giữ nguyên)"
info "  Desktop entry đã ghi; nếu menu ứng dụng chưa thấy Trivane, đăng nhập lại hoặc chờ desktop environment quét lại $prefix/share/applications."
