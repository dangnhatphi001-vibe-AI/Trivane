#!/usr/bin/env bash
# ShadowBrowser QA: chụp màn hình home cho 3 bộ nút A/B/C (icon themes).
#
#   A = chrome   (SHADOW_ICON_THEME=chrome)
#   B = outline  (SHADOW_ICON_THEME=outline, mặc định của app)
#   C = glass    (SHADOW_ICON_THEME=glass)
#
# Mỗi bộ chạy một tiến trình riêng dưới Xvfb riêng, HOME/profile tạm riêng
# trong artifacts/icon-themes/tmp-home-<set>, chụp bằng ImageMagick
# `import -window root`, đo RSS của tiến trình chính, rồi kill đúng cây
# tiến trình con của chính script này (process group riêng qua setsid).
#
# Script KHÔNG xoá gì (không rm -rf): thư mục tạm được giữ lại và in ra
# cuối lần chạy để coordinator tự dọn sau khi xem xong. Chạy lại nhiều
# lần được: ảnh/report ghi đè, profile tạm tái dùng (env SHADOW_ICON_THEME
# là override theo lần chạy nên vẫn đúng bộ). Muốn profile sạch hẳn thì
# --fresh: thư mục cũ được đổi tên thành tmp-home-<set>.bak-<epoch>,
# không xoá.
#
# Cách dùng:
#   scripts/qa-icon-themes.sh [--bin PATH] [--wait SEC] [--timeout SEC]
#                             [--out DIR] [--sets "chrome outline glass"]
#                             [--fresh]
# Binary mặc định: bản mới hơn (mtime) trong target/release/shadowbrowser
# và target/debug/shadowbrowser; ghi đè bằng --bin hoặc $SHADOW_QA_BIN.
# Thoát 0 khi cả 3 bộ chụp được ảnh không trắng và tiến trình còn sống
# tới lúc chụp; khác 0 nếu có bộ nào lỗi (xem log từng bộ trong --out).
set -u
cd "$(dirname "$0")/.." || exit 2
ROOT=$PWD

out_dir="$ROOT/artifacts/icon-themes"
bin="${SHADOW_QA_BIN:-}"
wait_sec=8        # chờ cửa sổ + trang home render xong trước khi chụp
timeout_sec=45    # trần cứng cho mỗi bộ (khởi động + chờ + chụp + kill)
sets="chrome outline glass"
fresh=0
width=1280
height=800

while [ $# -gt 0 ]; do
  case "$1" in
    --bin)     bin=$2; shift 2 ;;
    --wait)    wait_sec=$2; shift 2 ;;
    --timeout) timeout_sec=$2; shift 2 ;;
    --out)     out_dir=$2; shift 2 ;;
    --sets)    sets=$2; shift 2 ;;
    --fresh)   fresh=1; shift ;;
    -h|--help) sed -n '2,32p' "$0"; exit 0 ;;
    *) echo "qa-icon-themes: tham số lạ: $1 (xem --help)" >&2; exit 2 ;;
  esac
done

fail() { echo "qa-icon-themes: LỖI: $*" >&2; exit 2; }

# --- kiểm tra công cụ -------------------------------------------------------
command -v Xvfb >/dev/null 2>&1 || \
  fail "thiếu Xvfb (sudo apt install xvfb) — không chụp QA headless được"
command -v import >/dev/null 2>&1 || \
  fail "thiếu ImageMagick 'import' (sudo apt install imagemagick) — không chụp màn hình được"
command -v setsid >/dev/null 2>&1 || \
  fail "thiếu setsid (util-linux) — cần để kill đúng cây tiến trình con"

# --- chọn binary ------------------------------------------------------------
if [ -z "$bin" ]; then
  rel="$ROOT/target/release/shadowbrowser"
  dbg="$ROOT/target/debug/shadowbrowser"
  if [ -x "$rel" ] && [ -x "$dbg" ]; then
    # Bản build mới hơn thắng: sau khi hợp nhất code icon-theme, bản vừa
    # build lại (debug hay release) tự được chọn, không chụp nhầm bản cũ.
    if [ "$rel" -nt "$dbg" ]; then bin=$rel; else bin=$dbg; fi
  elif [ -x "$rel" ]; then bin=$rel
  elif [ -x "$dbg" ]; then bin=$dbg
  else
    fail "không thấy binary: cả target/release/shadowbrowser lẫn target/debug/shadowbrowser đều thiếu — build trước (cargo build -p shadowbrowser) hoặc chỉ --bin PATH"
  fi
