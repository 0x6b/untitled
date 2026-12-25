use std::slice::from_ref;

use rune::{
    Cursor, El, Family, GrowthSpec, Icon, Image, SurfaceFit, TextStyle, Tx, col, color::Color, el,
    icon, row, text,
};
use rune_kit::{Kit, Markdown, MarkdownStyle, mermaid::drawing};
use unicode_width::UnicodeWidthStr;
use untitled_markdown::{Alert, LocatedSection, Section, alert_title};

use crate::{Workspace, font::SANS, view::solid_background};

#[derive(Clone)]
pub enum Lightbox {
    Diagram(String),
    Picture(Image),
}

impl Lightbox {
    fn attach(self, card: El) -> El {
        card.cursor(Cursor::ZoomIn)
            .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                s.lightbox = Some(self.clone());
                tx.instant();
            })
    }

    pub fn overlay(&self, kit: &Kit, width: f32, height: f32) -> El {
        let w = (width - 32.).max(1.);
        let h = (height - 64.).max(1.);
        let content = match self {
            Self::Picture(image) => el()
                .absolute(16., 32.)
                .size(w, h)
                .pixels_fit(image.pixels(), SurfaceFit::Fit),
            Self::Diagram(src) => {
                let style = MarkdownStyle::from_kit(kit).diagram_min_scale(0.);
                drawing(src, &style, w).map_or_else(
                    || text(src.clone()),
                    |drawing| {
                        let [dw, dh] = drawing.size;
                        let scale = (w / dw).min(h / dh).min(3.);
                        drawing
                            .el
                            .absolute((width - dw * scale) / 2., (height - dh * scale) / 2.)
                            .origin(0., 0.)
                            .scale(scale)
                    },
                )
            }
        };
        solid_background(el(), kit.c.layer_01)
            .key("lightbox")
            .absolute(0., 0.)
            .size(width, height)
            .child(content)
            .child(
                text("Esc · Close")
                    .absolute(12., 6.)
                    .font(kit.ty.ui)
                    .color(kit.c.text_base),
            )
            .child(
                el().absolute(0., 0.)
                    .size(width, height)
                    .cursor(Cursor::ZoomOut)
                    .on_press(|s: &mut Workspace, tx: &mut Tx| {
                        s.lightbox = None;
                        tx.instant();
                    })
                    .on_secondary_press(|_: &mut Workspace, _, _| {})
                    .on_wheel(|_: &mut Workspace, _, _| true),
            )
    }
}

pub struct MarkdownView {
    pub paper: Color,
    width: f32,
    accent: Color,
    ink: Color,
    muted: Color,
    pub style: MarkdownStyle,
    muted_bg: Color,
    border: Color,
    dark: bool,
    compact: bool,
}

impl MarkdownView {
    pub(super) fn body_font(size: f32) -> TextStyle {
        TextStyle::new(size, 400.).mono()
    }

    pub fn preview(kit: &Kit, width: f32, size: f32) -> Self {
        Self::new(kit, width, size, false)
    }

    pub fn compact(kit: &Kit, width: f32, size: f32) -> Self {
        Self::new(kit, width, size, true)
    }

