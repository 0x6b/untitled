use std::slice::from_ref;

use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::to_string;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    First,
    Second,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "SavedPanes", into = "SavedPanes")]
pub enum Panes {
    Single(usize),
    Split { tabs: [usize; 2], focus: Side, axis: Axis, ratio: f32 },
}

impl Default for Panes {
    fn default() -> Self {
        Self::Single(0)
    }
}

impl Panes {
    pub fn tabs(&self) -> &[usize] {
        match self {
            Self::Single(tab) => from_ref(tab),
            Self::Split { tabs, .. } => tabs,
        }
    }

    pub fn focus(self) -> usize {
        match self {
            Self::Single(_) => 0,
            Self::Split { focus, .. } => focus as usize,
        }
    }

    pub fn focus_on(&mut self, pane: usize) {
        if let Self::Split { focus, .. } = self {
            *focus = if pane == 0 { Side::First } else { Side::Second };
        }
    }

    pub fn active(self) -> usize {
        self.tabs()[self.focus()]
    }

    pub fn select(&mut self, index: usize) {
        match self {
            Self::Single(tab) => *tab = index,
            Self::Split { tabs, focus, .. } => tabs[*focus as usize] = index,
        }
    }

    pub fn horizontal(self) -> bool {
        matches!(self, Self::Split { axis: Axis::Horizontal, .. })
    }

    /// Share of the split occupied by the first pane. Never persisted.
    pub fn ratio(self) -> f32 {
        match self {
            Self::Single(_) => 1.,
            Self::Split { ratio, .. } => ratio,
        }
    }

    pub fn resize(&mut self, first: f32) {
        if let Self::Split { ratio, .. } = self {
            *ratio = first.clamp(0.05, 0.95);
        }
    }

    pub(super) fn resize_focused(&mut self, delta: f32) {
        self.resize(self.ratio() + if self.focus() == 0 { delta } else { -delta });
    }

    pub(super) fn split_to(&mut self, target: usize, axis: Axis) {
        *self = Self::Split {
            tabs: [self.active(), target],
            focus: Side::Second,
            axis,
            ratio: 0.5,
        };
    }

    pub(super) fn closed(&mut self, index: usize, remaining: usize) {
        let shift = |tab: usize| if tab >= index { tab.saturating_sub(1) } else { tab };
        match self {
            _ if remaining < 2 => *self = Self::default(),
            Self::Single(tab) => *tab = shift(*tab),
            Self::Split { tabs, .. } => *tabs = tabs.map(shift),
        }
    }
}

// Sessions and SQLite workspace snapshots share this flat wire format.
#[derive(Serialize, Deserialize)]
struct SavedPanes {
    panes: [usize; 2],
    focus: usize,
    split: bool,
    #[serde(default)]
    horizontal: bool,
}

impl TryFrom<SavedPanes> for Panes {
    type Error = &'static str;

    fn try_from(saved: SavedPanes) -> Result<Self, Self::Error> {
        let focus = match (saved.split, saved.focus) {
            (false, 0) => return Ok(Self::Single(saved.panes[0])),
            (true, 0) => Side::First,
            (true, 1) => Side::Second,
            _ => return Err("Invalid session; original preserved"),
        };
        let axis = if saved.horizontal { Axis::Horizontal } else { Axis::Vertical };
        Ok(Self::Split { tabs: saved.panes, focus, axis, ratio: 0.5 })
    }
}

impl From<Panes> for SavedPanes {
    fn from(value: Panes) -> Self {
        Self {
            panes: match value {
                Panes::Single(tab) => [tab, 0],
                Panes::Split { tabs, .. } => tabs,
            },
            focus: value.focus(),
            split: value.tabs().len() == 2,
            horizontal: value.horizontal(),
        }
    }
}

#[test]
fn legacy_focus_requires_a_visible_pane() {
    use serde_json::from_str;
    assert!(from_str::<Panes>(r#"{"panes":[0,1],"focus":1,"split":false}"#).is_err());
    let mut panes: Panes = from_str(r#"{"panes":[2,1],"focus":1,"split":true}"#).unwrap();
    assert!(!panes.horizontal());
    assert_eq!(panes.ratio(), 0.5);
    panes.resize_focused(0.1);
    assert_eq!(panes.ratio(), 0.4);
    let saved = to_string(&panes).unwrap();
    assert!(!saved.contains("ratio"));
    assert_eq!(from_str::<Panes>(&saved).unwrap().ratio(), 0.5);
    panes.closed(0, 2);
    assert_eq!(panes.tabs(), [1, 0]);
    panes.closed(1, 1);
    panes.focus_on(1);
    assert_eq!(panes, Panes::Single(0));
}
