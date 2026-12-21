mod project;

#[cfg(feature = "textlint")]
use std::thread::spawn;
use std::{borrow::Cow, fmt::Write as _, ops::Range};

pub use project::ProjectReview;
use rune::{
    El, ScrollSpec, Span, Tx, col,
    color::Color,
    row, text,
    text::{RichLayoutOptions, measure_line_metrics_with, measure_with},
};
use rune_kit::{
    Kit, ScrollBar, SidebarHeader,
    glyphs::{CHECK, CHEVRON_DOWN, CHEVRON_UP, CLOSE},
};
#[cfg(feature = "textlint")]
use tokio::runtime::Builder;
use unicode_segmentation::UnicodeSegmentation;
use untitled_assistant::review::{Review, Source, Status, changes};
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
        let message = review.message();
        if let Some(key) = message
            && let Some(project) = self.project_reviews.get_mut(&key)
            && !project.check_active(ed, review)
        {
            self.step_project_review(key, true);
            return;
        }
        ed.set_mode(Mode::Normal);
        ed.set_external_selection(marker.start..marker.start);
        let decision = review.decide(ed, accept);
        let advance =
            message.filter(|key| decision.is_some() && self.project_reviews.contains_key(key));
        if let Some(decision) = decision
            && !self.chat.record(decision)
        {
            ed.msg = "Review decision not saved. Check chat.sqlite.".into();
        }
        if review.pending_count() == 0 {
            review.visible = false;
        }
        if let Some(message) = advance {
            self.step_project_review(message, true);
        } else if review.visible && review.active_marker().is_none() {
            review.step(ed, true);
        }
    }

    pub fn review_command(&mut self, cmd: GuiCommand) {
        match cmd {
            #[cfg(feature = "textlint")]
            GuiCommand::Lint => self.start_lint(),
            #[cfg(not(feature = "textlint"))]
            GuiCommand::Lint => {
                self.session.get_mut().active().msg =
                    "Lint requires a build with the textlint feature".into();
            }
            GuiCommand::ToggleReview | GuiCommand::NextReview | GuiCommand::PreviousReview => {
                let id = self.session.get_mut().active().buffer.document_id().clone();
                if cmd != GuiCommand::ToggleReview
                    && !self.reviews.get_mut().get(&id).is_some_and(Review::busy)
                    && let Some(message) = self.pending_chat_review()
                {
                    self.visit_project_review(message, None, cmd == GuiCommand::NextReview);
                    return;
                }
                let editor = self.session.get_mut().active();
                let reviews = self.reviews.get_mut();
                if let Some(review) = reviews.get_mut(&id) {
                    let terminal = self.terminal.get_mut().visible();
                    if cmd == GuiCommand::ToggleReview {
                        review.visible = terminal || !review.visible;
                    } else if let Some(message) = review.message()
                        && let Some(project) = self.project_reviews.get_mut(&message)
                    {
                        project.check_active(editor, review);
                        self.step_project_review(message, cmd == GuiCommand::NextReview);
                    } else {
                        review.step(editor, cmd == GuiCommand::NextReview);
                    }
                    if terminal {
                        self.toggle_terminal();
                    }
                } else {
                    editor.msg = "No review for this document".into();
                }
            }
            _ => unreachable!(),
        }
    }

    #[cfg(feature = "textlint")]
    fn start_lint(&mut self) {
        let editor = self.session.get_mut().active();
        let text = editor.buffer.text().to_owned();
        let review = Review::start_lint(&mut editor.buffer);
        let selection = editor.external_selection();
        let token = review.token();
        self.reviews
            .get_mut()
            .insert(editor.buffer.document_id().clone(), review);
        if self.terminal.get_mut().visible() {
            self.toggle_terminal();
        }
        let handle = self.handle.clone();
        spawn(move || {
            let (text, result) =
                Builder::new_current_thread().build().unwrap().block_on(lint(text));
            handle.update(move |s, tx| {
                if let Some(review) =
                    s.reviews.get_mut().values_mut().find(|r| r.token().ptr_eq(&token))
                    && let Some(editor) =
                        s.session.get_mut().tabs.iter_mut().find(|e| review.owns(&e.buffer))
                {
                    review.finish(&mut editor.buffer, &text, result);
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

pub const DIFF_PADDING: f32 = 6.;
pub const DIFF_BORDER: f32 = 3.;
const DIFF_GAP: f32 = 6.;

pub fn change_frame(color: Color) -> El {
    col()
        .w_full()
        .padding(DIFF_PADDING)
        .fill(color.alpha(0.10))
        .border_sides([0., 0., 0., DIFF_BORDER], color)
}

struct ChangeBlock {
    value: String,
    color: Color,
    spans: Vec<Span>,
}

#[derive(Default)]
pub struct SourceDiff {
    pub original: Range<usize>,
    pub removed: Vec<usize>,
    blocks: Vec<ChangeBlock>,
}

impl SourceDiff {
    pub fn editor(review: &Review, kit: &Kit) -> Self {
        // Linked edits can be pages apart. Keep each original next to its replacement.
        let mut diff = Self::default();
        if let Some([(range, _)]) = review.proposed_edits().as_deref() {
            diff.original = range.clone();
        }
        diff.prepare(review, kit);
        diff
    }

    fn prepare(&mut self, review: &Review, kit: &Kit) {
        let (red, green) = change_colors(kit);
        for fix in review.preview().fixes {
            let after = preview_text(&fix.after);
            let before = preview_text(&fix.before);
            let (removed, added) = changes(&before, &after);
            if self.original.is_empty() {
                self.push(before, red, removed);
            } else if matches!(before, Cow::Borrowed(_)) {
                self.removed = removed.into_iter().map(|r| self.original.start + r.start).collect();
            } else {
                // A trailing ↵ takes more bytes than either LF or CRLF in the manuscript.
                let mut removed = removed.into_iter().peekable();
                let offsets = before.grapheme_indices(true).zip(fix.before.grapheme_indices(true));
                for ((at, _), (byte, _)) in offsets {
                    if removed.next_if(|r| r.start == at).is_some() {
                        self.removed.push(self.original.start + byte);
                    }
                }
            }
            self.push(after, green, added);
        }
    }

    fn push(&mut self, value: Cow<'_, str>, color: Color, ranges: Vec<Range<usize>>) {
        if !value.is_empty() {
            let spans = ranges
                .into_iter()
                .map(|r| Span::new(r.start, r.end).bg(color.alpha(0.16), 0.))
                .collect();
            self.blocks.push(ChangeBlock { value: value.into_owned(), color, spans });
        }
    }

    pub fn height(&self, m: Metrics, width: f32) -> f32 {
        let inner = (width - 2. * DIFF_PADDING).max(1.);
        let mut height = 0.;
        for block in &self.blocks {
            let (_, body) = measure_with(
                &block.value,
                &[],
                m.grid_font(m.mono()),
                Some(inner),
                RichLayoutOptions::default().wrap_anywhere(),
            );
            if height > 0. {
                height += DIFF_GAP;
            }
            height += body.ceil() + 2. * DIFF_PADDING;
        }
        height
    }

    pub fn render(self, m: Metrics) -> El {
        let ink = Color::srgb(m.theme["ui.text"].fg.unwrap());
        let mut blocks = col().key("source-changes").w_full().gap(DIFF_GAP);
        for block in self.blocks {
            blocks = blocks.child(
                change_frame(block.color).child(
                    text(block.value)
                        .spans(block.spans)
                        .w_full()
                        .wrap_anywhere()
                        .font(m.grid_font(m.mono()))
                        .color(ink)
                        .selectable(true),
                ),
            );
        }
        blocks
    }
}

pub fn source_changes(review: &Review, kit: &Kit, m: Metrics) -> El {
    let mut diff = SourceDiff::default();
    diff.prepare(review, kit);
    diff.render(m)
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
            Source::Ed => "Review",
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
            Status::Running => "Running textlint…",
            Status::Changed => "Buffer changed during linting. Run :lint again.",
            Status::Failed(message) => message.as_str(),
            Status::Ready => match preview.reason {
                Some(reason) => reason,
                None if preview.total == 0 => "No lint findings in this buffer.",
                None if pending == 0 => "All findings reviewed.",
                None if preview.active.is_none() => "No finding selected.",
                None => "Finding resolved.",
            },
        };
        let arrow = |next| {
            metrics
                .panel_button(kit, if next { &CHEVRON_DOWN } else { &CHEVRON_UP })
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
                .panel_button(kit, if accept { &CHECK } else { &CLOSE })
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
                    .panel_button(kit, &CLOSE)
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
        let lines = measure_line_metrics_with(
            reason,
            kit.ty.ui,
            Some(inner),
            RichLayoutOptions::default().wrap_anywhere(),
        );
        let chrome = line + 2. * (padding.1 + 1.);
        let body = lines.last().map_or(0., |row| row.block_max.ceil());
        // The Markdown preview has an unbounded card in its own scrolling document.
        let limit = if limit.is_finite() && let Some(fifth) = lines.get(4) {
            limit.min(chrome + fifth.block_max.ceil())
        } else {
            limit
        };
        let height = (chrome + body).max(line * 3.).min(limit);
        let reason = text(reason.to_owned())
            .font(kit.ty.ui)
            .color(kit.c.text_base)
            .w_full()
            .wrap_anywhere();
        let content = col().key("proposal-reason").w_full();
        let content = if chrome + body > height {
            content
                .grow(1.)
                .min_h(0.)
                .scroll(ScrollSpec::default())
                .child(reason)
                .scroll_bar(kit)
        } else {
            content.child(reason)
        };
        let content = col().w_full().h(height - line - 2.).px(padding.0).py(padding.1).child(content);
        let panel = col()
            .key("floating-review")
            .size(width, height)
            .radius(11.)
            .border(1., kit.c.border_muted)
            .clip_rounded(11.)
            .fill(kit.c.layer_02)
            .child(header)
            .child(content);
        // Keep the drop shadow outside the clip and behind an opaque surface.
        let frame = col().size(width, height).radius(11.).fill(kit.c.layer_01).child(panel);
        (
            col()
                .w_full()
                .items_end()
                .child(kit.elevate(frame, &kit.elevation.floating)),
            height,
        )
    }
}
