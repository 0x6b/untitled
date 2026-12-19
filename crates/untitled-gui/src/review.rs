use std::{borrow::Cow, fmt::Write as _, sync::Weak, thread::spawn};

use rune::{El, ScrollSpec, Span, TextStyle, Tx, col, color::Color, row, text};
use rune_kit::{
    Kit, ScrollBar, SidebarHeader,
    diff::{DiffMode, DiffState, DiffView, FileDiff},
    glyphs::{CHECK, CHEVRON_DOWN, CHEVRON_UP, CLOSE},
};
#[cfg(feature = "textlint")]
use tokio::runtime::Builder;
use unicode_segmentation::UnicodeSegmentation;
use untitled_assistant::review::{Fix, Review, Source, Status, changes, resolve_openai};
use untitled_core::{
    editor::named::GuiCommand,
    theme::{Theme, highlight_scopes},
};

#[cfg(feature = "textlint")]
use crate::textlint::lint;
use crate::{Mode, Workspace, view::Metrics};

impl Workspace {
    pub fn decide_review(&mut self, accept: bool) {
        let ed = self.session.get_mut().active();
        let Some(review) = self.reviews.get_mut().get_mut(ed.buffer.document_id()) else { return };
        if let Some(first) = review.proposal_range() {
            let at = first.start;
            ed.set_mode(Mode::Normal);
            ed.set_external_selection(at..at);
            review.decide(ed, accept);
            if review.pending_count() == 0 {
                review.visible = false;
            } else if review.proposal_range().is_none() {
                review.step(ed, true);
            }
        } else {
            review.decide(ed, accept);
        }
    }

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
        let review = Review::start(editor, scope, source);
        let token = review.token();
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
                    .find(|r| r.token().ptr_eq(&token))
                    && let Some(editor) =
                        s.session.get_mut().tabs.iter_mut().find(|e| review.owns(&e.buffer))
                {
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
    finding: Option<(Weak<()>, usize)>,
}

impl ReviewDiff {
    fn matches(&self, review: &Review, active: Option<usize>) -> bool {
        self.finding.as_ref().is_some_and(|(token, index)| {
            token.ptr_eq(&review.token()) && Some(*index) == active
        })
    }

    pub fn sync(&mut self, review: &Review) {
        if review.proposal_range().is_some() {
            return;
        }
        let preview = review.preview();
        let Some(i) = preview.active else { return };
        if self.matches(review, preview.active) {
            return;
        }
        let [fix] = preview.fixes else {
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
        self.finding = Some((review.token(), i));
    }
}

// Make the paragraph breaks removed by a merge visible instead of showing blank rows.
fn preview_text(text: &str) -> Cow<'_, str> {
    let body = text.trim_end_matches(['\r', '\n']);
    if body.len() == text.len() {
        return text.into();
    }
    let breaks = text[body.len()..].graphemes(true).count();
    format!("{body}{}", "↵".repeat(breaks)).into()
}

pub fn change_colors(kit: &Kit) -> (Color, Color) {
    let (red, green) = if kit.dark { (0xff7b72, 0x56d364) } else { (0xcf222e, 0x1a7f37) };
    (Color::srgb(red), Color::srgb(green))
}

pub fn change_frame(color: Color) -> El {
    col().w_full().padding(6.).fill(color.alpha(0.10)).border_sides([0., 0., 0., 3.], color)
}

pub fn source_changes(review: &Review, kit: &Kit) -> El {
    let (red, green) = change_colors(kit);
    let mut blocks = col().key("source-changes").w_full().gap(6.);
    for fix in review.preview().fixes {
        for (value, color) in [(&fix.before, red), (&fix.after, green)] {
            if !value.is_empty() {
                blocks = blocks.child(
                    change_frame(color).child(
                        text(preview_text(value).into_owned())
                            .w_full()
                            .wrap_anywhere()
                            .font(kit.ty.mono)
                            .color(kit.c.text_base)
                            .selectable(true),
                    ),
                );
            }
        }
    }
    blocks
}

pub trait ReviewPanel {
    fn card(
        &self,
        state: &Workspace,
        kit: &Kit,
        m: Metrics,
        width: f32,
        ed: &untitled_core::editor::Editor,
    ) -> El;

