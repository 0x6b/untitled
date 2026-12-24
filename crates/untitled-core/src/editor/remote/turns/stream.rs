use std::mem::take;

use owner::valid_path;
use review::pending;

use super::*;

impl Session {
    fn finish_sidebar_lookup(
        &mut self,
        target: &WorkspaceId,
        ed: &Ed,
        result: Result<EdReply>,
    ) -> bool {
        if self
            .network
            .sidebar_lookup
            .as_ref()
            .is_some_and(|(id, _)| ed.turn == id.to_string())
        {
            let (_, tx) = self.network.sidebar_lookup.take().unwrap();
            let result = match result {
                Ok(EdReply::Page(rows))
                    if rows.is_empty() && matches!(ed.request, EdRequest::Skills) =>
                {
                    Ok(EdReply::Skills(Vec::new()))
                }
                other => other,
            };
            return target == self.workspace_id()
                && self
                    .tabs
                    .get(self.panes.active())
                    .and_then(|e| e.context.remote.as_ref())
                    .is_some_and(|b| b.workspace == *target && ed.file.path == b.path)
                && tx.send(result).is_ok();
        }
        false
    }

    fn defer_manuscript(&mut self, mut call: Call) {
        // Losing the initial reply must never start a second model request.
        if let Args::Ed(ed) = &mut call.args
            && matches!(ed.request, EdRequest::Start { .. } | EdRequest::Side { .. })
        {
            ed.request = EdRequest::Read { offset: 0 };
        }
        self.network.unconfirmed.push(call);
        self.active().msg = "Waiting for Ed to reconnect".into();
    }

    pub(in crate::editor::remote) fn finish_manuscript(
        &mut self,
        call: Call,
        result: Result<EdReply>,
    ) -> bool {
        let Some(ed) = call.args.ed() else { return false };
        if matches!(
            ed.request,
            EdRequest::Skills
                | EdRequest::Browse { .. }
                | EdRequest::Suggest { .. }
                | EdRequest::Rename { .. }
        ) {
            return self.finish_sidebar_lookup(&call.target, ed, result);
        }
        let confirmation = matches!(ed.request, EdRequest::Decide { .. } | EdRequest::Stop);
        if !confirmation
            && !self
                .network
                .turn
                .as_ref()
                .is_some_and(|t| ed.turn == t.id.to_string())
        {
            return false;
        }
        if matches!(call.target, Remote { .. })
            && result.as_ref().is_err_and(connection_interrupted)
            && (matches!(ed.request, EdRequest::Decide { .. })
                || self.network.unconfirmed.len() < 128)
        {
            self.defer_manuscript(call);
            return true;
        }
        if confirmation {
            if let EdRequest::Decide { item, .. } = ed.request {
                self.operations
                    .feedback
                    .retain(|f| f.target != call.target || ed.turn != f.turn || item != f.item);
            }
            if let Err(e) = result {
                self.active().msg = format!("Ed confirmation failed: {e}");
            }
            return true;
        }
        let foreground = self.manuscript_running();
        let turn = self.network.turn.take().unwrap();
        let update = result.and_then(|reply| match reply {
            EdReply::Update(update) => Ok(*update),
            _ => Err(Error::other("Invalid Ed update")),
        });
        if let Err(e) = update.and_then(|update| self.update_manuscript(turn, update, foreground))
            && foreground
        {
            self.active().msg = format!("Ed: {e}");
        }
        true
    }

