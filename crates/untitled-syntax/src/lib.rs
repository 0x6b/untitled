mod cache;
mod highlight;

pub use cache::HighlightCache;
pub use highlight::{
    Appearance, MarkdownTree, Style, Theme, highlight_file_scopes, highlight_scopes,
};
