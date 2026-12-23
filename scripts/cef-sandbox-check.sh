#!/usr/bin/env bash
# ShadowBrowser CEF sandbox preflight (READ-ONLY: writes nothing, needs no sudo).
#
# Answers one question: on THIS machine, as THIS user, can the CEF helper
# run with the Chromium sandbox enabled (i.e. without --no-sandbox /
# settings.no_sandbox=true), and through which backend?
#
#   1. Namespace sandbox (preferred): unprivileged user namespaces.
#      Needs kernel support + no AppArmor userns restriction blocking
#      the helper binary.
#   2. Setuid sandbox (fallback): chrome-sandbox owned by root, mode
#      4755, on a mount without nosuid, in a directory chain a normal
#      user cannot rewrite.
#
# If neither holds, Chromium does not degrade silently: it aborts with
# "The SUID sandbox helper binary was found, but is not configured
# correctly" rather than run renderers unsandboxed. That abort is the
# safe failure mode; --no-sandbox is the unsafe one.
#
# Usage: scripts/cef-sandbox-check.sh [helper-path]
#   helper-path defaults to dist/cef/shadow-cef next to this repo, or
#   $SHADOW_CEF_HELPER. Exit 0 = at least one backend looks usable,
#   1 = neither, 2 = inconclusive (e.g. running as root).
set -uo pipefail

# Locate the repo root only when invoked as a real file inside it;
# piped via stdin (bash -s) there is no script dir, so stay in cwd.
script_dir=$(dirname "$0")
if [ -f "$script_dir/../native/cef/shadow_cef.cc" ]; then
  cd "$script_dir/.." || true
fi
helper=${1:-${SHADOW_CEF_HELPER:-dist/cef/shadow-cef}}
helper_dir=$(dirname "$helper")
sandbox_bin="$helper_dir/chrome-sandbox"

ok=0; warn=0; fail=0
say()  { printf '%s\n' "$*"; }
good() { ok=$((ok+1));   printf '  [OK]   %s\n' "$*"; }
meh()  { warn=$((warn+1)); printf '  [WARN] %s\n' "$*"; }
bad()  { fail=$((fail+1)); printf '  [FAIL] %s\n' "$*"; }

say "CEF sandbox preflight (read-only)"
say "  user:   $(id -un) (uid $(id -u))"
say "  kernel: $(uname -r)"
say "  helper: $helper"

# --- running as root invalidates everything below -------------------------
# Chromium refuses to run sandboxed as root, and unshare() as root proves
# nothing about unprivileged user namespaces.
if [ "$(id -u)" -eq 0 ]; then
  say ""
  say "INCONCLUSIVE: running as root. Re-run as the normal desktop user;"
  say "root results say nothing about the unprivileged namespace sandbox."
  exit 2
fi

# --- backend 1: unprivileged user namespaces ------------------------------
say ""
say "Backend 1: namespace sandbox (preferred, no setuid binary)"
ns_ok=0
clone=$(sysctl -n kernel.unprivileged_userns_clone 2>/dev/null || echo "absent")
case "$clone" in
  1) good "kernel.unprivileged_userns_clone=1" ;;
  0) bad  "kernel.unprivileged_userns_clone=0 (userns disabled by sysctl)" ;;
  *) meh  "kernel.unprivileged_userns_clone absent (mainline kernel: userns on unless restricted)" ;;
esac
maxns=$(sysctl -n user.max_user_namespaces 2>/dev/null || echo "?")
if [ "$maxns" = "0" ]; then bad "user.max_user_namespaces=0"; else good "user.max_user_namespaces=$maxns"; fi

restrict=$(sysctl -n kernel.apparmor_restrict_unprivileged_userns 2>/dev/null || echo "absent")
lsm=$(cat /sys/kernel/security/lsm 2>/dev/null || echo "unknown")
say "  LSMs active: $lsm"
case "$restrict" in
  absent) good "no AppArmor userns restriction sysctl (AppArmor not enforcing it here)" ;;
  0)      good "kernel.apparmor_restrict_unprivileged_userns=0" ;;
  1)      meh  "kernel.apparmor_restrict_unprivileged_userns=1: unconfined apps are denied userns unless an AppArmor profile for the exact helper path grants 'userns,' (Ubuntu 23.10+ default)" ;;
  *)      meh  "kernel.apparmor_restrict_unprivileged_userns=$restrict (unexpected value)" ;;
esac

if unshare --user --map-root-user --pid --fork true 2>/dev/null; then
  good "unshare --user works as $(id -un)"
  ns_ok=1
  if [ "$restrict" = "1" ]; then
    meh "but AppArmor profiles attach per executable path: unshare(1) succeeding does not prove $helper is allowed. Check for a profile granting userns to that exact path, or test the real helper."
    ns_ok=0
  fi
else
  bad "unshare --user fails as $(id -un) (namespace sandbox unavailable)"