    fn update_manuscript(
        &mut self,
        mut turn: Stream,
        update: Update,
        foreground: bool,
    ) -> Result<()> {
        if turn.reply.len() + update.delta.len() > 2 * 1024 * 1024 {
            return Err(Error::other("Ed response too large"));
        }
        turn.reply.push_str(&update.delta);
        if !update.done {
            let args = ed_args(
                &turn.target,
                &turn.path,
                turn.id.to_string(),
                EdRequest::Read { offset: turn.reply.len() },
            );
            if let Remote { peer, .. } = &turn.target {
                self.network.queue.push_back(Call {
                    target: turn.target.clone(),
                    ..Call::background_for(peer, Op::Ed, args)
                });
            } else {
                self.request_at(turn.target.clone(), Op::Ed, args, turn.local_path.clone())?;
            }
            if foreground {
                let tail: String = turn
                    .reply
                    .chars()
                    .rev()
                    .take(100)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                self.active().msg = format!("Ed: {}…", tail.replace(char::is_control, " "));
            }
            self.network.turn = Some(turn);
            return Ok(());
        }
        let Some(c) = self
            .network
            .conversations
            .iter_mut()
            .find(|c| c.target == turn.target && c.document == turn.document)
        else {
            return Ok(());
        };
        c.finish(turn, update)?;
        self.present_manuscript();
        Ok(())
    }
}

impl Conversation {
    fn finish(&mut self, mut turn: Stream, update: Update) -> Result<()> {
        if let Some(hits) = update.history {
            turn.reply = if hits.is_empty() {
                "No matching conversations"
            } else {
                "Open an answer with /resume THREAD:POSITION"
            }
            .into();
            for (thread, position, q, a) in hits.iter().take(20) {
                let _ = write!(
                    turn.reply,
                    "\n\n{thread}:{position} · {}\n{}",
                    q.replace(char::is_control, " "),
                    a.replace(char::is_control, " ")
                );
            }
            if hits.len() > 20 {
                turn.reply.push_str("\n\nMore: /history PAGE [query]");
            }
        } else {
            self.fresh = false;
            self.thread = update.thread;
            self.parent = update.parent;
            if self.parent.is_some() {
                turn.reply
                    .push_str("\n\nBTW · /back to return to the main conversation");
            }
            self.project = None;
        }
        let mut files = update.files.unwrap_or_default();
        let changes = update.changes.unwrap_or_default();
        let changes = if !files.is_empty() {
            if !turn.allow_project
                || !matches!(turn.target, Remote { .. } | WorkspaceId::Project(_))
                || !valid_path(&turn.path)
                || !changes.is_empty()
                || update.partial.is_some()
                || files.len() > 100
                || files.iter().map(|f| f.change.edits.len()).sum::<usize>() > 100
                || files.iter().enumerate().any(|(i, f)| {
                    !valid_path(&f.path)
                        || f.item >= 100
                        || f.change.edits.is_empty()
                        || files[..i].iter().any(|p| p.path == f.path || p.item == f.item)
                })
            {
                return Err(Error::other("Invalid project proposals"));
            }
            turn.reply
                .push_str("\n\nReview each file separately. Open a file to review its changes:");
            for file in &files {
                let _ = write!(turn.reply, "\n- {}", file.path);
            }
            let mut active = vec![];
            if let Some(i) = files.iter().position(|f| f.path == turn.path) {
                match checked(files.remove(i), &turn.original) {
                    Ok(change) => active.push(change),
                    Err(e) => {
                        let _ = write!(turn.reply, "\n{}: {e}", turn.path);
                    }
                }
            }
            self.project = (!files.is_empty()).then(|| ProjectReview {
                turn: turn.id,
                origin: turn.path.clone(),
                sidebar: turn.sidebar,
                files,
            });
            active
        } else if let Some(partial) = update.partial {
            pending(partial, &turn.original).unwrap_or_else(|| {
                turn.reply
                    .push_str("\n\nDraft differs from the reviewed text; proposals not reopened.");
                Vec::new()
            })
        } else {
            changes
                .into_iter()
                .enumerate()
                .map(|(item, mut c)| {
                    c.item = item;
                    c
                })
                .collect()
        };
        if let Some(previous) = update.previous {
            self.messages = previous;
        }
        self.messages.drain(..self.messages.len().saturating_sub(15));
        self.messages
            .push((update.prompt.unwrap_or_else(|| take(&mut turn.prompt)), turn.reply.clone()));
        self.waiting = Some((turn, changes));
        Ok(())
    }
}
