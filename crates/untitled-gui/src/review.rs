use std::{borrow::Cow, fmt::Write as _, thread::spawn};

use rune::{El, ScrollSpec, Span, Tx, col, color::Color, row, text};
use rune_kit::{
    Kit, ScrollBar, SidebarHeader,
    glyphs::{CHECK, CHEVRON_DOWN, CHEVRON_UP, CLOSE},
};
#[cfg(feature = "textlint")]
use tokio::runtime::Builder;
use unicode_segmentation::UnicodeSegmentation;
use untitled_assistant::review::{Review, Source, Status, changes, resolve_openai};
use untitled_core::editor::{Editor, named::GuiCommand};

#[cfg(feature = "textlint")]
use crate::textlint::lint;
use crate::{Mode, Workspace, view::Metrics};

impl Workspace {
    pub fn decide_review(&mut self, accept: bool) {
        let ed = self.session.get_mut().active();
        let Some(review) = self.reviews.get_mut().get_mut(ed.buffer.document_id()) else { return };
        let Some(marker) = review.active_marker() else { return };
        if accept && review.preview().fixes.is_empty() {
            return;
        }
        ed.set_mode(Mode::Normal);
        ed.set_external_selection(marker.start..marker.start);
        review.decide(ed, accept);
        if review.pending_count() == 0 {
            review.visible = false;
        } else if review.active_marker().is_none() {
            review.step(ed, true);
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
        let selection = editor.external_selection();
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
                    if review.visible
                        && editor.mode() == Mode::Normal
                        && editor.external_selection() == selection
                        && s.preedit.is_empty()
                        && !editor.has_japanese_preedit()
                    {
                        review.step(editor, true);
                    }
                    s.changed(tx);
                }
            });
        });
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
        let before = preview_text(&fix.before);
        let after = preview_text(&fix.after);
        let (removed, added) = changes(&before, &after);
        for (value, color, ranges) in [(before, red, removed), (after, green, added)] {
            if !value.is_empty() {
                let spans = ranges
                    .into_iter()
                    .map(|r| Span::new(r.start, r.end).color(color))
                    .collect::<Vec<_>>();
                blocks = blocks.child(
                    change_frame(color).child(
                        text(value.into_owned())
                            .spans(spans)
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

pub trait ReviewCard {
    fn card(
        &self,
        state: &Workspace,
        kit: &Kit,
        m: Metrics,
        bounds: (f32, f32),
        ed: &Editor,
    ) -> (El, f32);
}

impl ReviewCard for Review {
    fn card(
        &self,
        state: &Workspace,
        kit: &Kit,
        metrics: Metrics,
        (width, limit): (f32, f32),
        ed: &Editor,
    ) -> (El, f32) {
        let can_navigate =
            state.preedit.is_empty() && !ed.has_japanese_preedit() && ed.mode().is_editing();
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
                Source::OpenAi => {
                    "Selection changed during review. Select text and run Review again."
                }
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
                .disabled(!can_navigate)
                .on_press(move |s: &mut Workspace, tx: &mut Tx| {
                    s.focus_editor(tx);
                    s.session.get_mut().active().set_mode(Mode::Normal);
                    s.decide_review(accept);
                    s.changed(tx);
                })
                .build(kit)
                .key(if accept { "accept" } else { "decline" })
        };
        let mut actions = row().items_center().gap(4.);
        if pending == 0 {
            actions = actions.child(
                metrics
                    .panel_button(&CLOSE)
                    .label("Close")
                    .help("Hide review (Space d)")
                    .on_press(|s: &mut Workspace, tx: &mut Tx| {
                        s.review_command(GuiCommand::ToggleReview);
                        s.changed(tx);
                    })
                    .build(kit)
                    .key("close-review"),
            );
        } else {
            actions = actions.child(arrow(false)).child(arrow(true)).child(decide(false));
            if !fixes.is_empty() {
                actions = actions.child(decide(true));
            }
        }
        let header = SidebarHeader::new(title)
            .action(actions)
            .build(kit)
            .h(line)
            .pt(0.)
            .radius(0.)
            .fill(kit.c.layer_01);
        let width = width.min(460.);
        let padding = (10., 6.);
        let inner = (width - 2. * (padding.0 + 1.)).max(1.);
        let (_, body) = rune::text::measure_with(
            reason,
            &[],
            kit.ty.ui,
            Some(inner),
            rune::text::RichLayoutOptions::default().wrap_anywhere(),
        );
        let height = (line + body.ceil() + 2. * (padding.1 + 1.)).max(line * 3.);
        let reason =
            text(reason.to_owned()).font(kit.ty.ui).color(kit.c.text_base).w_full().wrap_anywhere();
        let content = col().key("proposal-reason").w_full().px(padding.0).py(padding.1);
        let content = if height > limit {
            content.grow(1.).min_h(0.).scroll(ScrollSpec::default()).child(reason).scroll_bar(kit)
        } else {
            content.child(reason)
        };
        let height = height.min(limit);
        let panel = col()
            .key("floating-review")
            .size(width, height)
            .radius(11.)
            .border(1., kit.c.border_muted)
            .clip_soft(11.)
            .fill(kit.c.layer_02)
            .child(header)
            .child(content);
        (col().w_full().items_end().child(kit.elevate(panel, &kit.elevation.floating)), height)
    }
}
