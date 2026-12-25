use std::{mem::take, path::MAIN_SEPARATOR};

use blake3::hash;
use owner::valid_path;
use unicode_segmentation::GraphemeCursor;

use super::*;

// Reverse accepted edits in a scratch string only. This verifies the entire
// draft without storing another manuscript snapshot or uploading it on resume.
pub(super) fn pending(review: PartialReview, text: &str) -> Option<Vec<Suggestion>> {
    let PartialReview { mut changes, decisions, originals, digest } = review;
    if changes.len() != decisions.len() || changes.len() > 100 {
        return None;
    }
    let mut originals = originals.into_iter();
    let mut accepted = Vec::new();
    for (item, change) in changes.iter_mut().enumerate() {
        change.item = item;
        if decisions[item] == Some(true) {
            for (range, after) in &change.edits {
                let before = originals.next()?;
                if before.len() != range.len() || accepted.len() >= 100 {
                    return None;
                }
                accepted.push((range.clone(), before, after));
            }
        }
    }
    if originals.next().is_some() {
        return None;
    }
    accepted.sort_by_key(|(r, _, _)| r.start);
    let mut base = String::new();
    let mut cursor = 0usize;
    let mut shifts = Vec::new();
    for (range, before, after) in accepted {
        let start = cursor.checked_add(range.start.checked_sub(base.len())?)?;
        base.push_str(text.get(cursor..start)?);
        if !text.get(start..)?.starts_with(after) {
            return None;
        }
        base.push_str(&before);
        cursor = start + after.len();
        shifts.push((range.end, cursor as isize - base.len() as isize));
    }
    base.push_str(text.get(cursor..)?);
    if hash(base.as_bytes()).to_string() != digest {
        return None;
    }
    validate(&base, &changes).ok()?;
    changes.retain(|c| decisions[c.item].is_none());
    for (range, _) in changes.iter_mut().flat_map(|c| &mut c.edits) {
        if let Some((_, shift)) = shifts.iter().rev().find(|(end, _)| *end <= range.start) {
            range.start = range.start.checked_add_signed(*shift)?;
            range.end = range.end.checked_add_signed(*shift)?;
        }
    }
    validate(text, &changes).ok()?;
    Some(changes)
}

fn validate(text: &str, changes: &[Suggestion]) -> Result<()> {
    let mut ranges = Vec::new();
    for change in changes {
        if change.edits.is_empty() {
            return Err(Error::other("Empty proposal"));
        }
        for (range, _) in &change.edits {
            if ranges.len() >= 100
                || text.get(range.clone()).is_none()
                || [range.start, range.end].into_iter().any(|at| {
                    GraphemeCursor::new(at, text.len(), true).is_boundary(text, 0) != Ok(true)
                })
            {
                return Err(Error::other("Invalid edit range"));
            }
            ranges.push(range);
        }
    }
    ranges.sort_by_key(|r| r.start);
    if ranges
        .array_windows()
        .any(|[a, b]| a.end > b.start || a.start == b.start)
    {
        return Err(Error::other("Overlapping edits"));
    }
    Ok(())
}

impl Session {
    pub(in crate::editor::remote) fn present_manuscript(&mut self) -> bool {
        let Some(ed) = self.tabs.get(self.panes.active()) else { return false };
        if !ed.mode().is_editing() || self.network.proposal.is_some() {
            return false;
        }
        let Some(index) = self.network.conversations.iter().position(|c| {
            c.waiting.is_some()
                && c.target == *self.workspace_id()
                && ed.persistent_document_id() == Some(&c.document)
        }) else {
            return match self.present_project_file() {
                Ok(shown) => shown,
                Err(e) => {
                    self.active().msg = format!("Ed: {e}");
                    true
                }
            };
        };
        let (turn, changes) = self.network.conversations[index].waiting.take().unwrap();
        let origin = turn.path.clone();
        if let Err(err) = self.offer_manuscript(turn, origin, changes) {
            self.active().msg = format!("Ed: {err}");
        }
        true
    }

    // Never open a path supplied by a peer, switch tabs or save on behalf of Ed.
    fn present_project_file(&mut self) -> Result<bool> {
        if !self.network.conversations.iter().any(|c| c.project.is_some()) {
            return Ok(false);
        }
        let target = self.workspace_id().clone();
        let ed = self.active();
        let path = match (&target, &ed.context.remote) {
            (Remote { .. }, Some(b)) if b.workspace == target => b.path.clone(),
            (WorkspaceId::Project(root), None) => {
                let Ok(relative) = ed.path.strip_prefix(root) else {
                    return Ok(false);
                };
                let Some(name) = relative.to_str() else {
                    return Ok(false);
                };
                name.replace(MAIN_SEPARATOR, "/")
            }
            _ => return Ok(false),
        };
        let Some(document) = ed.persistent_document_id().map(str::to_owned) else {
            return Ok(false);
        };
        let Some((project, i)) = self
            .network
            .conversations
            .iter_mut()
            .filter(|c| c.target == target)
            .filter_map(|c| c.project.as_mut())
            .find_map(|p| p.files.iter().position(|f| f.path == path).map(|i| (p, i)))
        else {
            return Ok(false);
        };
        let file = project.files.remove(i);
        let (id, origin, sidebar) = (project.turn, project.origin.clone(), project.sidebar);
        let ed = self.active();
        let change = checked(file, ed.buffer.text())?;
        let turn = Stream {
            id,
            path,
            target,
            document,
            local_path: ed.path.clone(),
            original: ed.buffer.snapshot(),
            prompt: String::new(),
            reply: format!("Ed · {origin}"),
            sidebar,
            allow_project: false,
        };
        self.offer_manuscript(turn, origin, vec![change])?;
        Ok(true)
    }

