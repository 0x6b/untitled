//! Personal editor discovery and MCP tool calls over embedded userspace Tailscale.

mod discovery;
mod events;
mod exchange;
mod network;
mod session;

pub use events::{Event, Reply, Response};
pub use network::{Connection, IdentityStore, ImageReader, Network, ProjectReader};
pub use untitled_workspace::ProjectText;
