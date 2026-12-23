//! Frame-cost arithmetic + measurement percentiles for the M2 gate.
//!
//! Baseline being replaced (measured on the target PC, i3-4350 /
//! R7 430, `docs/SERVO-LAG-2026-12-22.md`): servoshell headless
//! screenshot PNG 49-138 ms at 1280x800, poll pacing on top, so the
//! perceived ceiling is ~5-9 fps. The embed spike must prove the
//! readback path beats that by a wide margin before any integration.

/// Bytes of one RGBA8 frame.
pub fn frame_bytes(width: u32, height: u32) -> u64 {
    width as u64 * height as u64 * 4
}

/// CPU memory traffic of the readback path, bytes/second at `fps`.
///
/// Passes over the framebuffer, readback design:
/// 1. GPU -> RAM (`OffscreenRenderingContext::read_to_image`)
/// 2. RAM -> Pixbuf/cairo surface (avoidable only with careful
///    lifetime management; counted here because GTK3 `DrawingArea`
///    + cairo will touch the pixels again on composite)
/// 3. RAM -> GPU upload on composite (cairo/GL)
///
/// The dma-buf design has zero CPU passes; its cost is one
/// GPU->GPU blit + fence, which is why it is the follow-up, not M2.
pub fn readback_bytes_per_second(width: u32, height: u32, fps: f64, cpu_passes: u32) -> f64 {
    frame_bytes(width, height) as f64 * fps * cpu_passes as f64
}

/// Frame budget in ms for a panel refresh rate. Target panel: 75 Hz.
pub fn frame_budget_ms(refresh_hz: f64) -> f64 {
    1000.0 / refresh_hz
}

/// Nearest-rank percentile of an unsorted sample set (ms values).
/// Returns `None` for an empty set. Used for p50/p95/p99 frame times
/// and input->frame latency in the M2 measurement harness.
pub fn percentile(samples: &[f64], pct: f64) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let rank = ((pct / 100.0) * sorted.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    Some(sorted[idx])
}

/// The M2 pass/fail thresholds, as data, so the measurement harness
/// and the report cannot drift apart. Source: `docs/KE-HOACH-DAP-
/// KIEN-TRUC-2026-12-22.md` section 6 (M2 row) + research-servo-
/// embedding.md section 9.
#[derive(Debug, Clone, Copy)]
pub struct M2Gate {
    /// Sustained rAF fps on the local fixture at 1920x1080.
    pub min_fps_1080p: f64,
    /// p95 frame time ceiling, ms.
    pub max_frame_p95_ms: f64,
    /// p95 input-event -> displayed-frame latency ceiling, ms.
    pub max_input_latency_p95_ms: f64,
    /// CPU ceiling during animation, percent of one core.
    pub max_cpu_percent_one_core: f64,
    /// RSS ceiling for one Servo tab, MiB.
    pub max_rss_mib_one_tab: f64,
}

pub const M2_GATE: M2Gate = M2Gate {
    min_fps_1080p: 30.0,
    max_frame_p95_ms: 33.0,
    max_input_latency_p95_ms: 50.0,
    max_cpu_percent_one_core: 150.0,
    max_rss_mib_one_tab: 600.0,
};

/// One measurement run's headline numbers.
#[derive(Debug, Clone, Copy)]
pub struct M2Measurement {
    pub fps_1080p: f64,
    pub frame_p95_ms: f64,
    pub input_latency_p95_ms: f64,
    pub cpu_percent_one_core: f64,
    pub rss_mib_one_tab: f64,
    pub telex_ok: bool,
    pub cookie_survives_clean_restart: bool,
}

impl M2Measurement {
    /// All conditions are hard gates; there is no partial pass that
    /// authorises integration. A failed gate routes to the fallback
    /// ladder in README.md section 9, not to "integrate anyway".
    pub fn passes(&self, gate: &M2Gate) -> bool {
        self.fps_1080p >= gate.min_fps_1080p
            && self.frame_p95_ms <= gate.max_frame_p95_ms
            && self.input_latency_p95_ms <= gate.max_input_latency_p95_ms
            && self.cpu_percent_one_core <= gate.max_cpu_percent_one_core
            && self.rss_mib_one_tab <= gate.max_rss_mib_one_tab
            && self.telex_ok
            && self.cookie_survives_clean_restart
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_sizes_match_research_numbers() {
        assert_eq!(frame_bytes(1920, 1080), 8_294_400); // ~8.3 MB
        assert_eq!(frame_bytes(1280, 800), 4_096_000); // ~4.1 MB
    }

    #[test]
    fn readback_traffic_at_gate_fps() {
        // 1080p, 30 fps, 3 CPU passes = ~746 MB/s of memory traffic.
        // That is the number the i3-4350 has to sustain; at 60 fps it
        // doubles to ~1.5 GB/s, which is why 30 fps is the gate and
        // 60 is only a target.
        let bps = readback_bytes_per_second(1920, 1080, 30.0, 3);
        assert!((bps - 746_496_000.0).abs() < 1.0);
        let bps60 = readback_bytes_per_second(1920, 1080, 60.0, 3);
        assert!(bps60 > 1.49e9 && bps60 < 1.50e9);
    }

    #[test]
    fn panel_budget_75hz() {
        assert!((frame_budget_ms(75.0) - 13.333).abs() < 0.01);
    }

    #[test]
    fn percentiles_nearest_rank() {
        let samples: Vec<f64> = (1..=100).map(|n| n as f64).collect();
        assert_eq!(percentile(&samples, 50.0), Some(50.0));
        assert_eq!(percentile(&samples, 95.0), Some(95.0));
        assert_eq!(percentile(&samples, 99.0), Some(99.0));
        assert_eq!(percentile(&[], 95.0), None);
        assert_eq!(percentile(&[7.0], 95.0), Some(7.0));
    }

    #[test]
    fn gate_is_all_or_nothing() {
        let good = M2Measurement {
            fps_1080p: 45.0,
            frame_p95_ms: 22.0,
            input_latency_p95_ms: 40.0,
            cpu_percent_one_core: 120.0,
            rss_mib_one_tab: 500.0,
            telex_ok: true,
            cookie_survives_clean_restart: true,
        };
        assert!(good.passes(&M2_GATE));
        // Fast but Telex broken = fail. This is deliberate.
        let mut bad = good;
        bad.telex_ok = false;
        assert!(!bad.passes(&M2_GATE));
        let mut bad = good;
        bad.fps_1080p = 29.9;
        assert!(!bad.passes(&M2_GATE));
    }
}
