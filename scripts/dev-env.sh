#!/bin/sh
# ShadowBrowser build environment without sudo.
#
# The Rust shell links system GTK3/WebKitGTK (gtk, webkit2gtk, soup3,
# libdbus sys crates). Their build scripts need pkg-config metadata
# (gtk+-3.0.pc, webkit2gtk-4.1.pc, ...) and the linker needs the
# unversioned dev symlinks (-lwebkit2gtk-4.1, -lgtk-3, ...). A machine
# with only the runtime libraries (or none of WebKitGTK at all, like the
# agent VM) fails `cargo test --workspace` at link time.
#
# This script rebuilds that environment inside the repo, no root needed:
#   1. apt-get update into target/sysroot/apt/ (isolated lists/cache,
#      the system /var/lib/apt is never touched)
#   2. resolve the dependency closure of the -dev packages with
#      `apt-get install --simulate --no-install-recommends`
#   3. apt-get download those .debs into target/sysroot/debs/
#   4. dpkg-deb -x each .deb into target/sysroot/ (no maintainer
#      scripts run, nothing is installed system-wide)
#   5. rewrite prefix= in the extracted .pc files to the sysroot and
#      repoint dangling dev symlinks (libgtk-3.so -> libgtk-3.so.0)
#      at the system runtime library when the runtime package was
#      already installed and therefore not downloaded
#   6. export PKG_CONFIG_PATH / LIBRARY_PATH / LD_LIBRARY_PATH
#
# Usage:
#   . scripts/dev-env.sh            # source it (from the repo root, or
#                                   # anywhere under bash), then build:
#   cargo test --workspace
#
#   scripts/dev-env.sh              # executed: set up, print export lines
#   eval "$(scripts/dev-env.sh)"    # same effect as sourcing
#   scripts/dev-env.sh --check      # verify only, download nothing
#   scripts/dev-env.sh --force      # re-resolve, re-download, re-extract
#
# Overrides: SHADOW_SYSROOT (default <repo>/target/sysroot),
# SHADOW_ROOT (repo root), SHADOW_DEV_ENV_FORCE_SYSROOT=1 (build/use the
# sysroot even when the system already has the -dev packages),
# SHADOW_DEV_ENV_SKIP_UPDATE=1 (reuse apt lists already in the sysroot).
#
# If the system already provides everything, sourcing is a no-op apart
# from adding ~/.cargo/bin to PATH when cargo lives there.
# Nothing here deletes files; target/ is gitignored, so the whole
# sysroot can be dropped by deleting target/sysroot by hand.

_shadow_dev_env_log() { printf '%s\n' "dev-env: $*" >&2; }

# Prepend $2 to colon-list variable named $1, unless already present.
_shadow_dev_env_prepend() {
    eval "_sde_cur=\${$1:-}"
    case ":$_sde_cur:" in
        *":$2:"*) ;;
        *) eval "$1=\"$2\${_sde_cur:+:\$_sde_cur}\"; export $1" ;;
    esac
    unset _sde_cur
}

_shadow_dev_env_root() {
    if [ -n "${SHADOW_ROOT:-}" ]; then
        printf '%s\n' "$SHADOW_ROOT"
        return 0
    fi
    # bash keeps the sourced path in BASH_SOURCE; $0 covers execution.
    _sde_src=""
    if [ -n "${BASH_VERSION:-}" ]; then
        eval '_sde_src=${BASH_SOURCE[0]:-}'
    fi
    case "$_sde_src" in
        */scripts/dev-env.sh)
            (cd "$(dirname "$_sde_src")/.." && pwd)
            return 0
            ;;
    esac
    case "$0" in
        */scripts/dev-env.sh)
            (cd "$(dirname "$0")/.." && pwd)
            return 0
            ;;
    esac
    # Sourced from a POSIX sh: walk up from $PWD to the workspace root.
    _sde_dir=$PWD
    while [ "$_sde_dir" != "/" ]; do
        if [ -f "$_sde_dir/crates/shadowbrowser/Cargo.toml" ] &&
           [ -f "$_sde_dir/Cargo.toml" ]; then
            printf '%s\n' "$_sde_dir"
            return 0
        fi
        _sde_dir=$(dirname "$_sde_dir")
    done
    return 1
}

