//! duet-lsp: the language-server client of Duet, ported from copane's `src/lsp/`.
//!
//! - [`rpc`]: JSON-RPC 2.0 framing (`Content-Length`) over a server's stdio.
//! - [`servers`]: which server runs for a file (copane's server table), PATH lookups, config overrides.
//! - [`project_root`]: the package a file belongs to (one server per package in a monorepo).
//! - [`positions`]: UTF-16 (LSP) ↔ char / byte columns.
//! - [`edits`]: applying LSP text edits, flattening a WorkspaceEdit.
//! - [`LspManager`]: the non-blocking client the UI drives: every call returns at once, results
//!   arrive through [`LspManager::poll`] as [`LspEvent`]s.

mod client;
pub mod edits;
mod manager;
pub mod positions;
pub mod project_root;
pub mod remote;
pub mod rpc;
pub mod servers;
mod types;
pub mod uri;

pub use edits::{FileEdits, TextEdit, apply_text_edits, workspace_edit_files};
pub use manager::{LspEvent, LspManager, ServerInfo, ServerState};
pub use servers::{ServerResolver, ServerSpec, filetype_of, install_hint};
pub use types::*;
