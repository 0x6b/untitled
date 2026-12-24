use std::sync::mpsc::{Receiver, TryRecvError};

use io::Result;
use untitled_workspace::{EdReply, EdSkill};

use super::*;

pub(super) type Skill = EdSkill;

#[derive(PartialEq)]
enum Lookup {
    History,
    Search(String, bool, Option<i64>),
    Skills,
}

#[derive(Default)]
pub(super) struct Owner {
    binding: Option<(WorkspaceId, String, String)>,
    lookup: Option<Lookup>,
    reply: Option<Receiver<Result<EdReply>>>,
    pub skills: Vec<Skill>,
    positions: HashMap<i64, usize>,
    page: u32,
    more: bool,
}

impl Owner {
    pub fn refresh(&mut self) {
        self.lookup = None;
        self.page = 0;
    }

    pub fn remote(&self) -> bool {
        self.binding.is_some()
    }

    fn binding(session: &Session) -> Option<(WorkspaceId, String, String)> {
        match session.workspace_id() {
            id @ WorkspaceId::Remote { .. } => {
                let ed = session.tabs.get(session.panes.active());
                Some((
                    id.clone(),
                    ed.and_then(Editor::persistent_document_id).unwrap_or_default().into(),
                    ed.and_then(Editor::remote_file_path).unwrap_or_default().into(),
                ))
            }
            _ => None,
        }
    }

    pub fn follow(&mut self, session: &Session) -> bool {
        let binding = Self::binding(session);
        if self.binding == binding {
            return false;
        }
        *self = Self { binding, ..Default::default() };
        true
    }

    pub fn can_rename(&self, session: &Session, id: i64) -> bool {
        self.lookup == Some(Lookup::History)
            && self.reply.is_none()
            && self.positions.contains_key(&id)
            && self.binding == Self::binding(session)
    }

    pub fn rename(&mut self, session: &mut Session, id: i64, title: &str) -> Result<()> {
        if !self.can_rename(session, id) {
            return Err(Error::other("Manuscript changed; reopen history"));
        }
        self.reply = Some(session.rename_manuscript_thread(id, title, self.page)?);
        Ok(())
    }

    pub fn loading(&self) -> bool {
        self.reply.is_some()
    }

    pub fn hint(&self) -> &'static str {
        if self.reply.is_some() {
            "Loading…"
        } else if self.lookup == Some(Lookup::History) {
            if self.more || self.page > 0 {
                "PgUp/PgDn · Enter resume · r rename · R suggest"
            } else {
                "↑↓ select · Enter resume · r rename · R suggest"
            }
        } else if self.more || self.page > 0 {
            "PgUp/PgDn pages · Enter resume"
        } else {
            "↑↓ select · Enter resume"
        }
    }
}

impl Sidebar {
    pub(super) fn owner_page(&mut self, key: K) {
        match key {
            K::PageDown if self.owner.more => self.owner.page += 1,
            K::PageUp if self.owner.page != 0 => self.owner.page -= 1,
            _ => return,
        }
        self.owner.lookup = None;
        self.owner.more = false;
        self.history.close();
    }

    pub(super) fn owner_follow(&mut self, session: &mut Session) {
        self.receive_suggestion();
        let owner = &mut self.owner;
        let input = self.prompt.buffer.text();
        let lookup = match &self.screen {
            Screen::History => Some(Lookup::History),
            Screen::Find(search) if !search.query.is_empty() => {
                let thread = if search.all { None } else { session.manuscript_thread() };
                Some(Lookup::Search(search.query.clone(), search.all, thread))
            }
            Screen::Compose
                if (input.starts_with('$') || input.starts_with("/web $"))
                    && !session.manuscript_aside() =>
            {
                Some(Lookup::Skills)
            }
            _ => None,
        };
        if owner.lookup != lookup {
            if owner.lookup.is_some() {
                owner.page = 0;
            }
            owner.more = false;
            owner.lookup = lookup;
            owner.reply = None;
            let request = match &owner.lookup {
                None => return,
                Some(Lookup::History) => Some(("", owner.page, true)),
                Some(Lookup::Search(query, all, _)) => {
                    if let Screen::Find(search) = &mut self.screen {
                        search.hits.clear();
                        search.selected = 0;
                    }
                    Some((query.as_str(), owner.page, *all))
                }
                Some(Lookup::Skills) => None,
            };
            match session.manuscript_lookup(request) {
                Ok(rx) => owner.reply = Some(rx),
                Err(e) => self.chats.active.notice = e.to_string(),
            }
        }
        let Some(rx) = &owner.reply else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(_) => Err(Error::other("Owner unavailable")),
        };
        owner.reply = None;
        if let Err(e) = result.and_then(|value| self.owner_result(session, value)) {
            self.chats.active.notice = e.to_string();
        }
    }

    fn owner_result(&mut self, session: &Session, value: EdReply) -> Result<()> {
        let owner = &mut self.owner;
        if matches!(owner.lookup, Some(Lookup::Skills)) {
            let EdReply::Skills(skills) = value else {
                return Err(Error::other("Invalid owner skills"));
            };
            owner.skills = skills;
            self.completion = Default::default();
            return Ok(());
        }
        let EdReply::Page(mut rows) = value else {
            return Err(Error::other("Invalid owner history"));
        };
        if rows.len() > 21
            || rows.iter().any(|(id, pos, _, _)| {
                *id <= 0 || *pos <= 0 || !usize::try_from(*pos).is_ok_and(|p| p < usize::MAX)
            })
        {
            return Err(Error::other("Invalid owner history"));
        }
        owner.more = rows.len() > 20;
        rows.truncate(20);
        match &mut self.screen {
            Screen::History => {
                owner.positions.clear();
                let summaries = rows
                    .into_iter()
                    .map(|(id, pos, q, _)| {
                        owner.positions.insert(id, pos as usize);
                        ThreadSummary {
                            id,
                            title: q.replace(char::is_control, " "),
                            document: self.chats.document.clone(),
                            parent: None,
                            btw_parent: None,
                            title_source: None,
                            has_draft: false,
                        }
                    })
                    .collect();
                let selected = self
                    .history
                    .selected()
                    .map(|t| t.id)
                    .or_else(|| session.manuscript_thread());
                self.history.open(
                    summaries,
                    self.chats.document.as_deref(),
                    selected.unwrap_or_default(),
                );
            }
            Screen::Find(search) => {
                search.hits = rows
                    .into_iter()
                    .map(|(thread, position, q, a)| SearchHit {
                        thread,
                        position: Some(position as usize),
                        preview: format!("{q} · {a}"),
                    })
                    .collect();
            }
            _ => (),
        }
        Ok(())
    }

    pub(super) fn owner_resume(&mut self, session: &mut Session, id: i64, position: Option<usize>) {
        if self.owner.binding != Owner::binding(session) {
            return;
        }
        let Some(position) = position.or_else(|| self.owner.positions.get(&id).copied()) else {
            return;
        };
        match session.ask_from_sidebar(&format!("/resume {id}:{position}")) {
            Ok(()) => {
                self.history.close();
                self.screen = Screen::Compose;
                self.chats.active.notice.clear();
            }
            Err(e) => self.chats.active.notice = e.to_string(),
        }
    }
}
