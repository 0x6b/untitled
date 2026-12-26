use alloc::string::String;

use serde::{Deserialize, Serialize};
#[derive(Debug, PartialEq, Eq)]
pub enum MenuRow {
    Completion { name: String, selected: bool },
    Candidate { digit: char, text: String, selected: bool },
    Registration { reading: String, text: String, preedit: String },
    RegistrationHelp,
    Notice(String),
    FindCharacter,
    ReplaceCharacter,
}

impl MenuRow {
    pub fn selected(&self) -> bool {
        matches!(
            self,
            Self::Completion { selected: true, .. } | Self::Candidate { selected: true, .. }
        )
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum Mode {
    #[default]
    Normal,
    Select,
    Insert,
    Command,
    Files,
    Pattern,
    Keep,
    Remove,
    Search,
    Shell(bool), // insert output instead of piping the selection
}
impl Mode {
    pub fn is_editing(self) -> bool {
        matches!(self, Self::Normal | Self::Insert | Self::Select)
    }
}

pub struct CursorStatus {
    pub selections: usize,
    pub row: usize,
    pub column: usize,
    pub percent: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteStatus {
    Offline,
    Saving,
    Unconfirmed,
    NeedsCheck,
}

/// Reason to show when the picker has no visible rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerStatus {
    NoFiles,
    NoBuffers,
    NoWorkspaces,
    NoHeadings,
    EmptyQuery,
    Searching,
    Incomplete,
    NoLines,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchFilter {
    All,
    Files,
    Scratch,
    AllScratch,
    History,
    Chat,
}

impl SearchFilter {
    pub fn cycle(self, backwards: bool) -> Self {
        use SearchFilter::*;
        const ORDER: [SearchFilter; 6] = [All, Files, Scratch, AllScratch, History, Chat];
        let index = ORDER.iter().position(|&filter| filter == self).unwrap();
        let step = if backwards { ORDER.len() - 1 } else { 1 };
        ORDER[(index + step) % ORDER.len()]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchSource {
    Tabs,
    Files,
    Scratch,
    History,
    Chat,
}
