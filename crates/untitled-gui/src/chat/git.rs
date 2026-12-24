use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, Sender, TryRecvError},
};

use ed::{Receipt, ToolResult};
use rune_kit::{Button, ControlSize};
use untitled_core::editor::{DocumentId, remote::OwnerReview};
use untitled_vcs::{Error, Identity, Requirement, Review, review};

use super::*;
use crate::{ed::stop, review::change_colors};

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Message,
    Fetching,
    Owner,
    Save,
    Waiting,
    Review,
}

// Keep the commit message separate from the conversation draft and chat store.
pub(crate) struct Commit {
    document: DocumentId,
    path: PathBuf,
    reply: Option<Sender<ToolResult<Receipt>>>,
    proposal: Option<Review>,
    step: Step,
    message: Option<Box<Editor>>,
    pending: Option<Receiver<io::Result<OwnerReview>>>,
    owner: Option<OwnerReview>,
    initial: String,
}

impl Commit {
    pub(super) fn remote(&self) -> bool {
        matches!(self.step, Step::Message | Step::Fetching | Step::Owner)
    }

    pub(super) fn manual(session: &mut Session, message: &str) -> io::Result<Self> {
        if !matches!(session.workspace_id(), WorkspaceId::Remote { .. }) {
            let mut card = Self::start(session.active(), None).map_err(io::Error::other)?;
            if card.step == Step::Save {
                card.initial = message.into();
            } else if !message.is_empty() {
                card.suggest(message);
            }
            return Ok(card);
        }
        let ed = session.active();
        let path = ed
            .remote_file_path()
            .ok_or_else(|| io::Error::other("No remote manuscript"))?;
        let mut input = Box::<Editor>::default();
        input.set_mode(Mode::Files);
        input.prompt_replace(0..0, message);
        let mut card = Self {
            document: ed.buffer.document_id().clone(),
            path: path.into(),
            reply: None,
            proposal: None,
            step: Step::Message,
            message: Some(input),
            pending: None,
            owner: None,
            initial: String::new(),
        };
        if !message.is_empty() {
            card.fetch(session)?;
        }
        Ok(card)
    }

    fn fetch(&mut self, session: &mut Session) -> io::Result<()> {
        let ed = session.active();
        if ed.buffer.document_id() != &self.document || ed.remote_file_path() != self.path.to_str()
        {
            return Err(io::Error::other("Manuscript changed; review again"));
        }
        self.pending = Some(session.owner_review(&self.input().unwrap().cmd)?);
        self.message = None;
        self.step = Step::Fetching;
        Ok(())
    }

    pub(super) fn receive_owner(&mut self) -> io::Result<()> {
        let Some(rx) = &self.pending else { return Ok(()) };
        match rx.try_recv() {
            Ok(reply) => self.owner = Some(reply?),
            Err(TryRecvError::Empty) => return Ok(()),
            Err(_) => return Err(io::Error::other("Owner unavailable")),
        }
        self.pending = None;
        self.step = Step::Owner;
        Ok(())
    }

    pub fn start(
        editor: &Editor,
        reply: Option<Sender<ToolResult<Receipt>>>,
    ) -> Result<Self, Error> {
        if editor.path.as_os_str().is_empty() {
            return Err(Error::NotFile);
        }
        let mut commit = Self {
            document: editor.buffer.document_id().clone(),
            path: editor.path.clone(),
            reply,
            proposal: None,
            step: Step::Save,
            message: None,
            pending: None,
            owner: None,
            initial: String::new(),
        };
        if !editor.buffer.is_dirty() {
            commit.preview(editor)?;
        }
        Ok(commit)
    }

