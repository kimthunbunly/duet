//! duet-core: the UI-free logic of Duet, ported from copane (config, files, buffers, keymap, AI loop).

pub mod ai;
pub mod buffers;
pub mod commands;
pub mod config;
pub mod conflicts;
pub mod diff;
pub mod fileio;
pub mod fileops;
pub mod files;
pub mod fuzzy;
pub mod git;
pub mod icons;
pub mod keymap;
pub mod project_search;
pub mod review;
pub mod search;
pub mod state;
pub mod text;
pub mod theme;
pub mod tree;
pub mod turns;
