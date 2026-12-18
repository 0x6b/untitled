use std::{rc::Weak, sync::Arc, thread::spawn};

use rune::{El, ScrollSpec, Span, TextStyle, Tx, col, color::Color, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, ScrollBar,
    SidebarHeader,
    diff::{DiffMode, DiffState, DiffView, FileDiff},
    glyphs::{CHEVRON_DOWN, CHEVRON_UP},
};
#[cfg(feature = "textlint")]
use tokio::runtime::Builder;
use untitled_core::editor::named::GuiCommand;

#[cfg(feature = "textlint")]
use crate::textlint::lint;
use crate::{Mode, Workspace, view::Metrics};

// DocumentId stays on the UI thread. Only the current request can complete a review.
type Request = Arc<()>;
include!("review_model.rs");

impl Workspace {
    pub fn review_command(&mut self, cmd: GuiCommand) {
        let editor = self.session.get_mut().active();
        let reviews = self.reviews.get_mut();
        let id = editor.buffer.document_id().clone();
        let source = match cmd {
            GuiCommand::Review => Source::OpenAi,
            GuiCommand::Lint if cfg!(feature = "textlint") => Source::Textlint,
            GuiCommand::Lint => {
                editor.msg = "Lint requires a build with the textlint feature".into();
                return;
            }
            GuiCommand::ToggleReview | GuiCommand::NextReview | GuiCommand::PreviousReview => {
                if let Some(review) = reviews.get_mut(&id) {
                    let terminal = self.terminal.get_mut().visible();
                    if cmd == GuiCommand::ToggleReview {
                        review.visible = terminal || !review.visible;
                    } else {
                        review.step(editor, cmd == GuiCommand::NextReview);
                    }
                    if terminal {
                        self.toggle_terminal();
                    }
                } else {
                    editor.msg = "No review for this document".into();
                }
                return;
            }
            _ => return,
        };
        let scope = match source {
            Source::Textlint => 0..editor.buffer.text().len(),
            Source::OpenAi => editor.external_selection(),
        };
        if scope.is_empty() && matches!(source, Source::OpenAi) {
            editor.msg = "Select text before starting a review".into();
            return;
        }
        let selected = editor.buffer.text()[scope.clone()].to_owned();
        let mut review = Review::start(editor, scope, source);
        let token = Arc::new(());
        review.request = Some(token.clone());
        reviews.insert(id, review);
        if self.terminal.get_mut().visible() {
            self.toggle_terminal();
        }
        let handle = self.handle.clone();
        spawn(move || {
            let (selected, result) = match source {
                #[cfg(feature = "textlint")]
                Source::Textlint => Builder::new_current_thread()
                    .build()
                    .unwrap()
                    .block_on(lint(selected)),
                #[cfg(not(feature = "textlint"))]
                Source::Textlint => unreachable!(),
                Source::OpenAi => {
                    let blocks = selected.split("\n\n").collect::<Vec<_>>();
                    let result = untitled_openai::review(&blocks)
                        .map(|findings| resolve_openai(&selected, findings));
                    (selected, result)
                }
            };
            handle.update(move |s, tx| {
                if let Some(review) = s
                    .reviews
                    .get_mut()
                    .values_mut()
                    .find(|r| r.request.as_ref().is_some_and(|t| Arc::ptr_eq(t, &token)))
                    && let Some(editor) =
                        s.session.get_mut().tabs.iter_mut().find(|e| review.owns(&e.buffer))
                {
                    review.request = None;
                    review.finish(&mut editor.buffer, &selected, result);
                    s.changed(tx);
                }
            });
        });
    }
}

#[derive(Default)]
pub struct ReviewDiff {
    state: DiffState,
    finding: Option<(Weak<TrackedRanges>, usize)>,
}

impl ReviewDiff {
    fn matches(&self, review: &Review) -> bool {
        self.finding.as_ref().is_some_and(|(ranges, index)| {
            ranges.as_ptr() == Rc::as_ptr(&review.ranges) && Some(*index) == review.active
        })
    }

    pub fn sync(&mut self, review: &Review) {
        let Some(i) = review.active else { return };
        if self.matches(review) {
            return;
        }
        let [fix] = review.items[i].fixes.as_slice() else {
            return;
        };
        self.state.set_mode(DiffMode::Unified);
        self.state.set_wrap(true);
        // These are fragments, not files. Only actual trailing line breaks get a ↵ marker.
        let fragment = |value: &str| {
            if value.is_empty() { String::new() } else { format!("{}\n", preview_text(value)) }
        };
        self.state.set_files(vec![FileDiff::from_texts(
            "",
            &fragment(&fix.before),
            &fragment(&fix.after),
        )]);
        self.finding = Some((Rc::downgrade(&review.ranges), i));
    }
}

