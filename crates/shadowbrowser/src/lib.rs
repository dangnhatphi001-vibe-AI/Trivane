//! Trivane library surface used by the binary and integration tests.
//!
//! Engine adapters and environment checks stay independent from GTK so tests
//! and the verification CLI can drive engines without starting the UI.

pub mod doctor;
pub mod downloads_manager;
pub mod engines;
pub mod perf_sampler;
pub mod png_util;
pub mod ui;