fi
[ -x "$bin" ] || fail "binary không chạy được / không tồn tại: $bin"
case "$bin" in /*) ;; *) bin="$ROOT/$bin" ;; esac

mkdir -p "$out_dir" || fail "không tạo được thư mục output: $out_dir"

# --- sysroot env (giống scripts/qa.py apply_sysroot_env) --------------------
# Trên máy trợ lý, WebKitGTK nằm trong target/sysroot (dev-env.sh); binary
# cần LD_LIBRARY_PATH/WEBKIT_EXEC_PATH trỏ vào đó mới khởi động được.
# Trên máy có sẵn thư viện hệ thống thì khối này tự bỏ qua.
for pc in "$ROOT"/target/sysroot/usr/lib/*/pkgconfig; do
  [ -f "$pc/webkit2gtk-4.1.pc" ] || continue
  lib_dir=$(dirname "$pc")
  case ":${LD_LIBRARY_PATH:-}:" in
    *":$lib_dir:"*) ;;
    *) export LD_LIBRARY_PATH="$lib_dir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" ;;
  esac
  [ -d "$lib_dir/webkit2gtk-4.1" ] && \
    export WEBKIT_EXEC_PATH="${WEBKIT_EXEC_PATH:-$lib_dir/webkit2gtk-4.1}"
  egl="$ROOT/target/sysroot/usr/share/glvnd/egl_vendor.d"
  [ -d "$egl" ] && export __EGL_VENDOR_LIBRARY_DIRS="${__EGL_VENDOR_LIBRARY_DIRS:-$egl}"
  export SHADOW_SYSROOT="${SHADOW_SYSROOT:-$ROOT/target/sysroot}"
  break
done

letter_of() {
  case "$1" in
    chrome)  echo a ;;
    outline) echo b ;;
    glass)   echo c ;;
    *)       echo x ;;
  esac
}

# Kill đúng process group của tiến trình con do script này spawn (setsid
# nên PGID = PID). TERM trước, chờ tối đa ~5s, rồi KILL. Không đụng
# tiến trình nào khác.
kill_group() {
  pid=$1
  [ -n "$pid" ] || return 0
  kill -0 "$pid" 2>/dev/null || return 0
  kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null
  n=0
  while kill -0 "$pid" 2>/dev/null && [ "$n" -lt 50 ]; do
    sleep 0.1; n=$((n + 1))
  done
  if kill -0 "$pid" 2>/dev/null; then
    kill -KILL -- "-$pid" 2>/dev/null || kill -KILL "$pid" 2>/dev/null
  fi
  wait "$pid" 2>/dev/null
  return 0
}

app_pid=""
xvfb_pid=""
cleanup_current() {
  kill_group "$app_pid";  app_pid=""
  kill_group "$xvfb_pid"; xvfb_pid=""
}
trap 'cleanup_current; exit 130' INT TERM

rss_kb() {  # VmRSS của tiến trình chính, kB; rỗng nếu đã chết
  awk '/^VmRSS:/ {print $2}' "/proc/$1/status" 2>/dev/null
}

report="$out_dir/report.txt"
{
  echo "ShadowBrowser QA icon themes — $(date '+%Y-%m-%d %H:%M:%S %z')"
  echo "binary: $bin ($(stat -c '%y, %s bytes' "$bin" 2>/dev/null))"
  echo "version (Cargo.toml): $(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
  echo "viewport: ${width}x${height}, chờ ${wait_sec}s/bộ, trần ${timeout_sec}s/bộ"
  echo
} > "$report"

echo "qa-icon-themes: binary = $bin"
echo "qa-icon-themes: output = $out_dir"
overall=0