impl Review {
    pub fn panel(
        &self,
        state: &Workspace,
        kit: &Kit,
        height: f32,
        metrics: Metrics,
        at_marker: bool,
        can_navigate: bool,
    ) -> El {
        let theme: &Theme = metrics.theme;
        let font = metrics.font;
        let line = metrics.line;
        let (title, reason, fixes) = self.preview();
        let pending = (0..self.items.len()).any(|i| self.pending(&self.ranges.borrow(), i));
        let arrow = |next| {
            IconButton::new(if next { &CHEVRON_DOWN } else { &CHEVRON_UP })
                .label(if next { "Next" } else { "Previous" })
                .control_size(ControlSize::Small)
                .variant(IconButtonVariant::Ghost)
                .disabled(!pending || !can_navigate)
                .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                    s.focus_editor(tx);
                    s.session.get_mut().active().set_mode(Mode::Normal);
                    s.review_command(if next {
                        GuiCommand::NextReview
                    } else {
                        GuiCommand::PreviousReview
                    });
                    s.changed(tx);
                })
                .build(kit)
                .key(if next { "next" } else { "prev" })
        };
        let decide = |accept| {
            Button::new(if accept { "Accept" } else { "Decline" })
                .control_size(ControlSize::Small)
                .variant(if accept { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                .disabled(!at_marker || !can_navigate || (accept && fixes.is_empty()))
                .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                    s.focus_editor(tx);
                    let ed = s.session.get_mut().active();
                    ed.set_mode(Mode::Normal);
                    if let Some(review) = s.reviews.get_mut().get_mut(ed.buffer.document_id()) {
                        review.decide(ed, accept);
                    }
                    s.changed(tx);
                })
                .build(kit)
                .key(if accept { "accept" } else { "decline" })
        };
        let header = SidebarHeader::new(title)
            .action(
                row()
                    .items_center()
                    .gap(4.)
                    .child(arrow(false))
                    .child(arrow(true))
                    .child(decide(false))
                    .child(decide(true)),
            )
            .build(kit)
            .h(line)
            .pt(0.)
            .radius(0.)
            .fill(kit.c.layer_01);
        let panel = col()
            .w_full()
            .h(height)
            .fill(Color::srgb(theme["review.panel"].bg.unwrap()))
            .child(header);
        // Linked replacements are separate fragments of the same document, not a single hunk.
        if fixes.len() == 1 && state.review_diff.matches(self) {
            return panel
                .child(
                    col()
                        .w_full()
                        .max_h((height - line) * 0.5)
                        .px(8.)
                        .py(3.)
                        .scroll(ScrollSpec::default())
                        .child(
                            text(reason.to_owned())
                                .font(kit.ty.ui)
                                .color(kit.c.text_base)
                                .w_full()
                                .wrap(),
                        )
                        .scroll_bar(kit),
                )
                .child(
                    DiffView::new(
                        |s: &Workspace| &s.review_diff.state,
                        |s: &mut Workspace| &mut s.review_diff.state,
                    )
                    .key(format!("finding-{:?}", self.active))
                    .header_height(0.)
                    .scroll_bar(true)
                    .code_font(TextStyle { size: font, line_height: line, ..kit.ty.mono })
                    .build(state, kit),
                );
        }
        let ink = Color::srgb(theme["ui.text"].fg.unwrap());
        let label = |value| text(value).font(TextStyle::new(font, 400.).mono()).color(ink);
        let mut body = col()
            .key(format!("review-body-{:?}", self.active))
            .w_full()
            .grow(1.)
            .shrink()
            .px(8.)
            .py(3.)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(label(reason.to_owned()).w_full().wrap());
        for Fix { before, after, .. } in fixes {
            let before = preview_text(before);
            let after = preview_text(after);
            let (removed, added) = changes(&before, &after);
            for (prefix, value, ranges, scope) in
                [("−", before, removed, "diff.minus"), ("+", after, added, "diff.plus")]
            {
                let tint = Color::srgb(theme[scope].bg.unwrap());
                let syntax = highlight_scopes(&value, 0..value.len());
                let spans = value
                    .grapheme_indices(true)
                    .map(|(at, g)| {
                        let mut span = Span::new(at, at + g.len());
                        if let Some((_, index)) =
                            syntax.get(syntax.partition_point(|(r, _)| r.end <= at))
                        {
                            let style = theme.syntax[*index];
                            span.color = style.fg.map(Color::srgb);
                            if style.bold {
                                span = span.bold();
                            }
                        }
                        if ranges.binary_search_by_key(&at, |r| r.start).is_ok() {
                            span = span.bold().bg(tint, 0.);
                        }
                        span
                    })
                    .collect::<Vec<_>>();
                let mut diff = label(value.into_owned()).spans(spans);
                if scope == "diff.minus" {
                    diff = diff.strikes(ranges.iter().map(|r| (r.start, r.end, None)));
                }
                body = body.child(
                    row()
                        .w_full()
                        .fill(tint.alpha(0.45))
                        .child(label(prefix.into()).w(font))
                        .child(diff.grow(1.).shrink().wrap()),
                );
            }
        }
        panel.child(body.scroll_bar(kit))
    }
}
