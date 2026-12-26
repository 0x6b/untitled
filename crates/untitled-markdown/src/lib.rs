#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod html;
mod preview;

pub use html::HtmlTarget;
pub use preview::{
    LocatedSection, PREVIEW_CSS, Section, alert_title, front_matter_end, front_matter_table,
    last_comparison, link_destinations, located_sections, markdown_options, reply_sections,
    sections,
};
pub use pulldown_cmark::BlockQuoteKind as Alert;
