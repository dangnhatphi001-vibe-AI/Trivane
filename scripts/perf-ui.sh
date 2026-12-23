#!/bin/sh
# perf-ui.sh — đo UI ShadowBrowser dưới Xvfb: thời gian tới cửa sổ hiện,
# RSS + CPU idle của cây tiến trình. Tái lập phép đo trong
# docs/PERF-UI-2026-12-22.md.
#
#   scripts/perf-ui.sh [binary] [runs] [idle_seconds]
#   scripts/perf-ui.sh target/release/shadowbrowser 3 5
#
# LƯU Ý: Xvfb = software-GL, không có compositor/VSync như máy thật
# (Wayland + R7 430). Số ở đây chỉ so sánh tương đối trước/sau trên
# cùng máy trợ lý, KHÔNG đại diện cảm giác lag trên PC của PhiShadow.
# Profile tạm: mktemp -d /tmp/shadow-perf-ui.XXXXXX, in rõ đường dẫn,
# dọn bằng find -delete trên đúng thư mục đó (không rm -rf).
set -u
cd "$(dirname "$0")/.." || exit 1
BIN="${1:-target/release/shadowbrowser}"
RUNS="${2:-3}"
IDLE="${3:-5}"
[ -x "$BIN" ] || { echo "LỖI: không thấy binary chạy được: $BIN" >&2; exit 1; }
command -v Xvfb >/dev/null || { echo "LỖI: thiếu Xvfb" >&2; exit 1; }
HAVE_SHOT=0
command -v import >/dev/null && command -v convert >/dev/null && HAVE_SHOT=1
CLK=$(getconf CLK_TCK 2>/dev/null || echo 100)
# Sysroot env: WebKitGTK on assistant machine lives in target/sysroot.
for pc in "$PWD"/target/sysroot/usr/lib/*/pkgconfig; do
  [ -f "$pc/webkit2gtk-4.1.pc" ] || continue
  lib_dir=$(dirname "$pc")
  case ":${LD_LIBRARY_PATH:-}:" in *":$lib_dir:"*) ;; *) export LD_LIBRARY_PATH="$lib_dir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}";; esac
  [ -d "$lib_dir/webkit2gtk-4.1" ] && export WEBKIT_EXEC_PATH="${WEBKIT_EXEC_PATH:-$lib_dir/webkit2gtk-4.1}"
  egl="$PWD/target/sysroot/usr/share/glvnd/egl_vendor.d"
  [ -d "$egl" ] && export __EGL_VENDOR_LIBRARY_DIRS="${__EGL_VENDOR_LIBRARY_DIRS:-$egl}"
  export SHADOW_SYSROOT="${SHADOW_SYSROOT:-$PWD/target/sysroot}"
  break
done

tree_pids() { # pid + mọi con cháu
  echo "$1"
  for c in $(pgrep -P "$1" 2>/dev/null); do tree_pids "$c"; done
}
tree_rss_kb() {
  total=0
  for p in $(tree_pids "$1"); do
    r=$(awk '/^VmRSS:/{print $2}' "/proc/$p/status" 2>/dev/null || echo 0)
    total=$((total + ${r:-0}))
  done
  echo "$total"
}
tree_cpu_ticks() {
  total=0
  for p in $(tree_pids "$1"); do
    t=$(awk '{print $14+$15}' "/proc/$p/stat" 2>/dev/null || echo 0)
    total=$((total + ${t:-0}))
  done
  echo "$total"
}
now_ms() { date +%s%3N; }

run=1
while [ "$run" -le "$RUNS" ]; do
  PROFILE=$(mktemp -d /tmp/shadow-perf-ui.XXXXXX)
  echo "run $run/$RUNS profile=$PROFILE bin=$BIN"
  # Xvfb tự chọn display trống, in số display ra fd 1.
  Xvfb -displayfd 3 -screen 0 1280x800x24 -nolisten tcp 3>"$PROFILE/display" 2>"$PROFILE/xvfb.log" &
  XVFB_PID=$!
  i=0; while [ ! -s "$PROFILE/display" ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i+1)); done
  DISP=$(cat "$PROFILE/display" 2>/dev/null)
  if [ -z "$DISP" ]; then echo "LỖI: Xvfb không cấp display (xem $PROFILE/xvfb.log)" >&2; kill $XVFB_PID 2>/dev/null; exit 1; fi

  T0=$(now_ms)
  DISPLAY=":$DISP" SHADOW_HOME="$PROFILE/home" SHADOW_ROOT="$PWD" \
    LIBGL_ALWAYS_SOFTWARE=1 timeout 60 "$BIN" >"$PROFILE/app.log" 2>&1 &
  APP_PID=$!
  # timeout(1) bọc ngoài: pid thật là con của nó.
  sleep 0.2; REAL_PID=$(pgrep -P "$APP_PID" | head -1); REAL_PID=${REAL_PID:-$APP_PID}

  # Cửa sổ hiện = screenshot root không còn trống (stddev > 0.01).
  WIN_MS="n/a"
  if [ "$HAVE_SHOT" = 1 ]; then
    deadline=$(( $(now_ms) + 20000 ))
    while [ "$(now_ms)" -lt "$deadline" ]; do
      kill -0 "$REAL_PID" 2>/dev/null || break
      if DISPLAY=":$DISP" import -window root "$PROFILE/shot.png" 2>/dev/null; then
        sd=$(convert "$PROFILE/shot.png" -format '%[fx:standard_deviation]' info: 2>/dev/null || echo 0)
        big=$(awk -v s="$sd" 'BEGIN{print (s>0.01)?1:0}')
        if [ "$big" = 1 ]; then WIN_MS=$(( $(now_ms) - T0 )); break; fi
      fi
      sleep 0.1
    done
  else
    sleep 2
  fi
  if ! kill -0 "$REAL_PID" 2>/dev/null; then
    echo "LỖI: app thoát sớm, log:" >&2; tail -20 "$PROFILE/app.log" >&2
    kill $XVFB_PID 2>/dev/null; exit 1
  fi
  if [ "$HAVE_SHOT" = 1 ]; then echo "  window_shown_ms=$WIN_MS (screenshot stddev, poll 100ms; gồm chi phí import/convert)"; else echo "  window_shown_ms=n/a (thiếu ImageMagick import/convert)"; fi

  sleep 1 # settle sau first paint
  RSS1=$(tree_rss_kb "$REAL_PID"); CPU1=$(tree_cpu_ticks "$REAL_PID"); S0=$(now_ms)
  if command -v pidstat >/dev/null; then
    pidstat -p "$REAL_PID" 1 "$IDLE" >"$PROFILE/pidstat.txt" 2>/dev/null &
  fi
  sleep "$IDLE"
  RSS2=$(tree_rss_kb "$REAL_PID"); CPU2=$(tree_cpu_ticks "$REAL_PID"); S1=$(now_ms)
  WALL_MS=$((S1 - S0))
  CPU_PCT=$(awk -v d=$((CPU2-CPU1)) -v clk="$CLK" -v wall="$WALL_MS" \
    'BEGIN{printf "%.2f", (wall>0)? (d/clk)/(wall/1000)*100 : 0}')
  NPROC=$(tree_pids "$REAL_PID" | wc -l)
  echo "  idle_${IDLE}s: rss_kb_start=$RSS1 rss_kb_end=$RSS2 cpu_pct_one_core=$CPU_PCT procs=$NPROC"
  [ -f "$PROFILE/pidstat.txt" ] && grep -A2 Average "$PROFILE/pidstat.txt" | tail -2 | sed 's/^/  pidstat: /'

  kill "$REAL_PID" 2>/dev/null; sleep 0.5; kill -9 "$REAL_PID" 2>/dev/null
  kill "$APP_PID" $XVFB_PID 2>/dev/null; wait 2>/dev/null
  case "$PROFILE" in
    /tmp/shadow-perf-ui.*) find "$PROFILE" -depth -delete 2>/dev/null; echo "  cleaned $PROFILE" ;;
    *) echo "  GIỮ LẠI (đường dẫn lạ, không tự dọn): $PROFILE" ;;
  esac
  run=$((run+1))
done
echo "Xong. Nhớ: Xvfb software-GL != máy thật; chỉ so tương đối cùng môi trường."