    fn preview(&mut self, editor: &Editor) -> Result<(), Error> {
        let proposal = review(&self.path, editor.buffer.is_dirty())?;
        if !proposal.matches_text(editor.buffer.text()) {
            return Err(Error::Changed);
        }
        if let Some(reply) = self.reply.take() {
            reply
                .send(Ok(Receipt::Diff(proposal.diff().to_owned())))
                .map_err(|_| Error::Changed)?;
            self.proposal = Some(proposal);
            self.step = Step::Waiting;
        } else {
            self.proposal = Some(proposal);
            let message = take(&mut self.initial);
            self.suggest(&message);
        }
        Ok(())
    }

    pub fn waiting(&self) -> bool {
        self.step == Step::Waiting
    }

    pub fn suggest(&mut self, message: &str) {
        self.step = Step::Review;
        if self.proposal.as_ref().unwrap().ready() || !message.is_empty() {
            let mut input = Box::<Editor>::default();
            input.set_mode(Mode::Files);
            input.prompt_replace(0..0, message);
            self.message = Some(input);
        }
    }

    pub(super) fn input(&self) -> Option<&Editor> {
        self.message.as_deref()
    }
    pub(super) fn input_mut(&mut self) -> Option<&mut Editor> {
        self.message.as_deref_mut()
    }

    pub(super) fn paste(&mut self, value: &str) {
        if let Some(input) = self.input_mut() {
            let at = input.prompt_pos();
            input.prompt_replace(at..at, &value.replace(['\r', '\n'], " "));
        }
    }

    fn advance(&mut self, editor: &mut Editor) -> Result<Option<String>, Error> {
        if self.document != *editor.buffer.document_id() || editor.path != self.path {
            return Err(Error::Changed);
        }
        if self.step == Step::Save {
            // A save must not touch a staged, untracked or conflicted manuscript.
            match review(&self.path, false) {
                Ok(_) | Err(Error::Unchanged) => (),
                Err(error) => return Err(error),
            }
            editor.sync_with_disk(true)?;
            self.preview(editor)?;
            return Ok(None);
        }
        let p = self.proposal.as_ref().unwrap();
        if editor.buffer.is_dirty() || !p.matches_text(editor.buffer.text()) {
            return Err(Error::Changed);
        }
        let message = self.input().ok_or(Error::PreviewOnly)?;
        match p {
            Review::Git(p) => {
                p.record(&self.path, false, &message.cmd)?;
            }
            Review::Jj(p) => p.record(&self.path, &message.cmd)?,
        }
        Ok(Some(format!("Committed {}.", Self::file_count(p))))
    }

