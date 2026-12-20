pub mod editor;
pub use untitled_syntax as theme;
pub mod uri;
pub mod watch;
#[cfg(any(windows, test))]
pub mod wsl;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
