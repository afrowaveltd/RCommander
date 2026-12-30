//! `rc-core` — platform-independent model and engine for RCommander.
//!
//! This crate contains everything that is not UI and not platform-specific:
//! directory listing model, sorting, masks/wildcards, selection, file
//! operations, configuration, histories, hotlists, tabs, the internal command
//! catalogue and the default keyboard map.
//!
//! Every module is unit-tested; the crate is deliberately free of any GUI,
//! async runtime or network dependency so that it can be reused by the desktop
//! app, the Android front-end and the MCP server.

pub mod admission;
pub mod agent_soul;
pub mod agent_tools;
pub mod ai_configuration;
pub mod artifacts;
pub mod atomic_file;
pub mod audit;
pub mod auth_guard;
pub mod backups;
pub mod branch;
pub mod capabilities;
pub mod chat_recovery;
pub mod chat_room;
pub mod checksum;
pub mod command;
pub mod comment;
pub mod compare;
pub mod compression;
pub mod config;
pub mod config_history;
pub mod content_identity;
pub mod context;
pub mod desktop;
pub mod developer;
pub mod diff;
pub mod dir_picker;
pub mod discovery;
pub mod drive;
pub mod dupes;
pub mod encode;
pub mod entry;
pub mod error;
pub mod executor;
pub mod file_lock;
pub mod font;
pub mod format;
pub mod generation;
pub mod github_connection;
pub mod handover;
pub mod handover_queue;
pub mod hardware;
pub mod history;
pub mod hotlist;
pub mod inventory;
pub mod keymap;
pub mod knowledge;
pub mod knownhosts;
pub mod listing;
pub mod locality;
pub mod location;
pub mod mask;
pub mod mcptools;
pub mod model_assignment;
pub mod model_catalog;
pub mod mounts;
pub mod network;
pub mod ops;
pub mod original_text;
pub mod plugin;
pub mod policy;
pub mod process_identity;
pub mod profile_dir;
pub mod prompt;
pub mod provider_capacity;
pub mod provider_definition;
pub mod provider_evidence;
pub mod provider_fit;
pub mod provider_operations;
pub mod provider_plugin;
pub mod providers;
pub mod quicksearch;
pub mod quota;
pub mod random;
pub mod rescue;
pub mod reveal;
pub mod routing;
pub mod runtime_tools;
pub mod secrets;
pub mod selection;
pub mod sessions;
pub mod sorting;
pub mod split;
pub mod staged_output;
pub mod syntax;
pub mod system_info;
pub mod tabs;
pub mod text_encoding;
pub mod theme;
pub mod transaction;
pub mod validate;
pub mod workload;
pub mod workspace;

pub use entry::{Attrs, Entry, EntryKind};
pub use error::{CoreError, CoreResult};
pub use location::Location;
pub use mask::{MaskSet, Pattern};
pub use selection::Selection;
pub use sorting::{SortField, SortSpec};
