mod html;
mod preview;

pub use html::HtmlTarget;
pub use preview::{Section, alert_title, sections};
pub use pulldown_cmark::BlockQuoteKind as Alert;
