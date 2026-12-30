pub mod actions;
pub mod atomic;
pub mod automation;
pub mod autostart;
mod chat_files;
pub mod cli;
pub mod config;
pub mod connector;
pub mod diagnostics;
pub mod dirs;
pub mod doctor;
pub mod error;
pub mod github;
pub mod gui;
pub mod install_mode;
pub mod instance;
pub mod logging;
pub mod notifications;
mod release_pin;
pub mod secrets;
pub mod service;
pub mod speech;
pub mod supervisor;
pub mod topics;
pub mod updater;
pub mod updates;

pub mod results;

pub mod memory;

pub mod git;

pub mod desktop_tasks;

pub mod local_execution;

mod task_diff;

pub(crate) mod worktree_tool;
