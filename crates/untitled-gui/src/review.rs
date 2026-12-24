mod project;

#[cfg(feature = "textlint")]
use std::thread::spawn;
use std::{
    borrow::Cow,
    fmt::Write as _,
    io::{ErrorKind, Result},
    ops::Range,
};

pub use project::ProjectReview;
use rune::{
    El, ScrollSpec, Span, Tx, col,
    color::Color,
    row, text,
    text::{RichLayoutOptions, measure_line_metrics_with},
};
use rune_kit::{Kit, ScrollBar, SidebarHeader};
#[cfg(feature = "textlint")]
use tokio::runtime::Builder;
use unicode_segmentation::UnicodeSegmentation;
use untitled_assistant::ed::decide_review;
pub(crate) use untitled_assistant::ed::{Review, ReviewForm};
use untitled_core::editor::{Editor, named::GuiCommand};
use untitled_review::{ChangeSet, Fix, Status, changes};
use untitled_store::chat::Decision;
use untitled_workspace::ReviewBatch;

#[cfg(feature = "textlint")]
use crate::textlint::lint;
use crate::{
    Mode, Workspace,
    icons::{CHECK, CHEVRON_DOWN, CHEVRON_UP, CLOSE},
    view::Metrics,
};

pub(crate) fn open_form(review: &mut Review) -> Result<()> {
    if review.batch.is_none() && review.pending_count() != 0 {
        let form = ReviewBatch::open(review.pending_items())?;
        review.batch = Some(ReviewForm { batch: form, manuscript: None });
    }
    Ok(())
}

fn answer(review: &mut Review, accept: bool) -> Result<()> {
    let item = review.active_id().ok_or(ErrorKind::InvalidInput)?;
    open_form(review)?;
    let mut form = review.batch.take().unwrap();
    let result = form
        .batch
        .decide(item, accept, review.pending_items().map(|(id, _)| id));
    if result.is_err() {
        form.batch = ReviewBatch::open(review.pending_items())?;
    }
    review.batch = Some(form);
    result
}

fn cancel_form(review: &mut Review) {
    if let Some(form) = review.batch.take() {
        // Closing the private session also discards the request if delivery fails.
        let _ = form.batch.cancel();
    }
}

pub(super) fn manuscript(review: &Review) -> bool {
    review.batch.as_ref().is_some_and(|form| form.manuscript.is_some())
}

impl Workspace {
    pub(super) fn attach_manuscript_review(&mut self) {
        let session = self.session.get_mut();
        let Some((approval, changes, batch)) = session.take_manuscript_review() else {
            return;
        };
        let ed = session.active();
        let id = ed.buffer.document_id().clone();
        let reviews = self.reviews.get_mut();
        if reviews.get(&id).is_some_and(Review::busy) {
            let _ = batch.cancel();
            ed.msg = "Finish the current review and ask again".into();
            return;
        }
        let items = changes
            .into_iter()
            .map(|change| {
                (change.item, ChangeSet { reason: change.reason, edits: change.edits }.into())
            })
            .collect();
        let mut review = Review::indexed_proposal(&mut ed.buffer, items, None);
        review.batch = Some(ReviewForm { batch, manuscript: Some(approval) });
        review.step(true, |range| ed.set_external_selection(range));
        reviews.insert(id, review);
    }

    pub(super) fn accept_manuscript_batch(&mut self) {
        let id = self.session.get_mut().active().buffer.document_id().clone();
        let mut previous = usize::MAX;
        while let Some(review) = self.reviews.get_mut().get_mut(&id).filter(|r| manuscript(r)) {
            let remaining = review.pending_count();
            if remaining == 0 || remaining >= previous {
                break;
            }
            previous = remaining;
            review.visible = true;
            review.select_pending();
            self.decide_review(true);
        }
    }

