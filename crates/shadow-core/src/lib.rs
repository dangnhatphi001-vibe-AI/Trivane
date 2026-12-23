//! Trivane core domain: pure logic with no GTK or engine dependencies.
//!
//! The crate deliberately keeps routing, health tracking, tab sleep, storage
//! and Chrome import separate from the UI and engine adapters so each rule is
//! unit-testable without spawning a browser engine.

pub mod chrome_import;
pub mod crypto;
pub mod download;
pub mod engine;
pub mod health;
pub mod home_shortcuts;
pub mod library;
pub mod omnibox;
pub mod palette;
pub mod paths;
pub mod perf;
pub mod scroll;
pub mod settings;
pub mod shortcuts;
pub mod storage;
pub mod tab;
pub mod url;
pub mod workspace;

pub use engine::{
    is_sensitive_auth_url, EngineKind, EnginePreference, PageClass, RoutePlan, RouteRequest, Router,
};
pub use health::{FailureKind, HostHealth};
pub use palette::{
    fold_for_search, format_ram, rank_palette, total_ram_bytes, EngineBadge, PaletteAction,
    PaletteBookmark, PaletteHistory, PaletteInput, PaletteItem, PaletteItemKind, PaletteOptions,
    PaletteTab, SplitLayout,
};
pub use paths::{EnginePaths, ShadowPaths};
pub use storage::Storage;
pub use tab::{SleepPolicy, TabId, TabManager, TabState, TabStatus};
