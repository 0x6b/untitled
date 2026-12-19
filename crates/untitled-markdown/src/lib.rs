mod html;
mod preview;

pub use html::HtmlTarget;
pub use preview::{
    LocatedSection, Section, alert_title, located_sections, reply_sections, sections,
};
pub use pulldown_cmark::BlockQuoteKind as Alert;
