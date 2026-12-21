mod html;
mod preview;

pub use html::HtmlTarget;
pub use preview::{
    LocatedSection, PREVIEW_CSS, Section, alert_title, front_matter_end, last_comparison, link_destinations,
    located_sections, reply_sections, sections,
};
pub use pulldown_cmark::BlockQuoteKind as Alert;
