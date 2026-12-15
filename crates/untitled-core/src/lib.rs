pub mod editor;
mod startup;
pub use untitled_syntax as theme;
pub mod watch;
#[cfg(any(windows, test))]
pub mod wsl;
