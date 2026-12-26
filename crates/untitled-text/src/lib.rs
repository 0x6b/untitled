#![no_std]
#![forbid(unsafe_code)]

mod edit;
mod utf16;

pub use edit::ByteEdit;
pub use utf16::{ResolvedRange, Surrogate, Utf16Range};
