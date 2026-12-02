pub mod actions;
pub mod approvals;
pub mod attachments;
pub mod commands;
pub mod doctor;
pub mod domain;
pub mod escape;
pub mod handoff;
mod ids;
pub mod markdown;
pub mod progress;
pub mod projects;
pub mod questions;
pub mod quota;
pub mod render;
pub mod settings;
pub mod snapshot;
pub mod speech;
pub mod topics;
pub mod workspace;

pub mod options;
pub mod outbox;
pub mod results;

pub mod tasks;

/// Shared desktop and Mini App palette, one glyph and its accessible Russian name per line.
pub const EMOJI_CATALOG: &str = include_str!("emoji.tsv");