    pub fn decide_review(&mut self, accept: bool) {
        let session = self.session.get_mut();
        let id = session.active().buffer.document_id();
        let Some(review) = self.reviews.get_mut().get_mut(id) else {
            return;
        };
        if let Some(approval) = review.batch.as_ref().and_then(|form| form.manuscript.as_ref())
            && !approval.current(session)
        {
            session.active().msg = "Document changed; cancel and review again".into();
            return;
        }
        let Some(marker) = review.active_marker() else {
            return;
        };
        if accept && review.preview().fixes.is_empty() {
            return;
        }
        let mut project =
            ProjectReview::for_review(review, &mut self.project_reviews, &mut self.project_lint);
        if let Some(project) = project.as_deref_mut()
            && !project.check_active(session, review)
        {
            project.step(session, self.reviews.get_mut(), true);
            return;
        }
        let ed = session.active();
        if let Err(err) = answer(review, accept) {
            ed.msg = format!("Review answer failed: {err}");
            return;
        }
        ed.set_mode(Mode::Normal);
        ed.set_external_selection(marker.start..marker.start);
        let Some(decision) = decide_review(review, ed, accept) else {
            review.batch = None;
            ed.msg = "Change no longer applies. Check the document.".into();
            return;
        };
        if let Some((thread, position)) = review.context
            && !self.chat.record(Decision {
                thread,
                position,
                item: decision.item,
                accepted: decision.accepted,
            })
        {
            ed.msg = "Review decision not saved. Check chat.sqlite.".into();
        }
        if let Some(approval) = review.batch.as_mut().and_then(|form| form.manuscript.as_mut()) {
            approval.record(session, decision.item, decision.accepted);
        }
        if review.pending_count() == 0 {
            review.visible = false;
            review.batch = None;
        }
        if let Some(project) = project
            && review.active_marker().is_none()
        {
            project.step(session, self.reviews.get_mut(), true);
        } else if review.visible && review.active_marker().is_none() {
            review.step(true, |range| session.active().set_external_selection(range));
        }
    }

    pub fn review_command(&mut self, cmd: GuiCommand) {
        match cmd {
            GuiCommand::CancelReview => self.cancel_review(),
            #[cfg(feature = "textlint")]
            GuiCommand::Lint => self.start_lint(),
            #[cfg(feature = "textlint")]
            GuiCommand::LintProject => self.start_project_lint(),
            #[cfg(feature = "textlint")]
            GuiCommand::StopLint => {
                self.lint_run = None;
                self.project_lint = None;
                let reviews = self.reviews.get_mut();
                for ed in &self.session.get_mut().tabs {
                    let id = ed.buffer.document_id();
                    if let Some(review) = reviews.get_mut(id)
                        && review.context.is_none()
                        && !manuscript(review)
                    {
                        cancel_form(review);
                        reviews.remove(id);
                    }
                }
                self.session.get_mut().active().msg = "Lint stopped".into();
            }
            #[cfg(not(feature = "textlint"))]
            GuiCommand::Lint | GuiCommand::LintProject | GuiCommand::StopLint => {
                self.session.get_mut().active().msg =
                    "Lint requires a build with the textlint feature".into();
            }
            GuiCommand::ToggleReview | GuiCommand::NextReview | GuiCommand::PreviousReview => {
                let id = self.session.get_mut().active().buffer.document_id().clone();
                let forward = cmd == GuiCommand::NextReview;
                if cmd != GuiCommand::ToggleReview
                    && !self.reviews.get_mut().get(&id).is_some_and(Review::busy)
                {
                    if let Some(message) = self.pending_chat_review() {
                        self.visit_project_review(message, None, forward);
                        return;
                    }
                    if let Some(project) = &mut self.project_lint
                        && project.pending(self.reviews.get_mut())
                    {
                        project.visit(
                            self.session.get_mut(),
                            self.reviews.get_mut(),
                            None,
                            forward,
                        );
                        if self.terminal.get_mut().visible() {
                            self.toggle_terminal();
                        }
                        return;
                    }
                }
                let session = self.session.get_mut();
                let reviews = self.reviews.get_mut();
                if let Some(review) = reviews.get_mut(&id) {
                    let terminal = self.terminal.get_mut().visible();
                    if cmd == GuiCommand::ToggleReview {
                        review.visible = terminal || !review.visible;
                    } else if let Some(project) = ProjectReview::for_review(
                        review,
                        &mut self.project_reviews,
                        &mut self.project_lint,
                    ) {
                        project.check_active(session, review);
                        project.step(session, reviews, forward);
                    } else {
                        review
                            .step(forward, |range| session.active().set_external_selection(range));
                    }
                    if terminal {
                        self.toggle_terminal();
                    }
                } else {
                    session.active().msg = "No review for this document".into();
                }
            }
            _ => unreachable!(),
        }
    }

