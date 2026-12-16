use std::ops::Range;

use gpui::{FontWeight, HighlightStyle, StrikethroughStyle, UnderlineStyle, px, rgb};
use untitled_core::theme::Theme;

pub(super) fn highlights<'a>(
    spans: &'a [(Range<usize>, usize)],
    theme: &'a Theme,
) -> impl Iterator<Item = (Range<usize>, HighlightStyle)> + 'a {
    spans.iter().map(|(range, scope)| {
        let style = theme.syntax[*scope];
        let highlight = HighlightStyle {
            color: style.fg.map(|fg| rgb(fg).into()),
            font_weight: style.bold.then_some(FontWeight::BOLD),
            underline: style.underline.then_some(UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            }),
            strikethrough: style.strikethrough.then_some(StrikethroughStyle {
                thickness: px(1.),
                ..Default::default()
            }),
            ..Default::default()
        };
        (range.clone(), highlight)
    })
}
