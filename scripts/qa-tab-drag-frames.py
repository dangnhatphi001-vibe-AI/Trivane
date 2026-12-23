#!/usr/bin/env python3
"""ShadowBrowser QA frame harness — kéo tab (tab drag) p95/dropped.

Micro QA riêng (22/12/2026), bổ sung cho scripts/perf-m0.py:
perf-m0 đo MỘT lần kéo trong phiên tổng; harness này chỉ chuyên kéo tab,
lặp N lần (mặc định 20 — cổng M1 "thả đúng 20/20" trong
docs/KE-HOACH-DAP-KIEN-TRUC-2026-12-22.md mục 6), kéo qua lại hai chiều,
và phán quyết theo từng lần + gộp toàn bộ interval:

  M1: fps present >= 70, frame interval p95 <= 14,5ms,
      dropped (interval > 20ms) < 2%, thả đúng 20/20.

Ba chế độ, không sửa code chính, không cài/publish gì:

  --selftest          Trace tổng hợp xác định (75Hz hoàn hảo / jitter /
                      rớt frame biết trước / tĩnh không drag) -> kiểm
                      chứng toán p50/p95/p99/dropped/missed-vsync của
                      chính harness, không cần màn hình. Chạy cái này
                      trước khi tin bất kỳ số live nào.
  --analyze TRACE     Đọc trace.json (do chế độ live ghi, hoặc trace
                      tổng hợp) và tính lại stats + verdict. Trace phải
                      có mốc frame thô; file chỉ có số gộp (vd
                      results.json của perf-m0) sẽ bị báo thiếu dữ liệu
                      thay vì đoán.
  (mặc định) live     Xvfb riêng + fixture server + app WebKit, mở
                      --tabs tab, kéo tab đầu qua lại --reps lần, chụp
                      tab bar trước/sau mỗi lần, ghi trace.json +
                      results.json + report.md vào --out.

Định nghĩa (ghi rõ để không cãi nhau về số):
  budget_ms      = 1000 / --refresh (mặc định 75Hz -> 13,333ms, màn
                   PhiShadow ép 75Hz).
  dropped>20ms   = interval > 20ms (định nghĩa cổng M1).
  dropped>1.5x   = interval > 1,5 * budget (lỡ ít nhất 1 vsync ở 75Hz).
  missed_vsyncs  = sum(max(0, round(interval/budget) - 1)).
  percentile     = nearest-rank trên mẫu đã sắp xếp (cùng quy ước
                   shadow-core/src/perf.rs summarize_bytes).
  fps_present    = (số frame - 1) / (mốc cuối - mốc đầu) trong cửa sổ
                   press->release, KHÔNG chia cho thời lượng kéo (tránh
                   pha tĩnh đầu/cuối kéo tụt fps giả).

Verdict:
  PASS       đủ frame, p95/dropped/fps đạt cổng, mọi lần thả đều đổi
             tab bar (diff > ngưỡng) — "thả đúng".
  FAIL       có drag thật nhưng trượt ít nhất một cổng.
  NO-DRAG    frame trong lúc kéo quá ít hoặc tab bar không đổi sau thả:
             kéo chưa có hiệu ứng (vd v0.4.12 chưa có drag-reorder) —
             p95 lúc này vô nghĩa, KHÔNG được đọc là PASS.
  INSUFFICIENT  trace thiếu mốc frame thô / quá ít interval để phán.

GIỚI HẠN live (giống perf-m0): Xvfb không compositor/VSync/GPU thật,
x11grab 240fps lượng tử hoá mốc frame ~4,2ms, hash đổi chỉ chứng minh
pixel tab bar đổi. Số live là baseline tương đối + kiểm chứng harness;
cổng M1 phán quyết cuối đo lại trên PC thật (Wayland 75Hz).

Chạy:
  python3 scripts/qa-tab-drag-frames.py --selftest
  python3 scripts/qa-tab-drag-frames.py --reps 20 --tabs 8
  python3 scripts/qa-tab-drag-frames.py --analyze artifacts/qa-tab-drag/<ts>/trace.json

Exit code: 0 PASS/selftest xanh, 1 FAIL/NO-DRAG/selftest đỏ, 2 lỗi chạy.
"""
import argparse
import importlib.util
import json
import math
import random
import sys
import time
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Cổng M1 (docs/KE-HOACH-DAP-KIEN-TRUC-2026-12-22.md mục 6).
GATE_FPS_MIN = 70.0
GATE_P95_MS_MAX = 14.5
GATE_DROPPED_GT20_PCT_MAX = 2.0  # nghiêm ngặt: < 2%
# Dưới ngưỡng này coi như không có drag visual trong lúc kéo.
MIN_FRAMES_PER_DRAG = 8
# Tab bar đổi trên ngưỡng này (%) sau thả mới tính "thả đúng".
DROP_DIFF_PCT_MIN = 0.05