fi

# AppArmor profile for the helper, if the restriction is on.
if [ "$restrict" = "1" ]; then
  helper_abs=$(readlink -f "$helper" 2>/dev/null || echo "$helper")
  if grep -rqsF "$helper_abs" /etc/apparmor.d/ 2>/dev/null; then
    good "an AppArmor profile mentions $helper_abs (verify it grants 'userns,' and is loaded: aa-status)"
    ns_ok=1
  else
    bad "no AppArmor profile in /etc/apparmor.d/ mentions $helper_abs"
  fi
fi

# --- backend 2: setuid chrome-sandbox -------------------------------------
say ""
say "Backend 2: setuid sandbox (fallback, chrome-sandbox root:4755)"
suid_ok=0
if [ -e "$sandbox_bin" ]; then
  target=$(readlink -f "$sandbox_bin")
  say "  chrome-sandbox: $sandbox_bin -> $target"
  mode=$(stat -c '%a' "$target" 2>/dev/null || echo "?")
  owner=$(stat -c '%U' "$target" 2>/dev/null || echo "?")
  if [ "$owner" = "root" ] && [ "$mode" = "4755" ]; then
    good "owned by root, mode 4755"
    suid_ok=1
  else
    bad "owned by $owner, mode $mode (setuid backend needs root:4755)"
  fi
  # A setuid-root binary a normal user can replace is worse than none:
  # whoever can rewrite the file (or its directory) owns root.
  if [ -w "$target" ]; then
    bad "$target is writable by $(id -un): never chmod 4755 a user-writable file (trivial root escalation). Ship a real root-owned copy in the package instead."
    suid_ok=0
  fi
  target_dir=$(dirname "$target")
  if [ -w "$target_dir" ]; then
    meh "directory $target_dir is writable by $(id -un): a setuid helper there can be swapped out; keep the real helper in a root-owned tree (e.g. /usr/lib/shadowbrowser/...)"
    suid_ok=0
  fi
  # PR_SET_NO_NEW_PRIVS on the parent (containers, some service
  # managers) makes the setuid bit a no-op at exec time: the helper
  # starts unprivileged and Chromium aborts with "The setuid sandbox
  # is not running as root".
  nnp=$(awk '/^NoNewPrivs:/ {print $2}' /proc/self/status 2>/dev/null || echo "?")
  if [ "$nnp" = "1" ]; then
    bad "current process has NoNewPrivs=1: setuid helper cannot gain root at exec (container/service restriction)"
    suid_ok=0
  else
    good "NoNewPrivs=$nnp (setuid exec can gain privileges)"
  fi
  mnt_opts=$(findmnt -T "$target" --first-only -no OPTIONS 2>/dev/null || echo "")
  case ",$mnt_opts," in
    *,nosuid,*) bad "mount for $target has nosuid ($mnt_opts): setuid bit would be ignored"; suid_ok=0 ;;
    "") meh "could not read mount options for $target" ;;
    *) good "mount options allow setuid ($mnt_opts)" ;;
  esac
else
  bad "no chrome-sandbox next to the helper ($sandbox_bin missing)"
fi

# --- code state: is the sandbox even switched on? -------------------------
say ""
say "Code state (native/cef/shadow_cef.cc)"
src="native/cef/shadow_cef.cc"
if [ -f "$src" ]; then
  if grep -q 'AppendSwitch("no-sandbox")' "$src"; then
    bad 'helper still appends the "no-sandbox" switch (sandbox off regardless of backend)'
  else
    good 'no "no-sandbox" switch appended'
  fi
  if grep -qE 'settings\.no_sandbox[[:space:]]*=[[:space:]]*true' "$src"; then
    bad "settings.no_sandbox = true (sandbox off regardless of backend)"
  else
    good "settings.no_sandbox is not true"
  fi
else
  meh "$src not found from here; skipping code check"
fi

# --- verdict ---------------------------------------------------------------
say ""
if [ "$ns_ok" -eq 1 ]; then
  say "VERDICT: namespace sandbox should work on this machine as $(id -un)."
  say "Safe to enable the sandbox in code (remove no-sandbox switch +"
  say "settings.no_sandbox=false); chrome-sandbox can stay mode 755."
  exit 0
elif [ "$suid_ok" -eq 1 ]; then
  say "VERDICT: namespace sandbox unavailable, but the setuid backend is"
  say "correctly installed. Safe to enable the sandbox in code."
  exit 0
else
  say "VERDICT: NEITHER backend is usable as-is. Enabling the sandbox in"
  say "code now would make CEF abort at startup (fail-closed) on this"
  say "machine. Fix one backend first: AppArmor profile granting userns"
  say "to the helper path (preferred on Ubuntu), or ship chrome-sandbox"
  say "as a real root-owned 4755 file in the package. Do NOT paper over"
  say "it by keeping --no-sandbox silently."
  exit 1
fi
