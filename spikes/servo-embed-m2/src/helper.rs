//! Helper-subprocess IPC framing + clean-shutdown state machine.
//!
//! Why a helper at all: `WebView` is `Rc<RefCell<..>>` (not `Send`),
//! Servo global `Opts` initialise once per process, and an in-process
//! Servo crash takes the whole shell down. The GTK4 reference widget
//! (nacho/servo-gtk) also runs Servo in a subprocess re-executing the
//! app binary. ShadowBrowser already has this shape for CEF
//! (`crates/shadowbrowser/src/engines/cef.rs`): newline JSON commands
//! in, length-prefixed binary frames out, `shutdown` command with a
//! grace period before SIGKILL of the process group.
//!
//! The one hard difference from CEF: Servo writes cookies / HSTS /
//! HTTP auth only on clean shutdown (no early-save API; confirmed by
//! Skiff embedder notes for 0.9). So the grace period is not just
//! politeness — SIGKILL inside it loses the session's cookies. The
//! current WebDriver path deletes the session then SIGKILLs
//! immediately (`engines/servo.rs::shutdown`), which is a concrete
//! cause of "Servo cookies don't persist" today.

/// Maximum accepted IPC payload. A 1920x1080 RGBA frame is
/// 8,294,400 bytes; 64 MiB matches the CEF helper's cap and leaves
/// room for a 4K frame without accepting unbounded allocations from
/// a crashed/garbage helper.
pub const MAX_PAYLOAD: usize = 64 * 1024 * 1024;

/// Frame kinds on the helper -> shell channel. The dma-buf variant
/// carries no pixels: the fd itself travels out-of-band via
/// `SCM_RIGHTS` on a Unix socket, and this header only describes it.
/// (Prototype note: fd passing is not implemented here; the header
/// layout is what M2 must freeze before the dma-buf follow-up.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// JSON event (title, url, load state, ime control, ...).
    EventJson = 1,
    /// Raw RGBA8 pixels follow the header (readback path).
    FrameRgba = 2,
    /// dma-buf descriptor; pixel fd sent via SCM_RIGHTS.
    FrameDmaBuf = 3,
}

impl FrameKind {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::EventJson),
            2 => Some(Self::FrameRgba),
            3 => Some(Self::FrameDmaBuf),
            _ => None,
        }
    }
}