# ------------------------------------------------------------------ stats
def percentile(values, q):
    """Nearest-rank, cùng quy ước shadow-core perf.rs."""
    if not values:
        return None
    s = sorted(values)
    rank = max(1, math.ceil(q / 100.0 * len(s)))
    return s[min(rank, len(s)) - 1]


def _r(v, nd=2):
    return round(v, nd) if v is not None else None


def frame_stats(frame_times_s, refresh_hz=75.0):
    """Stats từ chuỗi mốc frame (giây, tăng dần) của MỘT cửa sổ kéo."""
    budget_ms = 1000.0 / refresh_hz
    intervals = [(b - a) * 1000.0
                 for a, b in zip(frame_times_s, frame_times_s[1:])]
    n = len(intervals)
    span_s = (frame_times_s[-1] - frame_times_s[0]) if len(frame_times_s) > 1 else 0.0

    def pct_over(threshold_ms):
        if not n:
            return None
        return round(100.0 * sum(1 for v in intervals if v > threshold_ms) / n, 2)

    buckets = {"le_1x": 0, "le_1_5x": 0, "le_2x": 0, "le_4x": 0, "gt_4x": 0}
    for v in intervals:
        if v <= budget_ms:
            buckets["le_1x"] += 1
        elif v <= 1.5 * budget_ms:
            buckets["le_1_5x"] += 1
        elif v <= 2 * budget_ms:
            buckets["le_2x"] += 1
        elif v <= 4 * budget_ms:
            buckets["le_4x"] += 1
        else:
            buckets["gt_4x"] += 1

    return {
        "present_frames": len(frame_times_s),
        "intervals": n,
        "budget_ms": round(budget_ms, 3),
        "fps_present": _r((len(frame_times_s) - 1) / span_s, 1) if span_s > 0 else None,
        "interval_ms_mean": _r(sum(intervals) / n) if n else None,
        "interval_ms_p50": _r(percentile(intervals, 50)),
        "interval_ms_p95": _r(percentile(intervals, 95)),
        "interval_ms_p99": _r(percentile(intervals, 99)),
        "interval_ms_max": _r(max(intervals)) if n else None,
        "dropped_gt20ms_count": sum(1 for v in intervals if v > 20.0),
        "dropped_gt20ms_pct": pct_over(20.0),
        "dropped_gt1_5x_count": sum(1 for v in intervals if v > 1.5 * budget_ms),
        "dropped_gt1_5x_pct": pct_over(1.5 * budget_ms),
        "dropped_gt2x_count": sum(1 for v in intervals if v > 2 * budget_ms),
        "dropped_gt2x_pct": pct_over(2 * budget_ms),
        "missed_vsyncs_est": sum(max(0, round(v / budget_ms) - 1) for v in intervals),
        "jank_buckets": buckets,
    }


