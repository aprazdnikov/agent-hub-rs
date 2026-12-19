mod agents;
pub mod app;
mod automation;
mod autostart;
mod emoji;
pub(crate) mod ferron;
mod folder;
mod log;
pub mod look;
pub mod scale;
mod settings;
mod status;
mod theme;
mod topics;
pub mod tray;
mod window_controls;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod window_resize;
mod workspace_design;

pub use settings::home_or_root;
pub use theme::configure as configure_theme;
#[cfg(target_os = "linux")]
pub use theme::linux::follow_system as follow_system_theme;

mod memory;

mod tasks;