    fn panel(
        &self,
        state: &Workspace,
        kit: &Kit,
        height: f32,
        metrics: Metrics,
        at_marker: bool,
        can_navigate: bool,
    ) -> El;
}

impl ReviewPanel for Review {
    fn card(
        &self,
        state: &Workspace,
        kit: &Kit,
        m: Metrics,
        width: f32,
        ed: &untitled_core::editor::Editor,
    ) -> El {
        let enabled =
            state.preedit.is_empty() && !ed.has_japanese_preedit() && ed.mode().is_editing();
        let panel = self
            .panel(state, kit, m.line * 3., m, true, enabled)
            .key("floating-review")
            .w(width.min(460.))
            .radius(11.)
            .border(1., kit.c.border_muted)
            .clip_soft(11.);
        col().w_full().items_end().child(kit.elevate(panel, &kit.elevation.floating))
    }

    fn panel(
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
        let preview = self.preview();
        let fixes = preview.fixes;
        let pending = self.pending_count();
        let mut title = match preview.source {
            Source::OpenAi => "Review",
            Source::Textlint => "Lint",
        }
        .to_owned();
        if let Some(i) = preview.active {
            let _ = write!(title, " · {}/{}", i + 1, preview.total);
        }
        if fixes.len() > 1 {
            let _ = write!(title, " · {} linked edits", fixes.len());
        }
        if matches!(preview.status, Status::Ready) {
            let _ = write!(title, " · {pending} pending");
        }
        let reason = match preview.status {
            Status::Running => match preview.source {
                Source::OpenAi => "Waiting for OpenAI…",
                Source::Textlint => "Running textlint…",
            },
            Status::Changed => match preview.source {
                Source::OpenAi => "Selection changed during review. Select text and run Review again.",
                Source::Textlint => "Buffer changed during linting. Run :lint again.",
            },
            Status::Failed(message) => message.as_str(),
            Status::Ready => match preview.reason {
                Some(reason) => reason,
                None if preview.total == 0 => match preview.source {
                    Source::OpenAi => "No findings in this selection.",
                    Source::Textlint => "No lint findings in this buffer.",
                },
                None if pending == 0 => "All findings reviewed.",
                None if preview.active.is_none() => "No finding selected.",
                None => "Finding resolved.",
            },
        };
        let arrow = |next| {
            metrics
                .panel_button(if next { &CHEVRON_DOWN } else { &CHEVRON_UP })
                .label(if next { "Next" } else { "Previous" })
                .help(if next { "Next (Alt+N)" } else { "Previous (Alt+P)" })
                .disabled(pending == 0 || !can_navigate)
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
            metrics
                .panel_button(if accept { &CHECK } else { &CLOSE })
                .label(if accept { "Accept" } else { "Decline" })
                .help(if accept { "Accept (Alt+A)" } else { "Decline (Alt+D)" })
                .disabled(!at_marker || !can_navigate || (accept && fixes.is_empty()))
                .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                    s.focus_editor(tx);
                    s.session.get_mut().active().set_mode(Mode::Normal);
                    s.decide_review(accept);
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
        if self.proposal_range().is_some() {
            return panel.fill(kit.c.layer_02).child(
                col()
                    .key("proposal-reason")
                    .grow(1.)
                    .min_h(0.)
                    .px(10.)
                    .py(6.)
                    .scroll(ScrollSpec::default())
                    .child(
                        text(reason.to_owned())
                            .font(kit.ty.ui)
                            .color(kit.c.text_base)
                            .w_full()
                            .wrap(),
                    )
                    .scroll_bar(kit),
            );
        }
        // Linked replacements are separate fragments of the same document, not a single hunk.
        if fixes.len() == 1 && state.review_diff.matches(self, preview.active) {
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
                    .key(format!("finding-{:?}", preview.active))
                    .header_height(0.)
                    .scroll_bar(true)
                    .code_font(TextStyle { size: font, line_height: line, ..kit.ty.mono })
                    .build(state, kit),
                );
        }
        let ink = Color::srgb(theme["ui.text"].fg.unwrap());
        let label = |value| text(value).font(TextStyle::new(font, 400.).mono()).color(ink);
        let mut body = col()
            .key(format!("review-body-{:?}", preview.active))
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