def aggregate(drags, refresh_hz=75.0):
    """Gộp mọi interval của mọi lần kéo (không nối mốc giữa các lần)."""
    all_times = []
    offset = 0.0
    for d in drags:
        times = d.get("frame_times_s") or []
        if len(times) < 2:
            continue
        base = times[0]
        all_times.extend(offset + (t - base) for t in times)
        # Chèn khoảng đệm đúng 1 budget để interval nối hai lần kéo
        # không bị tính thành dropped giả.
        offset = all_times[-1] + 1000.0 / refresh_hz / 1000.0
    stats = frame_stats(all_times, refresh_hz)
    # fps gộp theo span có đệm sẽ thấp giả; tính lại từ tổng interval thật.
    intervals_ms = []
    for d in drags:
        times = d.get("frame_times_s") or []
        intervals_ms.extend((b - a) * 1000.0 for a, b in zip(times, times[1:]))
    if intervals_ms:
        stats["fps_present"] = _r(1000.0 / (sum(intervals_ms) / len(intervals_ms)), 1)
        stats["present_frames"] = sum(len(d.get("frame_times_s") or []) for d in drags)
    return stats


def verdict(drags, agg):
    """PASS / FAIL / NO-DRAG / INSUFFICIENT + lý do từng cổng."""
    reasons = []
    if not drags:
        return "INSUFFICIENT", ["trace không có lần kéo nào"]
    moved = [d["id"] for d in drags if (d.get("window_moved_px") or 0) > 2]
    if moved:
        return "NO-DRAG", [f"{len(moved)}/{len(drags)} lần kéo làm CỬA SỔ "
                           f"dời vị trí (lần {moved}): kéo tab đang là kéo "
                           "headerbar/cửa sổ, chưa có drag-reorder — diff "
                           "tab bar lúc này là do cửa sổ dời, không tính "
                           "thả đúng, p95/dropped không có nghĩa"]
    thin = [d["id"] for d in drags
            if len(d.get("frame_times_s") or []) < MIN_FRAMES_PER_DRAG]
    if thin:
        return "NO-DRAG", [f"{len(thin)}/{len(drags)} lần kéo có "
                           f"<{MIN_FRAMES_PER_DRAG} frame lúc kéo (lần {thin}): "
                           "drag visual chưa chạy hoặc tab không dời — "
                           "p95/dropped không có nghĩa, không tính PASS"]
    if agg["intervals"] < 20:
        return "INSUFFICIENT", [f"chỉ {agg['intervals']} interval (<20), "
                                 "không đủ mẫu phán p95/dropped"]
    drops = [d.get("drop_diff_pct") for d in drags]
    if all(v is not None for v in drops):
        ok_drops = sum(1 for v in drops if v > DROP_DIFF_PCT_MIN)
        reasons.append(f"thả đúng {ok_drops}/{len(drags)} "
                       f"(tab bar diff > {DROP_DIFF_PCT_MIN}%)")
        if ok_drops < len(drags):
            return "NO-DRAG", reasons + ["có lần thả mà tab bar không đổi: "
                                         "chưa chứng minh được reorder"]
    else:
        reasons.append("không có diff tab bar (trace ngoài) — bỏ cổng thả đúng")
    checks = [
        ("fps_present >= 70", agg["fps_present"] is not None
         and agg["fps_present"] >= GATE_FPS_MIN, agg["fps_present"]),
        ("p95 <= 14,5ms", agg["interval_ms_p95"] is not None
         and agg["interval_ms_p95"] <= GATE_P95_MS_MAX, agg["interval_ms_p95"]),
        ("dropped>20ms < 2%", agg["dropped_gt20ms_pct"] is not None
         and agg["dropped_gt20ms_pct"] < GATE_DROPPED_GT20_PCT_MAX,
         agg["dropped_gt20ms_pct"]),
    ]
    failed = [name for name, ok, _ in checks if not ok]
    reasons += [f"{name}: {val} -> {'đạt' if ok else 'TRƯỢT'}"
                for name, ok, val in checks]
    return ("FAIL" if failed else "PASS"), reasons


def analyze_trace(trace, refresh_hz=75.0):
    drags = trace.get("drags") or []
    per_drag = []
    for d in drags:
        times = d.get("frame_times_s") or []
        per_drag.append({
            "id": d.get("id"), "direction": d.get("direction"),
            "drop_diff_pct": d.get("drop_diff_pct"),
            "window_moved_px": d.get("window_moved_px"),
            **frame_stats(times, refresh_hz),
        })
    agg = aggregate(drags, refresh_hz)
    v, reasons = verdict(drags, agg)
    return {"verdict": v, "reasons": reasons, "aggregate": agg,
            "per_drag": per_drag,
            "gates": {"fps_min": GATE_FPS_MIN, "p95_ms_max": GATE_P95_MS_MAX,
                      "dropped_gt20ms_pct_max_exclusive": GATE_DROPPED_GT20_PCT_MAX,
                      "refresh_hz": refresh_hz}}