_shadow_dev_env_multiarch() {
    if command -v dpkg-architecture >/dev/null 2>&1; then
        dpkg-architecture -qDEB_HOST_MULTIARCH 2>/dev/null && return 0
    fi
    case "$(uname -m)" in
        x86_64) printf '%s\n' "x86_64-linux-gnu" ;;
        aarch64) printf '%s\n' "aarch64-linux-gnu" ;;
        *) printf '%s\n' "$(uname -m)-linux-gnu" ;;
    esac
}

# True when pkg-config + the dev symlinks resolve without a sysroot.
_shadow_dev_env_system_ok() {
    command -v pkg-config >/dev/null 2>&1 || return 1
    pkg-config --exists gtk+-3.0 webkit2gtk-4.1 javascriptcoregtk-4.1 \
        libsoup-3.0 dbus-1 atk gdk-pixbuf-2.0 2>/dev/null || return 1
    for _sde_lib in libwebkit2gtk-4.1.so libgtk-3.so libsoup-3.0.so; do
        [ -e "/usr/lib/$_sde_multiarch/$_sde_lib" ] ||
        [ -e "/usr/lib/$_sde_lib" ] || return 1
    done
    # Servo (engines test) also needs libgstplay at load time.
    [ -e "/usr/lib/$_sde_multiarch/libgstplay-1.0.so.0" ] || return 1
    return 0
}

_shadow_dev_env_export_sysroot() {
    # Prepend in reverse priority order: multiarch pkgconfig ends first.
    _shadow_dev_env_prepend PKG_CONFIG_PATH \
        "$_sde_sysroot/usr/lib/pkgconfig"
    _shadow_dev_env_prepend PKG_CONFIG_PATH \
        "$_sde_sysroot/usr/share/pkgconfig"
    _shadow_dev_env_prepend PKG_CONFIG_PATH \
        "$_sde_sysroot/usr/lib/$_sde_multiarch/pkgconfig"
    _shadow_dev_env_prepend LIBRARY_PATH \
        "$_sde_sysroot/usr/lib/$_sde_multiarch"
    _shadow_dev_env_prepend LD_LIBRARY_PATH \
        "$_sde_sysroot/usr/lib/$_sde_multiarch"
    if [ -d "$_sde_sysroot/lib/$_sde_multiarch" ]; then
        _shadow_dev_env_prepend LIBRARY_PATH "$_sde_sysroot/lib/$_sde_multiarch"
        _shadow_dev_env_prepend LD_LIBRARY_PATH "$_sde_sysroot/lib/$_sde_multiarch"
    fi
    # WebKit helper processes (WebKitWebProcess etc.) live under a
    # compiled-in /usr/lib path; point WebKit at the sysroot copies so
    # they match the sysroot library version.
    if [ -d "$_sde_sysroot/usr/lib/$_sde_multiarch/webkit2gtk-4.1" ]; then
        WEBKIT_EXEC_PATH="$_sde_sysroot/usr/lib/$_sde_multiarch/webkit2gtk-4.1"
        export WEBKIT_EXEC_PATH
    fi
    # servoshell loads libEGL.so.1 from the sysroot (LD_LIBRARY_PATH),
    # but glvnd only searches the compiled-in /usr/share/glvnd/
    # egl_vendor.d for the Mesa vendor JSON. On a machine without
    # system libegl-mesa0 that dir is absent, EGL finds no platform,
    # and surfman panics (exit 101, x11/connection.rs assert) even
    # under Xvfb. Point glvnd at the sysroot copy.
    if [ -d "$_sde_sysroot/usr/share/glvnd/egl_vendor.d" ]; then
        _shadow_dev_env_prepend __EGL_VENDOR_LIBRARY_DIRS \
            "$_sde_sysroot/usr/share/glvnd/egl_vendor.d"
    fi
    SHADOW_SYSROOT="$_sde_sysroot"
    export SHADOW_SYSROOT
}

