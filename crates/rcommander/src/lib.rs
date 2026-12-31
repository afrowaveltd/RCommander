//! RCommander — a cross-platform (Linux / Windows / Android) dual-pane file
//! manager.
//!
//! The crate is split into a headless, fully tested **model** (navigation, file
//! operations, dialogs, command dispatch) and a thin **egui** view that renders
//! the model. This keeps every behaviour testable without a window system.

pub mod agent_host;
pub mod archive_bridge;
pub mod build_info;
pub mod capability_cli;
pub mod consultation_cli;
pub mod consultation_round_cli;
pub mod consultation_series_cli;
pub mod continuation_cli;
pub mod diagnostics_cli;
pub mod external_cli;
pub mod external_mcp;
pub mod git_bridge;
pub mod household_cli;
pub mod household_runtime;
pub mod i18n;
pub mod icons;
pub mod keys;
pub mod mailbox_cli;
pub mod memory_cli;
pub mod model;
pub mod ops_runner;
pub mod orders_cli;
pub mod paths;
mod research_host;
pub mod residence_cli;
pub mod settings_writer;
pub mod system_open;
pub mod theme;
pub mod toolkit_cli;
pub mod ui;

pub use model::{Model, Panel, Side};

/// Version reported in the About dialog and to MCP clients.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