# ------------------------------------------------------------- self-test
def synthetic_trace(kind, reps=20, duration_s=0.8, refresh_hz=75.0, seed=11):
    """Trace xác định để kiểm chứng toán harness (không phải số đo thật)."""
    rng = random.Random(seed)
    budget = 1.0 / refresh_hz
    drags = []
    for i in range(reps):
        times, t = [], 0.0
        while t <= duration_s:
            times.append(round(t, 6))
            step = budget
            if kind == "jitter":
                step = budget * rng.uniform(0.85, 1.15)
            elif kind == "dropped" and len(times) % 20 == 0:
                step = budget * 3  # cứ 20 frame rớt 2 vsync, interval 40ms
            t += step
        if kind == "static":
            times = [0.0, duration_s]  # chỉ frame press + release
        drags.append({"id": i + 1,
                      "direction": "right" if i % 2 == 0 else "left",
                      "frame_times_s": times,
                      "drop_diff_pct": 0.0 if kind == "static" else 1.0})
    return {"meta": {"kind": f"synthetic-{kind}", "refresh_hz": refresh_hz},
            "drags": drags}


def selftest():
    cases = []

    def check(name, cond, detail):
        cases.append((name, bool(cond), detail))

    perfect = analyze_trace(synthetic_trace("perfect"))
    a = perfect["aggregate"]
    check("perfect75 verdict PASS", perfect["verdict"] == "PASS", perfect["verdict"])
    check("perfect75 p95 = budget 13,33ms",
          abs(a["interval_ms_p95"] - 13.33) < 0.02, a["interval_ms_p95"])
    check("perfect75 dropped>20ms = 0%", a["dropped_gt20ms_pct"] == 0.0,
          a["dropped_gt20ms_pct"])
    check("perfect75 missed_vsyncs = 0", a["missed_vsyncs_est"] == 0,
          a["missed_vsyncs_est"])
    check("perfect75 fps = 75", abs(a["fps_present"] - 75.0) < 0.2, a["fps_present"])

    jitter = analyze_trace(synthetic_trace("jitter"))
    a = jitter["aggregate"]
    check("jitter p95 trong [budget, 1,15x budget]",
          13.33 <= a["interval_ms_p95"] <= 15.34, a["interval_ms_p95"])
    check("jitter dropped>20ms = 0%", a["dropped_gt20ms_pct"] == 0.0,
          a["dropped_gt20ms_pct"])

    dropped = analyze_trace(synthetic_trace("dropped"))
    a = dropped["aggregate"]
    # Mỗi lần kéo 0,8s/75Hz ~57 interval, rớt 2 lần (frame 20/40) ->
    # dropped>20ms ~3,5%, phải FAIL cổng <2%.
    check("dropped verdict FAIL", dropped["verdict"] == "FAIL", dropped["verdict"])
    check("dropped>20ms quanh 3,5% (2/57 mỗi lần)",
          3.5 < a["dropped_gt20ms_pct"] < 6.5, a["dropped_gt20ms_pct"])
    check("dropped max = 40ms", abs(a["interval_ms_max"] - 40.0) < 0.02,
          a["interval_ms_max"])
    check("dropped missed_vsyncs = 2/lần rớt",
          a["missed_vsyncs_est"] == 2 * a["dropped_gt20ms_count"],
          a["missed_vsyncs_est"])
    check("dropped p95 vẫn = budget (rớt ít không kéo p95)",
          abs(a["interval_ms_p95"] - 13.33) < 0.02, a["interval_ms_p95"])

    static = analyze_trace(synthetic_trace("static"))
    check("static verdict NO-DRAG (không PASS giả)",
          static["verdict"] in ("NO-DRAG", "INSUFFICIENT"), static["verdict"])

    moved = synthetic_trace("perfect")
    for d in moved["drags"]:
        d["window_moved_px"] = 360
    check("frame hoàn hảo nhưng cửa sổ dời -> NO-DRAG",
          analyze_trace(moved)["verdict"] == "NO-DRAG",
          analyze_trace(moved)["verdict"])

    # Percentile nearest-rank: mẫu 1..100 -> p50=50, p95=95, p99=99.
    sample = list(range(1, 101))
    check("percentile nearest-rank 1..100",
          (percentile(sample, 50), percentile(sample, 95),
           percentile(sample, 99)) == (50, 95, 99),
          (percentile(sample, 50), percentile(sample, 95),
           percentile(sample, 99)))

    ok = all(c for _, c, _ in cases)
    for name, cond, detail in cases:
        print(f"{'PASS' if cond else 'FAIL'}  {name}  [{detail}]")
    print(f"selftest: {sum(c for _, c, _ in cases)}/{len(cases)} xanh")
    return 0 if ok else 1