    #[cfg(feature = "textlint")]
    fn start_lint(&mut self) {
        let editor = self.session.get_mut().active();
        if let Some(review) = self.reviews.get_mut().get(editor.buffer.document_id())
            && (review.context.is_some() || manuscript(review))
            && review.busy()
        {
            editor.msg = "Finish reviewing Ed’s proposals before running :lint".into();
            return;
        }
        let text = editor.buffer.text().to_owned();
        let review = Review::start(&mut editor.buffer);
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
            if token.strong_count() == 0 {
                return;
            }
            let (text, result) =
                Builder::new_current_thread().build().unwrap().block_on(lint(text));
            handle.update(move |s, tx| {
                if let Some(review) =
                    s.reviews.get_mut().values_mut().find(|r| r.token().ptr_eq(&token))
                    && let Some(editor) =
                        s.session.get_mut().tabs.iter_mut().find(|e| review.owns(&e.buffer))
                {
                    review.finish(&mut editor.buffer, &text, result);
                    if let Err(err) = open_form(review) {
                        editor.msg = format!("Cannot open review: {err}");
                    }
                    if review.visible
                        && editor.mode() == Mode::Normal
                        && editor.external_selection() == selection
                        && s.preedit.is_empty()
                        && !editor.has_japanese_preedit()
                    {
                        review.step(true, |range| editor.set_external_selection(range));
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
    format!("{body}{}", "¶".repeat(breaks)).into()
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
    blocks: Vec<ChangeBlock>,
}

impl SourceDiff {
    pub fn prepare(&mut self, fix: &Fix, kit: &Kit, original: Option<usize>) -> Vec<usize> {
        let (red, green) = change_colors(kit);
        let after = preview_text(&fix.after);
        let before = preview_text(&fix.before);
        let (removed, added) = changes(&before, &after);
        let mut bytes = Vec::new();
        if let Some(start) = original {
            if matches!(before, Cow::Borrowed(_)) {
                bytes.extend(removed.into_iter().map(|r| start + r.start));
            } else {
                // A trailing ¶ can differ in byte length from the original line ending.
                let mut removed = removed.into_iter().peekable();
                let offsets = before.grapheme_indices(true).zip(fix.before.grapheme_indices(true));
                for ((at, _), (byte, _)) in offsets {
                    if removed.next_if(|r| r.start == at).is_some() {
                        bytes.push(start + byte);
                    }
                }
            }
        } else {
            self.push(before, red, removed);
        }
        self.push(after, green, added);
        bytes
    }

    fn push(&mut self, value: Cow<'_, str>, color: Color, ranges: Vec<Range<usize>>) {
        if !value.is_empty() {
            let spans = ranges
                .into_iter()
                .map(|r| Span::new(r.start, r.end).bg(color.alpha(0.16), 0.))
                .collect();
            self.blocks
                .push(ChangeBlock { value: value.into_owned(), color, spans });
        }
    }

    pub fn editor_rows(&self, m: Metrics, width: f32) -> usize {
        let inner = (width - 2. * DIFF_PADDING).max(1.);
        let mut rows = 0;
        for block in &self.blocks {
            rows += measure_line_metrics_with(
                &block.value,
                m.grid_font(m.mono()).lh(m.line),
                Some(inner),
                RichLayoutOptions::default().wrap_anywhere(),
            )
            .len();
        }
        rows
    }

    pub fn render(self, m: Metrics, editor: bool) -> El {
        let ink = Color::srgb(m.theme["ui.text"].fg.unwrap());
        let mut font = m.grid_font(m.mono());
        let mut blocks = col().key("source-changes").w_full();
        if editor {
            font = font.lh(m.line);
        } else {
            blocks = blocks.gap(DIFF_GAP);
        }
        for block in self.blocks {
            let mut frame = change_frame(block.color);
            if editor {
                frame = frame.py(0.);
            }
            blocks = blocks.child(
                frame.child(
                    text(block.value)
                        .spans(block.spans)
                        .w_full()
                        .wrap_anywhere()
                        .font(font)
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
    for fix in review.preview().fixes {
        diff.prepare(fix, kit, None);
    }
    diff.render(m, false)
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
        let mut title =
            if self.context.is_some() || manuscript(self) { "Review" } else { "Lint" }.to_owned();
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
        let header =
            metrics.flat_header(kit, SidebarHeader::new(title).action(actions), kit.c.layer_01);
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
        let limit = if limit.is_finite()
            && let Some(fifth) = lines.get(4)
        {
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
        let content = col()
            .w_full()
            .h(height - line - 2.)
            .px(padding.0)
            .py(padding.1)
            .child(content);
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
        let frame = col()
            .size(width, height)
            .radius(11.)
            .fill(kit.c.layer_01)
            .child(panel);
        (
            col()
                .w_full()
                .items_end()
                .child(kit.elevate(frame, &kit.elevation.floating)),
            height,
        )
    }
}
