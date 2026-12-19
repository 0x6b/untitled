mod html;
mod preview;

pub use html::HtmlTarget;
pub use preview::{
    LocatedSection, Section, alert_title, last_comparison, located_sections, reply_sections,
    sections,
};
pub use pulldown_cmark::BlockQuoteKind as Alert;