    fn new(kit: &Kit, width: f32, size: f32, compact: bool) -> Self {
        let color = |light, dark| Color::srgb(if kit.dark { dark } else { light });
        let gap = if compact { 8. } else { 16. };
        let paper = if compact { kit.c.layer_01 } else { color(0xffffff, 0x0d1117) };
        let muted_bg = if compact { color(0xe4e7eb, 0x21262d) } else { color(0xf6f8fa, 0x151b23) };
        let (cell_x, cell_y) = if compact { (5., 3.) } else { (13., 6.) };
        let ink = if compact { kit.c.text_base } else { color(0x1f2328, 0xf0f6fc) };
        let muted = color(0x59636e, 0x9198a1);
        let border = color(0xd1d9e0, 0x3d444d);
        let link = color(0x0969da, 0x4493f8);
        let scale = size / 16.;
        let body = if compact {
            Self::body_font(size).lh(size * 1.4)
        } else {
            TextStyle::new(size, 400.).family(Family::Named(SANS)).lh(size * 1.5)
        };
        // Match assets/preview/github-markdown.min.css and the overrides in preview.html.
        let mut style = MarkdownStyle::from_kit(kit)
            .diagram_max_width(width - 16.)
            .diagram_min_scale(0.)
            .body_font(body)
            .text(ink)
            .muted(muted)
            .link(link)
            .link_underline(link)
            .strong_weight(700.)
            .paragraph_margin(0., gap)
            .image_margin(0., gap)
            .list_margin(0., gap)
            .quote(border, 4., gap, muted)
            .quote_margin(0., gap)
            .rule(border)
            .rule_margin(gap * 1.5, gap * 1.5)
            .table(border, paper)
            .table_font(body)
            .table_column_rules(Some(border))
            .table_header_text(ink)
            .table_header_weight(700.)
            .table_cell_padding(cell_x, cell_y)
            .table_radius(0.)
            .table_margin(0., gap)
            .inline_code_bg(Color::srgba(if kit.dark { 0x656c7633 } else { 0x818b981f }))
            .inline_code_text(ink)
            .inline_code_font(0.85, 400.)
            .inline_code_pad(5.)
            .shortcut_keycaps(false)
            .code_block(muted_bg, Color::TRANSPARENT)
            .code_block_text(ink)
            .code_block_font(TextStyle {
                size: if compact { size } else { 13. * scale },
                line_height: if compact { body.line_height } else { 20. * scale },
                ..kit.ty.mono
            })
            .code_block_padding(gap, gap)
            .code_margin(0., gap);
        let headings = if compact {
            [size + 3., size + 2., size + 1., size, size, size]
        } else {
            [32., 24., 20., 16., 14., 13.6].map(|base| base * scale)
        };
        for (level, size) in (1..=6).zip(headings) {
            style = style
                .heading_font(
                    level,
                    TextStyle {
                        size,
                        line_height: size * 1.25,
                        weight: 700.,
                        ..body
                    },
                )
                .heading_margin(level, gap * 1.5, gap);
        }
        Self {
            paper,
            width,
            accent: kit.c.info.fg,
            ink,
            muted,
            style,
            muted_bg,
            border,
            dark: kit.dark,
            compact,
        }
    }

    fn comparison(&self, choices: &[(String, String)]) -> El {
        let body = self.style.body_text_style();
        let heading = TextStyle { weight: 700., ..body };
        let column = (self.width - 16.) / 2.;
        // Budget one line for the heading and two for the body at half width.
        let fits = |s: &str| s.width() as f32 * body.size / 2.;
        let horizontal = choices.len() == 2
            && column >= 12. * body.size
            && choices
                .iter()
                .all(|(h, s)| fits(h) + 28. <= column && fits(s) <= column * 2.);
        let layout = if horizontal { row().gap(16.) } else { col().gap(12.) };
        layout
            .w_full()
            .mt(6.)
            .mb(6.)
            .py(10.)
            .border_sides([1., 0., 1., 0.], self.border)
            .children(choices.iter().zip('A'..='Z').map(|((title, content), letter)| {
                let badge = row()
                    .items_center()
                    .justify_center()
                    .w(body.line_height)
                    .h(body.line_height)
                    .radius(4.)
                    .fill(self.accent.alpha(0.09))
                    .child(
                        text(letter.to_string())
                            .font(TextStyle::new(body.size * 0.85, 700.))
                            .color(self.accent),
                    );
                let header = row().w_full().items_center().gap(7.).child(badge).child(
                    text(title.clone())
                        .font(heading)
                        .color(self.muted)
                        .shrink()
                        .wrap_anywhere()
                        .selectable(true),
                );
                let option = col().gap(4.).child(header).child(
                    text(content.clone())
                        .font(body)
                        .color(self.ink)
                        .w_full()
                        .wrap_anywhere()
                        .selectable(true),
                );
                if horizontal { option.w(column) } else { option.w_full() }
            }))
    }

