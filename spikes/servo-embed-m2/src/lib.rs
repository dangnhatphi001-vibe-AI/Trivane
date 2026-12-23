//! Dependency-free logic prototype for the ShadowBrowser Servo-embed M2 gate.
//!
//! This crate intentionally does **not** link `servo`. It prototypes and
//! unit-tests the three pieces of embedder logic that can be decided
//! before paying for a heavy Servo build:
//!
//! 1. [`ime`] — GTK3 `IMMulticontext` (Fcitx5 / vietnamesekey Telex)
//!    signals mapped onto Servo 0.9.0 `ImeEvent::{Update, Commit,
//!    DeleteSurrounding, Dismissed}`.
//! 2. [`frame`] — frame-cost arithmetic for readback vs dma-buf at
//!    1280x800 / 1920x1080 on a 75 Hz panel, plus percentile maths for
//!    the M2 measurements.
//! 3. [`helper`] — length-prefixed IPC framing + clean-shutdown state
//!    machine for the helper-subprocess design (mirrors the existing
//!    CEF helper protocol shape in `crates/shadowbrowser/src/engines/cef.rs`).
//!
//! The design report, evidence table and M2 gate conditions live in
//! `README.md` next to this crate.

pub mod frame;
pub mod helper;
pub mod ime;
