use std::{collections::HashSet, path::Path};

use super::{DocumentId, Editor, TextVersion, is_markdown, session::Session};

pub struct EditContext {
    pub version: TextVersion,
    pub at: usize,
    pub selected: bool,
    pub link: Option<Link>,
    pub task: bool,
    pub table: bool,
}

pub struct Link {
    pub address: String,
    pub image: bool,
}

impl Editor {
    /// Preserve a selection when targeting one of its ranges, including a secondary range.
    pub fn target_at(&mut self, at: usize) -> EditContext {
        let selected = self.external_selections().any(|range| range.contains(&at));
        if !selected {
            self.set_external_selection(at..at);
        }
        let markdown = self.path.as_os_str().is_empty() || is_markdown(&self.path);
        EditContext {
            version: self.buffer.text_version().clone(),
            at,
            selected,
            link: if markdown {
                self.link_at(at).map(|(address, image)| Link { address, image })
            } else {
                None
            },
            task: markdown && self.task_at(at),
            table: markdown && self.table_at(at).is_some(),
        }
    }

    pub fn project_relative_path(&self) -> Option<&Path> {
        self.path.strip_prefix(self.project_root(self.path.parent()?)).ok()
    }
}

pub struct CloseTargets {
    pub documents: HashSet<DocumentId>,
    pub unsaved: usize,
}

impl Session {
    pub fn close_targets(&self, keep: Option<usize>) -> CloseTargets {
        let mut unsaved = 0;
        let documents = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != keep)
            .map(|(_, ed)| {
                unsaved += usize::from(ed.buffer.is_dirty());
                ed.buffer.document_id().clone()
            })
            .collect();
        CloseTargets { documents, unsaved }
    }
}

#[test]
fn context_preserves_selected_nested_targets_and_respects_file_type() {
    let text = "- [ ] ![猫](cat.png)\n\nA | B\n--- | ---\n";
    let mut ed = Editor::from_text(text.into());
    ed.set_external_selection(0..text.find('\n').unwrap());
    let at = text.find('猫').unwrap();
    let target = ed.target_at(at);
    assert!(target.selected && target.task && !target.table);
    let link = target.link.unwrap();
    assert!(link.image);
    assert_eq!(link.address, "cat.png");
    let table = ed.target_at(text.find('B').unwrap());
    assert!(table.table && !table.selected && !table.task);
    assert_eq!(ed.buffer.head(), table.at);
    ed.path = "example.txt".into();
    let plain = ed.target_at(at);
    assert!(!plain.task && plain.link.is_none());
    assert!(!ed.target_at(table.at).table);
}