    pub(super) fn title(&self) -> &'static str {
        match self.proposal {
            Some(Review::Git(_)) => "Ed · Git",
            Some(Review::Jj(_)) => "Ed · jj",
            None => "Ed · Commit",
        }
    }

    fn file_count(proposal: &Review) -> String {
        let count = match proposal {
            Review::Git(_) => 1,
            Review::Jj(p) => p.files.len(),
        };
        let unit = if count == 1 { "file" } else { "files" };
        format!("{count} {unit}")
    }

    pub(super) fn body(&self, kit: &Kit, body: El, font: f32) -> El {
        let label = |s: String| text(s).w_full().wrap().font(kit.ty.ui).color(kit.c.text_base);
        let mut body = body
            .key("git-preview")
            .gap(6.)
            .scroll(ScrollSpec { stick_bottom: false });
        if let Some(owner) = &self.owner {
            return Self::diff(body, kit, font, &owner.display);
        }
        if matches!(self.step, Step::Message | Step::Fetching) {
            return body.child(label(self.path.display().to_string()));
        }
        let Some(proposal) = &self.proposal else {
            return body
                .child(label(self.path.display().to_string()).font(kit.ty.ui.mono()))
                .child(label("Save the entire file first, including Markdown formatting.".into()));
        };
        let title = format!("Changes · {}", Self::file_count(proposal));
        body = body.child(label(title).font(TextStyle::new(font, 700.)));
        match proposal {
            Review::Jj(p) => {
                if p.files.len() > 1 {
                    body = body.child(label(
                        "Commit includes all listed files. The diff shows only the open file."
                            .into(),
                    ));
                    for path in &p.files {
                        body = body.child(label(path.clone()).font(kit.ty.ui.mono()));
                    }
                }
                if !p.description.is_empty() {
                    body = body.child(label(format!(
                        "Replaces description: {}",
                        p.description.trim_end()
                    )));
                }
                body = body.child(label(format!("Author: {}", p.author)));
                if p.author != p.committer {
                    body = body.child(label(format!("Committer: {}", p.committer)));
                }
                if let Some(reason) = p.preview_only {
                    body = body.child(label(format!("Preview only · {reason}")));
                }
                body = body.child(label(p.path.display().to_string()).font(kit.ty.ui.mono()));
            }
            Review::Git(p) => {
                body = body
                    .child(
                        label(format!(
                            "{} · {}",
                            p.worktree.file_name().unwrap_or_default().to_string_lossy(),
                            p.branch
                        ))
                        .font(TextStyle::new(font, 700.).mono()),
                    )
                    .child(
                        label(format!("{} · since {}", p.path.display(), &p.head.to_string()[..7]))
                            .font(kit.ty.ui.mono()),
                    );
                let identity = |id: &Identity| {
                    format!(
                        "{} <{}>",
                        id.name.as_deref().unwrap_or("name not set"),
                        id.email.as_deref().unwrap_or("email not set")
                    )
                };
                let author = identity(&p.author);
                let committer = identity(&p.committer);
                body = if author == committer {
                    body.child(label(format!("Identity: {author}")))
                } else {
                    body.child(label(format!("Author: {author}")))
                        .child(label(format!("Committer: {committer}")))
                };
                for requirement in &p.preview_only {
                    let reason = match requirement {
                        Requirement::Identity => {
                            "Preview only · Set the missing Git identity in Terminal (F12) with git config user.name or git config user.email, then retry."
                        }
                        Requirement::Signing => "Preview only · signing required",
                        Requirement::Hooks => "Preview only · Git hooks configured",
                        Requirement::AttributesOrConversion => {
                            "Preview only · possible filters or line ending conversion"
                        }
                    };
                    body = body.child(label(reason.into()));
                }
            }
        }
        Self::diff(body, kit, font, proposal.diff())
    }

    fn diff(body: El, kit: &Kit, font: f32, preview: &str) -> El {
        let (removed, added) = change_colors(kit);
        let mut diff = col().w_full().padding(6.).radius(5.).fill(kit.c.layer_02);
        for line in preview.lines() {
            let color = match line.as_bytes().first() {
                Some(b'-') => removed,
                Some(b'+') => added,
                _ => kit.c.text_muted,
            };
            diff = diff.child(
                text(line.to_owned())
                    .font(TextStyle::new(font, 400.).mono())
                    .color(color)
                    .w_full()
                    .wrap(),
            );
        }
        body.child(diff).scroll_bar(kit)
    }

    pub(super) fn footer(&self, kit: &Kit, prompt: Option<El>) -> El {
        let mut footer = col().key("git-footer").gap(5.).w_full().padding(8.);
        let note = |s: String| text(s).font(kit.ty.ui).color(kit.c.text_base).w_full().wrap();
        let mut buttons = row().gap(6.).child(
            Button::new("Cancel")
                .control_size(ControlSize::Small)
                .on_press(|s: &mut Workspace, tx: &mut Tx| {
                    s.cancel_commit();
                    s.changed(tx);
                })
                .build(kit)
                .key("git-cancel"),
        );
        let action = match self.step {
            Step::Message => {
                if let Some(prompt) = prompt {
                    footer = footer.child(note("Message".into())).child(prompt);
                }
                self.input()
                    .is_some_and(|e| !e.cmd.trim().is_empty())
                    .then_some("View diff")
            }
            Step::Fetching => {
                footer = footer.child(note("Waiting for owner…".into()));
                None
            }
            Step::Owner => self
                .owner
                .as_ref()
                .is_some_and(OwnerReview::ready)
                .then_some("Commit"),
            Step::Save => Some("Save and view diff"),
            Step::Waiting => {
                footer = footer.child(note("Ed is reading the diff…".into()));
                None
            }
            Step::Review => {
                let ready = self.proposal.as_ref().unwrap().ready();
                if let Some(prompt) = prompt {
                    let label = if ready { "Message" } else { "Suggested message" };
                    footer = footer.child(note(label.into())).child(prompt);
                }
                (ready && self.input().is_some_and(|e| !e.cmd.trim().is_empty()))
                    .then_some("Commit")
            }
        };
        if let Some(label) = action {
            let step = self.step;
            buttons = buttons.child(
                Button::new(label)
                    .control_size(ControlSize::Small)
                    .on_press(move |s: &mut Workspace, tx: &mut Tx| s.git_step(step, tx))
                    .build(kit)
                    .key(label),
            );
        }
        footer.child(buttons)
    }
}

