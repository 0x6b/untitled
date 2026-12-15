//! Desktop and terminal services that do not depend on editor state.

pub mod clipboard;
pub mod runtime_log;
pub mod startup;
pub mod watch;
pub use open::that_detached as open_external;
