use gpui::{prelude::*, *};

type Request = Task<()>;
include!("review_model.rs");

impl Review {
    pub fn panel(&self, height: f32, theme: &Theme) -> impl IntoElement {
        let (title, reason, fixes) = self.preview();
        let mut body = div()
            .id(("review-body", self.active.unwrap_or_default()))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .py_1()
            .child(reason.to_owned());
        for Fix { before, after, .. } in fixes {
            let before = preview_text(before);
            let after = preview_text(after);
            let (removed, added) = changes(&before, &after);
            body = body
                .child(diff_row(&before, &removed, true, theme))
                .child(diff_row(&after, &added, false, theme));
        }
        let chrome = theme["ui.statusline.inactive"];
        div()
            .flex_none()
            .flex()
            .flex_col()
            .h(px(height))
            .bg(rgb(theme["review.panel"].bg.unwrap()))
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .truncate()
                    .bg(rgb(chrome.bg.unwrap()))
                    .text_color(rgb(chrome.fg.unwrap()))
                    .child(title),
            )
            .child(body)
    }
}

fn diff_row(
    text: &str,
    changes: &[Range<usize>],
    removal: bool,
    theme: &Theme,
) -> impl IntoElement {
    let (prefix, scope) = if removal {
        ('−', "diff.minus")
    } else {
        ('+', "diff.plus")
    };
    let color: Hsla = rgb(theme[scope].bg.unwrap()).into();
    let syntax = highlight_scopes(text, 0..text.len());
    let highlights = text.grapheme_indices(true).map(|(at, g)| {
        let style = syntax
            .get(syntax.partition_point(|(r, _)| r.end <= at))
            .map_or(Default::default(), |(_, index)| theme.syntax[*index]);
        let changed = changes
            .get(changes.partition_point(|r| r.end <= at))
            .is_some_and(|r| r.contains(&at));
        (
            at..at + g.len(),
            HighlightStyle {
                color: style.fg.map(|c| rgb(c).into()),
                font_weight: (style.bold || changed).then_some(FontWeight::BOLD),
                background_color: changed.then_some(color),
                strikethrough: (removal && changed).then_some(StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                }),
                ..Default::default()
            },
        )
    });
    div()
        .flex()
        .bg(color.opacity(0.45))
        .child(div().flex_none().w(px(20.)).child(prefix.to_string()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(StyledText::new(text.to_owned()).with_highlights(highlights)),
        )
}
