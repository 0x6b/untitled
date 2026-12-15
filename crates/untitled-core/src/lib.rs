pub mod clipboard;
pub mod editor;
pub mod runtime_log;
pub mod startup;
pub use untitled_syntax as theme;
pub mod watch;
#[cfg(any(windows, test))]
pub mod wsl;
