use std::collections::HashMap;
#[cfg(test)]
use std::io::Result;

use super::{
    DocumentId, Editor, Mode, Pending, context::CloseTargets, named::TabCommand, session::Session,
};

impl Editor {
    pub fn show_startup(&self) -> bool {
        self.ghosttext_source.is_none()
            && self.path.as_os_str().is_empty()
            && self.buffer.text().is_empty()
            && matches!(self.mode(), Mode::Normal | Mode::Insert)
            && self.pending() == Pending::None
    }
}

/// Per-window order. Session indices can change when another document closes.
#[derive(Default)]
pub struct TabOrder {
    ranks: HashMap<DocumentId, usize>,
}

impl TabOrder {
    pub fn displayed(&self, session: &Session) -> Vec<usize> {
        let mut tabs: Vec<_> = (0..session.tabs.len()).collect();
        if !self.ranks.is_empty() {
            tabs.sort_by_key(|&i| {
                self.ranks
                    .get(session.tabs[i].buffer.document_id())
                    .copied()
                    .unwrap_or(usize::MAX)
            });
        }
        tabs
    }

    pub fn wheel_target(&self, session: &Session, steps: isize) -> usize {
        self.cycle_target(session, steps < 0, steps.unsigned_abs())
    }

    pub fn cycle_target(&self, session: &Session, forward: bool, count: usize) -> usize {
        let tabs = self.displayed(session);
        let active = tabs.iter().position(|&i| i == session.panes.active()).unwrap();
        let step = count % tabs.len();
        tabs[(active + if forward { step } else { tabs.len() - step }) % tabs.len()]
    }

    pub fn forget(&mut self, id: &DocumentId) {
        self.ranks.remove(id);
    }

    pub fn reorder(&mut self, session: &Session, from: usize, to: usize) {
        let mut tabs = self.displayed(session);
        let tab = tabs.remove(from);
        tabs.insert(to, tab);
        self.ranks = tabs
            .into_iter()
            .enumerate()
            .map(|(rank, i)| (session.tabs[i].buffer.document_id().clone(), rank))
            .collect();
    }

    pub fn command(
        &mut self,
        session: &mut Session,
        cmd: TabCommand,
        index: usize,
    ) -> Option<CloseTargets> {
        use TabCommand::*;
        match cmd {
            MoveTab => {
                let from = self
                    .displayed(session)
                    .iter()
                    .position(|&i| i == session.panes.active())
                    .unwrap();
                self.reorder(session, from, index);
            }
            SelectTab => session.panes.select(self.displayed(session)[index]),
            ReopenClosedTab => match session.reopen_closed_tab() {
                Ok(true) => (),
                Ok(false) => session.active().msg = "No closed tabs".into(),
                Err(e) => session.active().msg = e.to_string(),
            },
            CloseOthers | CloseAll => {
                return Some(session.close_targets((cmd == CloseOthers).then_some(index)));
            }
        }
        None
    }
}

#[test]
fn startup_screen_appears_in_each_empty_scratch() -> Result<()> {
    let mut s = Session::default();
    s.add(None)?;
    let first = s.active();
    assert!(first.show_startup());
    first.set_mode(Mode::Insert);
    assert!(first.show_startup());
    first.replace(0, 0, "x");
    first.set_mode(Mode::Normal);
    assert!(!first.show_startup());
    s.add(None)?;
    let numbered = s.active();
    assert_eq!(numbered.title(), "[scratch 2]");
    assert!(numbered.show_startup());
    numbered.set_mode(Mode::Insert);
    numbered.replace(0, 0, "x");
    assert!(!numbered.show_startup());
    Ok(())
}