for set in $sets; do
  letter=$(letter_of "$set")
  if [ "$letter" = x ]; then
    echo "qa-icon-themes: bộ lạ '$set' (chỉ chrome|outline|glass), bỏ qua" >&2
    overall=1; continue
  fi
  shot="$out_dir/home-$letter-$set.png"
  log="$out_dir/app-$letter-$set.log"
  tmp_home="$out_dir/tmp-home-$set"
  if [ "$fresh" = 1 ] && [ -d "$tmp_home" ]; then
    bak="$tmp_home.bak-$(date +%s)"
    mv "$tmp_home" "$bak" && echo "qa-icon-themes: [$set] profile cũ -> $bak (không xoá)"
  fi
  mkdir -p "$tmp_home/.config" "$tmp_home/.cache" "$tmp_home/.local/share"
  deadline=$((SECONDS + timeout_sec))
  status="FAIL"; detail=""; rss=""

  # Xvfb riêng cho bộ này; -displayfd ghi số display ra file.
  disp_file="$out_dir/.display-$set.txt"
  : > "$disp_file"
  setsid Xvfb -displayfd 3 -screen 0 "${width}x${height}x24" -nolisten tcp \
    3>"$disp_file" >/dev/null 2>"$out_dir/xvfb-$set.log" &
  xvfb_pid=$!
  display=""
  while [ "$SECONDS" -lt "$deadline" ]; do
    display=$(tr -dc '0-9' < "$disp_file" 2>/dev/null)
    [ -n "$display" ] && break
    kill -0 "$xvfb_pid" 2>/dev/null || break
    sleep 0.1
  done

  if [ -z "$display" ]; then
    detail="Xvfb không cấp display (xem xvfb-$set.log)"
  else
    setsid env \
      DISPLAY=":$display" \
      HOME="$tmp_home" \
      XDG_CONFIG_HOME="$tmp_home/.config" \
      XDG_CACHE_HOME="$tmp_home/.cache" \
      XDG_DATA_HOME="$tmp_home/.local/share" \
      SHADOW_HOME="$tmp_home/shadow-home" \
      SHADOW_ROOT="$ROOT" \
      SHADOW_ICON_THEME="$set" \
      GDK_BACKEND=x11 \
      LIBGL_ALWAYS_SOFTWARE=1 \
      "$bin" shadow://home >"$log" 2>&1 &
    app_pid=$!

    # Chờ cửa sổ/trang home ổn định; chết sớm thì báo ngay kèm log.
    waited=0
    while [ "$waited" -lt "$wait_sec" ] && [ "$SECONDS" -lt "$deadline" ]; do
      kill -0 "$app_pid" 2>/dev/null || break
      sleep 1; waited=$((waited + 1))
    done

    if ! kill -0 "$app_pid" 2>/dev/null; then
      wait "$app_pid" 2>/dev/null; rc=$?
      detail="app thoát sớm rc=$rc sau ~${waited}s (xem app-$letter-$set.log)"
      app_pid=""
    elif [ "$SECONDS" -ge "$deadline" ]; then
      detail="quá trần ${timeout_sec}s trước khi chụp được"
    else
      # RSS tiến trình chính: 3 mẫu cách nhau 1s, lấy mẫu cuối (idle-ish).
      rss=""
      for _ in 1 2 3; do
        r=$(rss_kb "$app_pid"); [ -n "$r" ] && rss=$r
        sleep 1
      done
      # Chụp root window; ghi file tạm rồi mv để không để lại PNG cụt.
      if DISPLAY=":$display" import -window root "$shot.tmp.png" 2>>"$log" \
         && [ -s "$shot.tmp.png" ]; then
        mv "$shot.tmp.png" "$shot"
        size=$(stat -c '%s' "$shot")
        # Ảnh trắng/một màu = cửa sổ chưa render; identify là tuỳ chọn.
        stddev=""
        if command -v identify >/dev/null 2>&1; then
          stddev=$(identify -format '%[fx:standard_deviation]' "$shot" 2>/dev/null)
        fi
        if [ -n "$stddev" ] && awk "BEGIN{exit !($stddev < 0.001)}"; then
          detail="ảnh chụp gần như một màu (stddev=$stddev) — cửa sổ có thể chưa render"
        else
          status="OK"
          detail="ảnh ${size} bytes${stddev:+, stddev=$stddev}"
        fi
      else
        detail="import chụp thất bại (xem app-$letter-$set.log)"
      fi
    fi
  fi

  cleanup_current
  rss_mb=""
  [ -n "$rss" ] && rss_mb=$(awk "BEGIN{printf \"%.1f\", $rss/1024}")
  line="[$letter/$set] $status — $shot${rss_mb:+, RSS tiến trình chính ${rss_mb} MiB (${rss} kB)} — $detail"
  echo "qa-icon-themes: $line"
  echo "$line" >> "$report"
  [ "$status" = OK ] || overall=1
done

{
  echo
  echo "Thư mục tạm (script không tự xoá — coordinator dọn tay khi xong):"
  for set in $sets; do echo "  $out_dir/tmp-home-$set"; done
  echo "Log từng bộ: $out_dir/app-<a|b|c>-<set>.log, xvfb-<set>.log"
} >> "$report"

echo "qa-icon-themes: report = $report"
echo "qa-icon-themes: thư mục tạm giữ lại trong $out_dir/tmp-home-* (không tự xoá; coordinator dọn tay)"
if [ "$overall" = 0 ]; then
  echo "qa-icon-themes: XONG — cả 3 bộ OK. So 3 ảnh home-a-chrome/home-b-outline/home-c-glass bằng mắt: toolbar/menu/tab phải khác nhau đúng bộ; giống hệt nhau = binary chưa có icon theme hoặc env chưa ăn."
else
  echo "qa-icon-themes: CÓ BỘ LỖI — xem report + log ở trên" >&2
fi
exit "$overall"