# ------------------------------------------------------------------ live
def load_perf_m0():
    """Tái dùng X11Driver/FrameCapture/launch của perf-m0 (cùng thư mục).

    Không nhân bản 300 dòng driver; nếu perf-m0 vắng mặt thì live báo lỗi
    rõ, còn --selftest/--analyze vẫn chạy độc lập.
    """
    path = ROOT / "scripts/perf-m0.py"
    if not path.is_file():
        raise RuntimeError(f"thiếu {path} (driver X11/capture dùng chung)")
    spec = importlib.util.spec_from_file_location("perf_m0", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def live(args):
    perf = load_perf_m0()
    perf.apply_sysroot_env()
    out = Path(args.out) if args.out else (
        ROOT / "artifacts/qa-tab-drag" / datetime.now().strftime("%Y%m%d-%H%M%S"))
    out.mkdir(parents=True, exist_ok=True)
    binary = Path(args.binary)
    if not binary.is_file():
        print(f"lỗi: không thấy binary {binary}", file=sys.stderr)
        return 2

    fixture, base = perf.start_fixture()
    xvfb, display = perf.start_xvfb(args.width, args.height)
    app = cap = None
    trace = {"meta": {"kind": "live-xvfb", "refresh_hz": args.refresh,
                      "tabs": args.tabs, "reps": args.reps,
                      "drag_duration_s": args.drag_seconds,
                      "tab_y": args.tab_y, "tab_x0": args.tab_x0,
                      "tab_w": args.tab_w, "binary": str(binary),
                      "note": "Xvfb/x11grab 240fps: baseline tương đối, "
                              "cổng M1 cuối đo trên PC thật Wayland 75Hz"},
             "drags": []}
    try:
        if display is None:
            print("lỗi: Xvfb không cấp display", file=sys.stderr)
            return 2
        driver = perf.X11Driver(display)
        # App có thể chết ngay khi spawn WebKit helper (sysroot) — retry
        # 1 lần profile mới, vẫn chết thì lỗi chạy (exit 2), tuyệt đối
        # không kéo trên màn đen rồi phán NO-DRAG.
        for attempt in (1, 2):
            app = perf.launch_app(binary, display, out / f"profile-{attempt}",
                                  "webkit", base + "/light",
                                  out / f"app-{attempt}.log")
            mapped = perf.wait_window(driver, 20)
            time.sleep(2.5)
            if mapped and app.poll() is None and driver.geometry():
                break
            print(f"launch lần {attempt} hỏng (mapped={bool(mapped)}, "
                  f"alive={app.poll() is None}, geo={driver.geometry()}); "
                  f"xem {out}/app-{attempt}.log", file=sys.stderr)
            perf.stop_proc(app)
            app = None
        else:
            print("lỗi: app không lên được sau 2 lần launch", file=sys.stderr)
            return 2
        for _ in range(args.tabs - 1):
            driver.chord("Control_L", "t")
            time.sleep(0.45)
        time.sleep(0.8)
        driver.chord("Control_L", "1")
        time.sleep(1.5)  # title/spinner tab đầu ổn định, tránh diff giả

        # Crop hẹp quanh dải tab: ít byte/frame -> pipe ffmpeg ít backlog,
        # mốc frame ít lệch thời gian thật hơn crop full-width.
        geo = driver.geometry()
        if not geo:
            print("lỗi: không đọc được geometry cửa sổ, toạ độ kéo "
                  "không tin được", file=sys.stderr)
            return 2
        win_x, win_y = geo[0], geo[1]
        trace["meta"]["window_geometry"] = list(geo[:4])
        crop_w = min(args.width - win_x,
                     args.tab_x0 + args.tab_w * (args.drag_tabs + 2))
        tab_crop = (win_x, win_y, crop_w, 56)
        cap = perf.FrameCapture(display, args.width, args.height, crop=tab_crop)
        cap.start()
        time.sleep(0.3)

        x_left = win_x + args.tab_x0 + args.tab_w // 2
        x_right = x_left + args.tab_w * args.drag_tabs
        for i in range(args.reps):
            rightward = i % 2 == 0
            x0, x1 = (x_left, x_right) if rightward else (x_right, x_left)
            geo_before = driver.geometry()
            before = out / f"drag-{i + 1:02d}-before.png"
            after = out / f"drag-{i + 1:02d}-after.png"
            perf.grab_png(display, args.width, args.height, before, crop=tab_crop)
            t_press, t_release = driver.drag(
                x0, win_y + args.tab_y, x1, win_y + args.tab_y,
                duration_s=args.drag_seconds, steps=args.steps)
            time.sleep(0.5)  # settle sau thả (animation/reorder chốt)
            perf.grab_png(display, args.width, args.height, after, crop=tab_crop)
            geo_after = driver.geometry()
            moved_px = (max(abs(geo_after[0] - geo_before[0]),
                            abs(geo_after[1] - geo_before[1]))
                        if geo_before and geo_after else None)
            frames = [round(t - t_press, 6) for t in cap.changes
                      if t_press <= t <= t_release]
            settle = [round(t - t_press, 6) for t in cap.changes
                      if t_release < t <= t_release + 0.5]
            trace["drags"].append({
                "id": i + 1, "direction": "right" if rightward else "left",
                "from_x": x0, "to_x": x1, "y": win_y + args.tab_y,
                "press_to_release_s": round(t_release - t_press, 3),
                "frame_times_s": frames,
                "settle_frame_times_s": settle,
                "window_before": list(geo_before[:4]) if geo_before else None,
                "window_after": list(geo_after[:4]) if geo_after else None,
                "window_moved_px": moved_px,
                "drop_diff_pct": perf.png_diff_pct(before, after),
            })
            print(f"kéo {i + 1}/{args.reps} {trace['drags'][-1]['direction']}: "
                  f"{len(frames)} frame lúc kéo, "
                  f"diff sau thả {trace['drags'][-1]['drop_diff_pct']}%, "
                  f"cửa sổ dời {moved_px}px")
        trace["meta"]["capture_fps"] = cap.capture_fps()
        driver.close()
    finally:
        if cap:
            cap.stop()
        perf.stop_proc(app)
        perf.stop_proc(xvfb)
        perf.stop_proc(fixture)

    result = analyze_trace(trace, args.refresh)
    (out / "trace.json").write_text(json.dumps(trace, indent=1), encoding="utf-8")
    (out / "results.json").write_text(
        json.dumps({"meta": trace["meta"], **result}, indent=1), encoding="utf-8")
    (out / "report.md").write_text(render_report(trace["meta"], result),
                                   encoding="utf-8")
    print(f"\nverdict: {result['verdict']}")
    for r in result["reasons"]:
        print(f"  - {r}")
    print(f"output: {out}/ (trace.json, results.json, report.md, drag-*.png)")
    return 0 if result["verdict"] == "PASS" else 1


def render_report(meta, result):
    a = result["aggregate"]
    lines = [
        "# QA tab drag frames — p95/dropped",
        "",
        f"- Verdict: **{result['verdict']}**",
        f"- Meta: `{json.dumps(meta, ensure_ascii=False)}`",
        "",
        "## Cổng M1",
        "",
        *[f"- {r}" for r in result["reasons"]],
        "",
        "## Gộp mọi lần kéo",
        "",
        f"- frame present: {a['present_frames']}, interval: {a['intervals']}, "
        f"budget {a['budget_ms']}ms",
        f"- fps present: {a['fps_present']}, interval p50/p95/p99/max: "
        f"{a['interval_ms_p50']}/{a['interval_ms_p95']}/"
        f"{a['interval_ms_p99']}/{a['interval_ms_max']} ms",
        f"- dropped >20ms: {a['dropped_gt20ms_count']} ({a['dropped_gt20ms_pct']}%), "
        f">1,5x budget: {a['dropped_gt1_5x_count']} ({a['dropped_gt1_5x_pct']}%), "
        f">2x: {a['dropped_gt2x_count']} ({a['dropped_gt2x_pct']}%)",
        f"- missed vsync ước tính: {a['missed_vsyncs_est']}, "
        f"jank buckets: {a['jank_buckets']}",
        "",
        "## Từng lần kéo",
        "",
        "| # | chiều | frame | fps | p95 ms | dropped>20ms | diff thả % |",
        "|---|---|---|---|---|---|---|",
    ]
    for d in result["per_drag"]:
        lines.append(
            f"| {d['id']} | {d['direction']} | {d['present_frames']} | "
            f"{d['fps_present']} | {d['interval_ms_p95']} | "
            f"{d['dropped_gt20ms_count']} ({d['dropped_gt20ms_pct']}%) | "
            f"{d['drop_diff_pct']} |")
    lines += ["",
              "Giới hạn: Xvfb không VSync/GPU thật, x11grab 240fps lượng tử "
              "~4,2ms; cổng M1 cuối đo lại trên PC thật Wayland 75Hz. "
              "Xem docs/QA-TAB-DRAG-FRAMES.md."]
    return "\n".join(lines) + "\n"


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--selftest", action="store_true",
                   help="kiểm chứng toán harness bằng trace tổng hợp")
    p.add_argument("--analyze", metavar="TRACE",
                   help="tính lại stats/verdict từ trace.json")
    p.add_argument("--refresh", type=float, default=75.0,
                   help="Hz màn đích cho budget/dropped (mặc định 75)")
    p.add_argument("--reps", type=int, default=20, help="số lần kéo live")
    p.add_argument("--tabs", type=int, default=8, help="số tab mở live")
    p.add_argument("--drag-seconds", type=float, default=0.8)
    p.add_argument("--drag-tabs", type=int, default=2,
                   help="kéo xa bao nhiêu bề rộng tab")
    p.add_argument("--steps", type=int, default=48, help="bước motion mỗi kéo")
    p.add_argument("--width", type=int, default=1280)
    p.add_argument("--height", type=int, default=800)
    p.add_argument("--tab-y", type=int, default=24)
    p.add_argument("--tab-x0", type=int, default=8)
    p.add_argument("--tab-w", type=int, default=180)
    p.add_argument("--binary",
                   default=str(ROOT / "target/release/shadowbrowser"))
    p.add_argument("--out", default=None,
                   help="thư mục output live (mặc định artifacts/qa-tab-drag/<ts>)")
    args = p.parse_args()

    if args.selftest:
        return selftest()
    if args.analyze:
        try:
            trace = json.loads(Path(args.analyze).read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as e:
            print(f"lỗi đọc trace: {e}", file=sys.stderr)
            return 2
        if not trace.get("drags"):
            print("INSUFFICIENT: trace không có drags[].frame_times_s thô — "
                  "số gộp sẵn không tính lại được p95/dropped", file=sys.stderr)
            return 1
        result = analyze_trace(trace, args.refresh)
        print(json.dumps(result, indent=1, ensure_ascii=False))
        return 0 if result["verdict"] == "PASS" else 1
    return live(args)


if __name__ == "__main__":
    sys.exit(main())
