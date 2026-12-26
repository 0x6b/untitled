#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod matcher;

pub use matcher::{Excerpt, Literal};