    pub fn render(
        &self,
        panel: El,
        blocks: &[Section],
        configure: impl Fn(Markdown, bool) -> Markdown,
    ) -> El {
        self.render_with(panel, blocks, String::as_str, configure)
    }

    pub fn render_located(
        &self,
        panel: El,
        block: &LocatedSection,
        markdown: &str,
        configure: impl Fn(Markdown, bool) -> Markdown,
    ) -> El {
        let original = &markdown[block.start..block.end];
        self.render_with(
            panel,
            from_ref(&block.section),
            |s| s.as_deref().unwrap_or(original),
            configure,
        )
    }

    fn render_with<'a, T>(
        &self,
        panel: El,
        blocks: &'a [Section<T>],
        source: impl Fn(&'a T) -> &'a str,
        configure: impl Fn(Markdown, bool) -> Markdown,
    ) -> El {
        let color = |light, dark| Color::srgb(if self.dark { dark } else { light });
        let body = self.style.body_text_style();
        let gap = if self.compact { 8. } else { 16. };
        let mut panel = panel.gap(gap);
        for (index, block) in blocks.iter().enumerate() {
            let render = |src: &str| {
                let md = Markdown::new(src)
                    .key(format!("block-{index}"))
                    .windowed(true)
                    .selectable(true)
                    .diagram_frame(|card, frame| {
                        Lightbox::Diagram(frame.source.to_owned()).attach(card)
                    })
                    .diagram_frame_key(())
                    .image_frame(|card, frame| Lightbox::Picture(frame.image.clone()).attach(card));
                configure(md, index + 1 == blocks.len()).render(&self.style)
            };
            panel = panel.child(match block {
                Section::Markdown(src) => render(source(src)),
                Section::Compare(choices) => self.comparison(choices),
                Section::Callout(label, src) => {
                    let mut inner = col().grow(1.).shrink().gap(4.);
                    if let Some(label) = label {
                        inner = inner.child(
                            text(label.clone())
                                .font(TextStyle { weight: 700., ..body })
                                .color(self.accent)
                                .wrap_anywhere()
                                .selectable(true),
                        );
                    }
                    row()
                        .role("note")
                        .w_full()
                        .padding(10.)
                        .gap(10.)
                        .radius(6.)
                        .fill(self.accent.alpha(0.08))
                        .child(el().w(3.).h_full().radius(1.5).fill(self.accent))
                        .child(inner.child(render(src)))
                }
                Section::Table(src) => {
                    let src = source(src);
                    let table =
                        configure(Markdown::new(src).selectable(true), index + 1 == blocks.len());
                    if let Some(plan) = table.table_plan(0, &self.style) {
                        let mut rows = col().child(plan.render_header());
                        let body_plan = plan.clone();
                        let stripe = self.muted_bg;
                        let render_row = move |i| {
                            let row = body_plan.render_body_row(i);
                            if i % 2 == 1 { row.fill(stripe) } else { row }
                        };
                        let count = plan.body_row_count();
                        if count > 32 {
                            rows = rows.child(
                                col().key("body").growth(GrowthSpec::default()).virtual_rows(
                                    count,
                                    body.line_height + if self.compact { 6. } else { 12. },
                                    |_: &Workspace, i| format!("row-{i}").into(),
                                    move |_, i| render_row(i),
                                ),
                            );
                        } else {
                            rows = rows.children((0..count).map(render_row));
                        }
                        plan.wrap_rows(rows).key(format!("block-{index}"))
                    } else {
                        render(src)
                    }
                }
                Section::Heading(_, src) if self.compact => render(source(src)),
                Section::Heading(level, src) => col()
                    .w_full()
                    .pt(if index == 0 { 0. } else { 8. })
                    .pb(if *level == 1 { 11. } else { 8. })
                    .border_sides([0., 0., 1., 0.], self.border.alpha(0.7))
                    .child(render(source(src))),
                Section::Alert(kind, src) => {
                    let (glyph, fg, rule) = match kind {
                        Alert::Note => {
                            (&NOTE, color(0x0969da, 0x4493f8), color(0x0969da, 0x1f6feb))
                        }
                        Alert::Tip => (&TIP, color(0x1a7f37, 0x3fb950), color(0x1a7f37, 0x238636)),
                        Alert::Important => {
                            (&IMPORTANT, color(0x8250df, 0xab7df8), color(0x8250df, 0x8957e5))
                        }
                        Alert::Warning => {
                            (&WARNING, color(0x9a6700, 0xd29922), color(0x9a6700, 0x9e6a03))
                        }
                        Alert::Caution => {
                            (&CAUTION, color(0xd1242f, 0xf85149), color(0xcf222e, 0xda3633))
                        }
                    };
                    let title = row()
                        .gap(8.)
                        .items_center()
                        .h(body.size)
                        .child(icon(glyph, body.size).color(fg))
                        .child(
                            text(alert_title(*kind))
                                .color(fg)
                                .font(TextStyle { line_height: body.size, ..body }),
                        );
                    let banner = col()
                        .w_full()
                        .pl(gap + 4.)
                        .pr(gap)
                        .py(gap / 2.)
                        .gap(gap)
                        .border_sides([0., 0., 0., 4.], rule)
                        .child(title);
                    if src.trim().is_empty() { banner } else { banner.child(render(src)) }
                }
            });
        }
        panel
    }
}