/// Encode one packet: `[u32 LE payload_len][u8 kind][u64 LE tab][payload]`.
/// `payload_len` counts kind+tab+payload, mirroring the CEF helper's
/// length-prefixed framing so one reader loop serves both helpers.
pub fn encode_packet(kind: FrameKind, tab: u64, payload: &[u8]) -> Option<Vec<u8>> {
    let body_len = 1 + 8 + payload.len();
    if body_len > MAX_PAYLOAD {
        return None;
    }
    let mut out = Vec::with_capacity(4 + body_len);
    out.extend_from_slice(&(body_len as u32).to_le_bytes());
    out.push(kind as u8);
    out.extend_from_slice(&tab.to_le_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub kind: FrameKind,
    pub tab: u64,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// Need more bytes; not an error condition for the reader loop.
    Incomplete,
    /// Length prefix is zero or above the cap: helper is garbage.
    BadLength(usize),
    /// Unknown kind byte.
    BadKind(u8),
}

/// Decode one packet from the front of `buf`, returning the packet
/// and bytes consumed. Pure function so the reader loop is testable
/// without a process.
pub fn decode_packet(buf: &[u8]) -> Result<(Packet, usize), DecodeError> {
    if buf.len() < 4 {
        return Err(DecodeError::Incomplete);
    }
    let body_len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if body_len == 0 || body_len > MAX_PAYLOAD {
        return Err(DecodeError::BadLength(body_len));
    }
    if buf.len() < 4 + body_len {
        return Err(DecodeError::Incomplete);
    }
    if body_len < 9 {
        return Err(DecodeError::BadLength(body_len));
    }
    let kind = FrameKind::from_byte(buf[4]).ok_or(DecodeError::BadKind(buf[4]))?;
    let tab = u64::from_le_bytes(buf[5..13].try_into().unwrap());
    let payload = buf[13..4 + body_len].to_vec();
    Ok((Packet { kind, tab, payload }, 4 + body_len))
}

/// Clean-shutdown handshake. The shell must not SIGKILL before the
/// helper confirms Servo shut down cleanly (cookie flush), unless
/// the grace deadline passes — a hung helper must not hang the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownState {
    Running,
    /// `shutdown` command sent; waiting for `shutdown_complete`.
    WaitingClean { deadline_ms: u64 },
    /// Helper confirmed clean exit (or exited on its own).
    CleanExit,
    /// Deadline passed: SIGKILL the process group, accept cookie loss.
    ForceKill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownEvent {
    RequestShutdown { now_ms: u64, grace_ms: u64 },
    HelperConfirmedClean,
    HelperExited,
    Tick { now_ms: u64 },
}

impl ShutdownState {
    pub fn on_event(self, event: ShutdownEvent) -> ShutdownState {
        match (self, event) {
            (ShutdownState::Running, ShutdownEvent::RequestShutdown { now_ms, grace_ms }) => {
                ShutdownState::WaitingClean {
                    deadline_ms: now_ms + grace_ms,
                }
            }
            (ShutdownState::WaitingClean { .. }, ShutdownEvent::HelperConfirmedClean) => {
                ShutdownState::CleanExit
            }
            (_, ShutdownEvent::HelperExited) => ShutdownState::CleanExit,
            (ShutdownState::WaitingClean { deadline_ms }, ShutdownEvent::Tick { now_ms }) => {
                if now_ms >= deadline_ms {
                    ShutdownState::ForceKill
                } else {
                    self
                }
            }
            (state, _) => state,
        }
    }
}

/// Recommended grace for Servo clean shutdown. Longer than CEF's
/// 1500 ms because cookie/HSTS flush happens inside it; still short
/// enough that closing the browser never feels hung. Must be
/// measured in M2 (time from `shutdown` to process exit with a
/// cookie-heavy profile) and adjusted from data, not taste.
pub const SERVO_SHUTDOWN_GRACE_MS: u64 = 3000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_round_trip() {
        let bytes = encode_packet(FrameKind::FrameRgba, 42, &[255, 0, 0, 255]).unwrap();
        let (packet, consumed) = decode_packet(&bytes).unwrap();
        assert_eq!(consumed, bytes.len());
        assert_eq!(packet.kind, FrameKind::FrameRgba);
        assert_eq!(packet.tab, 42);
        assert_eq!(packet.payload, vec![255, 0, 0, 255]);
    }

    #[test]
    fn incomplete_and_garbage_are_distinguished() {
        assert_eq!(decode_packet(&[1, 2]), Err(DecodeError::Incomplete));
        let mut bytes = encode_packet(FrameKind::EventJson, 1, b"{}").unwrap();
        bytes.truncate(bytes.len() - 1);
        assert_eq!(decode_packet(&bytes), Err(DecodeError::Incomplete));
        // Zero length and over-cap length are protocol errors, and the
        // reader must stop rather than resynchronise on garbage.
        assert_eq!(
            decode_packet(&[0, 0, 0, 0]),
            Err(DecodeError::BadLength(0))
        );
        let huge = ((MAX_PAYLOAD + 1) as u32).to_le_bytes();
        assert_eq!(
            decode_packet(&huge),
            Err(DecodeError::BadLength(MAX_PAYLOAD + 1))
        );
    }

    #[test]
    fn oversize_payload_refused_at_encode() {
        let payload = vec![0u8; MAX_PAYLOAD];
        assert!(encode_packet(FrameKind::FrameRgba, 1, &payload).is_none());
    }

    #[test]
    fn shutdown_waits_for_clean_then_forces_after_grace() {
        let s = ShutdownState::Running.on_event(ShutdownEvent::RequestShutdown {
            now_ms: 1000,
            grace_ms: SERVO_SHUTDOWN_GRACE_MS,
        });
        assert_eq!(
            s,
            ShutdownState::WaitingClean { deadline_ms: 4000 }
        );
        // Tick before deadline: still waiting (cookies flushing).
        assert_eq!(s.on_event(ShutdownEvent::Tick { now_ms: 3999 }), s);
        // Clean confirmation inside grace: clean exit, no kill.
        assert_eq!(
            s.on_event(ShutdownEvent::HelperConfirmedClean),
            ShutdownState::CleanExit
        );
        // Deadline passes with no confirmation: force kill.
        assert_eq!(
            s.on_event(ShutdownEvent::Tick { now_ms: 4000 }),
            ShutdownState::ForceKill
        );
    }
}