impl Workspace {
    fn cancel_commit(&mut self) {
        if let Some(side) = &mut self.chat.0 {
            if let Some(owner) = side.chats.active.view.commit.as_mut().and_then(|c| c.owner.take())
                && owner.ready()
            {
                let _ = owner.answer(self.session.get_mut(), false);
            }
            stop(&mut side.chats.active, &mut side.chats.store);
        }
    }

    fn git_step(&mut self, step: Step, tx: &mut Tx) {
        if self.composing() {
            return;
        }
        let Some(side) = &mut self.chat.0 else { return };
        let chat = &mut side.chats.active;
        let Some(commit) = &mut chat.view.commit else { return };
        if commit.step != step || commit.input().is_some_and(Editor::has_japanese_preedit) {
            return;
        }
        if step == Step::Message {
            if let Err(e) = commit.fetch(self.session.get_mut()) {
                chat.notice = e.to_string();
            }
            self.changed(tx);
            return;
        }
        if step == Step::Owner {
            let Some(owner) = commit.owner.take() else { return };
            chat.view.commit = None;
            if let Err(e) = owner.answer(self.session.get_mut(), true) {
                chat.notice = e.to_string();
            }
            self.changed(tx);
            return;
        }
        match commit.advance(self.session.get_mut().active()) {
            Ok(Some(notice)) => {
                chat.view.commit = None;
                chat.notice = notice;
            }
            Ok(None) if commit.waiting() => chat.view.sources.push("VCS diff".into()),
            Ok(None) => (),
            Err(Error::InvalidInput) => chat.notice = Error::InvalidInput.to_string(),
            Err(error) => {
                stop(chat, &mut side.chats.store);
                chat.notice = error.to_string();
            }
        }
        self.changed(tx);
    }

    pub(super) fn git_key(&mut self, key: K, mods: Mods, tx: &mut Tx) {
        let side = self.chat.0.as_mut().unwrap();
        let commit = side.chats.active.view.commit.as_mut().unwrap();
        if let Some(input) = commit.input_mut() {
            input.wrap_cols = side.cols.get();
            if input.japanese_key(key, mods) {
                return;
            }
        }
        match (key, mods) {
            (K::Esc, _) | (K::Char('c'), Mods::CONTROL) => {
                self.cancel_commit();
            }
            (K::Enter, _) if commit.step == Step::Message => self.git_step(Step::Message, tx),
            (K::Char('v'), Mods::CONTROL | Mods::SUPER) => {
                tx.read_clipboard(|s: &mut Workspace, value, _| {
                    if let Some(commit) = s
                        .chat
                        .0
                        .as_mut()
                        .and_then(|side| side.chats.active.view.commit.as_mut())
                    {
                        commit.paste(value.text());
                    }
                });
            }
            (K::Char(c), Mods::NONE | Mods::SHIFT) => commit.paste(&c.to_string()),
            _ => {
                if let Some(input) = commit.input_mut() {
                    input.prompt_key(key, mods);
                }
            }
        }
    }
}