// Primer Octicons, as in preview.html. See assets/preview/LICENSE-octicons.
macro_rules! glyph {
    ($name:ident, $path:literal) => {
        static $name: Icon = Icon {
            name: concat!("markdown-", stringify!($name)),
            view: 16.,
            body: concat!(r#"<path fill="currentColor" fill-rule="evenodd" d=""#, $path, r#""/>"#),
        };
    };
}
glyph!(
    NOTE,
    "M0 8a8 8 0 1 0 16 0a8 8 0 1 0 -16 0M1.5 8a6.5 6.5 0 1 0 13 0a6.5 6.5 0 1 0 -13 0M7 5a1 1 0 1 0 2 0a1 1 0 1 0 -2 0M6.5 7H9v3.5h1V12H6v-1.5h1.25v-2H6.5Z"
);
glyph!(
    TIP,
    "M5 11C5 9 2.5 8 2.5 5.5a5.5 5.5 0 0 1 11 0C13.5 8 11 9 11 11H9.5C9.5 8.5 12 8 12 5.5a4 4 0 0 0 -8 0C4 8 6.5 8.5 6.5 11ZM5 12h6v1.5H5ZM6 14.5h4V16H6Z"
);
glyph!(
    IMPORTANT,
    "M2 0H14Q16 0 16 2V11Q16 13 14 13H8L4 16H3V13H2Q0 13 0 11V2Q0 0 2 0ZM1.5 1.5H14.5V11.5H7.5L4.5 13.75V11.5H1.5ZM7.2 3h1.6v4H7.2ZM7 9a1 1 0 1 0 2 0a1 1 0 1 0 -2 0"
);
glyph!(
    WARNING,
    "M6.5 1Q8 -1 9.5 1L16 13Q16.5 15 14 15H2Q-.5 15 0 13ZM8 1.5L1.6 13.5H14.4ZM7.2 5h1.6v4H7.2ZM7 11a1 1 0 1 0 2 0a1 1 0 1 0 -2 0"
);
glyph!(
    CAUTION,
    "M5 0H11L16 5V11L11 16H5L0 11V5ZM5.6 1.5H10.4L14.5 5.6V10.4L10.4 14.5H5.6L1.5 10.4V5.6ZM7.2 4h1.6v5H7.2ZM7 11a1 1 0 1 0 2 0a1 1 0 1 0 -2 0"
);