    fn offer_manuscript(
        &mut self,
        mut turn: Stream,
        origin: String,
        changes: Vec<Suggestion>,
    ) -> Result<()> {
        let ed = self.active();
        if ed.path != turn.local_path
            || ed.context.remote.as_ref().is_some_and(|b| b.path != turn.path)
        {
            ed.msg = "Manuscript moved; review skipped".into();
            return Ok(());
        }
        if ed.buffer.text() != *turn.original {
            return Err(Error::other("Document changed; use :ask /resume for the reply"));
        }
        if !changes.is_empty() {
            validate(&turn.original, &changes)?;
            let form = ReviewBatch::open(changes.iter().map(|c| (c.item, true)))?;
            for (i, change) in changes.iter().enumerate() {
                let _ = write!(turn.reply, "\n\n{}. {}", i + 1, change.reason);
                for (r, after) in &change.edits {
                    let _ = write!(turn.reply, "\n- {}\n+ {after}", &turn.original[r.clone()]);
                }
            }
            let approval = Approval {
                turn: turn.id,
                origin,
                workspace: turn.target.clone(),
                path: turn.path.clone(),
                original: turn.original,
            };
            self.network.proposal = Some(Proposal {
                target: turn.target,
                document: turn.document,
                path: turn.path,
                revision: self.active().current_revision(),
                action: ProposalAction::Edit(Box::new(Batch { approval, changes, next: 0, form })),
            });
        }
        self.active().msg.clear();
        if !turn.sidebar {
            self.show_review(&turn.reply);
        }
        Ok(())
    }

    pub fn take_manuscript_review(&mut self) -> Option<(Approval, Vec<Suggestion>, ReviewBatch)> {
        let proposal = self.network.proposal.as_ref()?;
        if !matches!(proposal.action, ProposalAction::Edit(_)) {
            return None;
        }
        if self.workspace_id() != &proposal.target
            || self.tabs.get(self.panes.active())?.persistent_document_id()
                != Some(&proposal.document)
        {
            return None;
        }
        let p = self.network.proposal.take()?;
        let ProposalAction::Edit(batch) = p.action else { unreachable!() };
        if self.active().current_revision() != p.revision || !batch.approval.current(self) {
            return None;
        }
        self.active().close_picker();
        Some((batch.approval, batch.changes, batch.form))
    }

    pub fn manuscript_decision(&mut self, turn: &str, path: &str, item: usize, accepted: bool) {
        let feedback = Feedback {
            target: self.workspace_id().clone(),
            turn: turn.into(),
            path: path.into(),
            item,
            accepted,
        };
        if let Some(call) = feedback.call() {
            self.operations.feedback.push(feedback);
            if self.network.projects.iter().any(|p| p.id == call.target) {
                self.network.queue.push_back(call);
            } else {
                self.network.unconfirmed.push(call);
                self.active().msg = "Decision kept until reconnect".into();
            }
            return;
        }
        let args = feedback.arguments();
        let message = take(&mut self.active().msg);
        let local = match self.workspace_id() {
            WorkspaceId::Project(root) if valid_path(path) => root.join(path),
            _ => self.active().path.clone(),
        };
        self.active().msg = match self.request_at(feedback.target, Op::Ed, args, local) {
            Ok(()) => message,
            Err(_) => "Decision applied locally; Ed history unavailable".into(),
        };
    }

    pub(in crate::editor::remote) fn answer_manuscript(
        &mut self,
        mut proposal: Proposal,
        command: Builtin,
    ) -> Result<()> {
        let ProposalAction::Edit(mut batch) = proposal.action else { unreachable!() };
        if command == Builtin::Cancel {
            return batch.form.cancel();
        }
        if !batch.approval.current(self) {
            return Err(Error::other("Document changed; review again"));
        }
        let accepted = command == Builtin::Accept;
        let item = batch.next;
        let original = batch.changes[item].item;
        batch
            .form
            .decide(original, accepted, batch.changes[item..].iter().map(|c| c.item))?;
        batch.next += 1;
        if accepted {
            let (past, pending) = batch.changes.split_at_mut(batch.next);
            let edits = &mut past[item].edits;
            edits.sort_by_key(|(r, _)| r.start);
            // Release the checked snapshot so the buffer can edit in place. record()
            // captures the new draft before the next decision.
            batch.approval.original = Arc::default();
            self.active().apply_manuscript_edits(edits);
            // Rebase right to left so each comparison uses the original coordinates.
            for (range, after) in edits.iter().rev() {
                let shift = after.len() as isize - range.len() as isize;
                for (r, _) in pending.iter_mut().flat_map(|c| &mut c.edits) {
                    if r.start >= range.end {
                        r.start = r.start.saturating_add_signed(shift);
                        r.end = r.end.saturating_add_signed(shift);
                    }
                }
            }
            proposal.revision = self.active().current_revision();
        }
        batch.approval.record(self, original, accepted);
        if let Some(change) = batch.changes.get(batch.next) {
            let mut display = format!("{}. {}", batch.next + 1, change.reason);
            for (r, after) in &change.edits {
                let _ =
                    write!(display, "\n- {}\n+ {after}", &self.active().buffer.text()[r.clone()]);
            }
            self.show_review(&display);
            proposal.action = ProposalAction::Edit(batch);
            self.network.proposal = Some(proposal);
        }
        Ok(())
    }
}