_shadow_dev_env_apt() {
    # Isolated apt state inside the sysroot: no root, no system lists.
    # When run as root apt drops privileges to _apt, which cannot write
    # into the repo; keep the sandbox user as root in that case only.
    if [ "$(id -u)" = "0" ]; then
        apt-get -o "Dir::State::lists=$_sde_sysroot/apt/lists" \
                -o "Dir::Cache=$_sde_sysroot/apt/cache" \
                -o "APT::Sandbox::User=root" "$@"
    else
        apt-get -o "Dir::State::lists=$_sde_sysroot/apt/lists" \
                -o "Dir::Cache=$_sde_sysroot/apt/cache" "$@"
    fi
}

_shadow_dev_env_build_sysroot() {
    # libgstreamer-plugins-bad1.0-0 is runtime-only: servoshell links
    # libgstplay-1.0.so.0, without it the engines test exits 127.
    _sde_top="libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libdbus-1-dev libgstreamer-plugins-bad1.0-0"
    mkdir -p "$_sde_sysroot/apt/lists/partial" \
             "$_sde_sysroot/apt/cache/archives/partial" \
             "$_sde_sysroot/debs" "$_sde_sysroot/usr" || return 1

    if [ "${SHADOW_DEV_ENV_SKIP_UPDATE:-}" = "1" ] &&
       ls "$_sde_sysroot/apt/lists/"*_Packages >/dev/null 2>&1; then
        _shadow_dev_env_log "reusing apt lists in $_sde_sysroot/apt/lists"
    else
        _shadow_dev_env_log "apt-get update (isolated lists in target/sysroot/apt)"
        # A failed mirror is a warning as long as one archive answered;
        # the simulate step below is the real gate.
        _shadow_dev_env_apt -o Acquire::Languages=none update ||
            _shadow_dev_env_log "warning: apt-get update reported errors, continuing"
    fi

    _shadow_dev_env_log "resolving closure of: $_sde_top"
    # shellcheck disable=SC2086
    if ! _shadow_dev_env_apt install --simulate --no-install-recommends \
            $_sde_top 2>/dev/null |
         awk '/^Inst / {print $2}' > "$_sde_sysroot/packages.txt"; then
        _shadow_dev_env_log "error: apt could not resolve $_sde_top"
        _shadow_dev_env_log "check network + apt sources, or install system-wide:"
        _shadow_dev_env_log "  sudo apt install $_sde_top pkg-config"
        return 1
    fi
    _sde_count=$(wc -l < "$_sde_sysroot/packages.txt" | tr -d ' ')
    _shadow_dev_env_log "closure: $_sde_count packages (already-installed ones excluded)"
    if [ "$_sde_count" = "0" ] && ! _shadow_dev_env_system_ok; then
        _shadow_dev_env_log "error: closure is empty but system dev packages are missing (apt lists stale?)"
        return 1
    fi
    # Always download the top packages themselves, even when already
    # installed system-wide (then they are absent from the closure):
    # the sysroot must carry their .pc files and dev symlinks so it
    # stays usable if the system packages go away. Dangling symlinks
    # to system runtime libs are repaired after extraction.
    { cat "$_sde_sysroot/packages.txt"
      for _sde_pkg in $_sde_top; do printf '%s\n' "$_sde_pkg"; done
    } | sort -u > "$_sde_sysroot/download.txt"

    # Download only .debs that are missing or the wrong size, so a
    # re-run after an interrupted download resumes instead of refetching.
    _sde_missing=""
    # shellcheck disable=SC2046,SC2086
    for _sde_line in $(_shadow_dev_env_apt download --print-uris \
            $(cat "$_sde_sysroot/download.txt") 2>/dev/null |
            awk '{print $2 ":" $3}'); do
        _sde_file=${_sde_line%:*}
        _sde_size=${_sde_line##*:}
        _sde_pkg=${_sde_file%%_*}
        if [ -f "$_sde_sysroot/debs/$_sde_file" ] &&
           [ "$(wc -c < "$_sde_sysroot/debs/$_sde_file" | tr -d ' ')" = "$_sde_size" ]; then
            continue
        fi
        _sde_missing="$_sde_missing $_sde_pkg"
    done
    if [ -n "$_sde_missing" ]; then
        _shadow_dev_env_log "apt-get download:$_sde_missing"
        # shellcheck disable=SC2086
        (cd "$_sde_sysroot/debs" && _shadow_dev_env_apt download $_sde_missing) ||
            return 1
    else
        _shadow_dev_env_log "all .debs already in target/sysroot/debs"
    fi

    _shadow_dev_env_log "extracting .debs into $_sde_sysroot (dpkg-deb -x)"
    for _sde_deb in "$_sde_sysroot/debs/"*.deb; do
        [ -f "$_sde_deb" ] || continue
        dpkg-deb -x "$_sde_deb" "$_sde_sysroot" || return 1
    done

    # .pc files ship prefix=/usr; relocate them into the sysroot.
    for _sde_pc in "$_sde_sysroot/usr/lib/$_sde_multiarch/pkgconfig/"*.pc \
                   "$_sde_sysroot/usr/share/pkgconfig/"*.pc \
                   "$_sde_sysroot/usr/lib/pkgconfig/"*.pc; do
        [ -f "$_sde_pc" ] || continue
        sed -i -e "s|^prefix=.*|prefix=$_sde_sysroot/usr|" \
               -e "s|=/usr/|=$_sde_sysroot/usr/|g" "$_sde_pc" || return 1
    done

    # Dev symlinks whose runtime package was already installed system-
    # wide dangle inside the sysroot (libgtk-3.so -> libgtk-3.so.0 with
    # no libgtk-3.so.0 next to it). Repoint those at the system library.
    for _sde_link in "$_sde_sysroot/usr/lib/$_sde_multiarch/"*.so \
                     "$_sde_sysroot/usr/lib/$_sde_multiarch/"*.so.*; do
        [ -L "$_sde_link" ] && [ ! -e "$_sde_link" ] || continue
        _sde_target=$(readlink "$_sde_link")
        case "$_sde_target" in
            /*) [ -e "$_sde_target" ] && continue ;;
            *)
                if [ -e "/usr/lib/$_sde_multiarch/$_sde_target" ]; then
                    ln -sf "/usr/lib/$_sde_multiarch/$_sde_target" "$_sde_link"
                elif [ -e "/lib/$_sde_multiarch/$_sde_target" ]; then
                    ln -sf "/lib/$_sde_multiarch/$_sde_target" "$_sde_link"
                fi
                ;;
        esac
    done

    {
        printf 'built: %s\n' "$(date '+%Y-%m-%d %H:%M:%S %z')"
        printf 'packages: %s\n' "$_sde_count"
        printf 'top: %s\n' "$_sde_top"
    } > "$_sde_sysroot/.dev-env-done"
    return 0
}

_shadow_dev_env_verify() {
    _sde_mods="gtk+-3.0 webkit2gtk-4.1 javascriptcoregtk-4.1 libsoup-3.0 dbus-1 atk gdk-pixbuf-2.0"
    # shellcheck disable=SC2086
    if ! pkg-config --exists $_sde_mods 2>/dev/null; then
        _shadow_dev_env_log "error: pkg-config still cannot find: $_sde_mods"
        # shellcheck disable=SC2086
        pkg-config --print-errors --exists $_sde_mods 2>&1 | head -n 5 >&2
        return 1
    fi
    # shellcheck disable=SC2086
    _shadow_dev_env_log "pkg-config: $(pkg-config --modversion gtk+-3.0 webkit2gtk-4.1 libsoup-3.0 dbus-1 2>/dev/null | tr '\n' ' ')(gtk/webkit/soup/dbus)"
    # Link + run a probe against the exact -l flags that used to fail;
    # running it also proves the loader resolves the transitive libs.
    if command -v cc >/dev/null 2>&1; then
        _sde_probe="$_sde_sysroot/link-probe"
        if printf 'int main(void){return 0;}\n' |
           cc -x c - -o "$_sde_probe" \
              -lwebkit2gtk-4.1 -ljavascriptcoregtk-4.1 -lgtk-3 -lgdk-3 \
              -lsoup-3.0 -latk-1.0 -lgdk_pixbuf-2.0 -ldbus-1 2>/dev/null &&
           "$_sde_probe"; then
            _shadow_dev_env_log "link probe OK (-lwebkit2gtk-4.1 -lgtk-3 -lsoup-3.0 -ldbus-1 ...)"
        else
            _shadow_dev_env_log "error: link/run probe failed; check LIBRARY_PATH/LD_LIBRARY_PATH"
            return 1
        fi
    fi
    return 0
}

_shadow_dev_env_print_exports() {
    for _sde_var in PKG_CONFIG_PATH LIBRARY_PATH LD_LIBRARY_PATH \
                    WEBKIT_EXEC_PATH __EGL_VENDOR_LIBRARY_DIRS \
                    SHADOW_SYSROOT PATH; do
        eval "_sde_val=\${$_sde_var:-}"
        [ -n "$_sde_val" ] && printf 'export %s=%s\n' "$_sde_var" "$_sde_val"
    done
    unset _sde_var _sde_val
}

_shadow_dev_env_main() {
    _sde_mode=setup
    for _sde_arg in "$@"; do
        case "$_sde_arg" in
            --check) _sde_mode=check ;;
            --force) _sde_mode=force ;;
            --help|-h)
                sed -n '2,45p' "$0" 2>/dev/null | sed 's/^# \{0,1\}//' >&2
                return 0
                ;;
            *)
                _shadow_dev_env_log "unknown argument: $_sde_arg (try --help)"
                return 2
                ;;
        esac
    done

    _sde_root=$(_shadow_dev_env_root) || {
        _shadow_dev_env_log "error: cannot find repo root; cd to it or set SHADOW_ROOT"
        return 1
    }
    _sde_multiarch=$(_shadow_dev_env_multiarch)
    _sde_sysroot=${SHADOW_SYSROOT:-"$_sde_root/target/sysroot"}

    if [ -d "$HOME/.cargo/bin" ]; then
        _shadow_dev_env_prepend PATH "$HOME/.cargo/bin"
    fi

    if [ "${SHADOW_DEV_ENV_FORCE_SYSROOT:-}" != "1" ] &&
       [ "$_sde_mode" != "force" ] && _shadow_dev_env_system_ok; then
        _shadow_dev_env_log "system GTK3/WebKitGTK dev packages found; no sysroot needed"
        return 0
    fi

    if [ "$_sde_mode" = "check" ]; then
        _shadow_dev_env_export_sysroot
        _shadow_dev_env_verify
        return $?
    fi

    if [ "$_sde_mode" = "force" ] ||
       [ ! -f "$_sde_sysroot/.dev-env-done" ] ||
       [ ! -f "$_sde_sysroot/usr/lib/$_sde_multiarch/pkgconfig/webkit2gtk-4.1.pc" ] ||
       { [ ! -e "$_sde_sysroot/usr/lib/$_sde_multiarch/libgstplay-1.0.so.0" ] &&
         [ ! -e "/usr/lib/$_sde_multiarch/libgstplay-1.0.so.0" ]; }; then
        for _sde_tool in apt-get dpkg-deb pkg-config; do
            command -v "$_sde_tool" >/dev/null 2>&1 || {
                _shadow_dev_env_log "error: $_sde_tool not found (Debian/Ubuntu assumed)"
                return 1
            }
        done
        _shadow_dev_env_build_sysroot || return 1
    else
        _shadow_dev_env_log "sysroot ready at $_sde_sysroot (use --force to rebuild)"
    fi

    _shadow_dev_env_export_sysroot
    _shadow_dev_env_verify || return 1
    _shadow_dev_env_log "ready: cargo test --workspace"
    return 0
}

# Executed (./scripts/dev-env.sh) vs sourced (. scripts/dev-env.sh):
# when sourced, $0 is the caller's shell/script, not this file.
case "$0" in
    */dev-env.sh|dev-env.sh)
        _shadow_dev_env_main "$@"
        _sde_rc=$?
        # Executed mode prints eval-able exports on stdout; logs went
        # to stderr. --check/--help print nothing extra.
        if [ "$_sde_rc" = "0" ]; then
            case " $* " in
                *" --check "*|*" --help "*|*" -h "*) ;;
                *) _shadow_dev_env_print_exports ;;
            esac
        fi
        exit "$_sde_rc"
        ;;
    *)
        _shadow_dev_env_main "$@"
        ;;
esac
