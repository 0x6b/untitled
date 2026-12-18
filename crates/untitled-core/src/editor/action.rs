//! Editor actions and the input bindings that select them.
use super::K;

pub(super) enum Binding {
    Normal(K),
    Goto(K),
    View(K),
    Match(K),
    Next(K),
    Prev(K),
    Control(char),
    Alt(char),
    AltArrow(K),
    Insert(K),
    InsertControl(K),
    InsertAlt(K),
}

use std::fmt::{Display, Formatter, Result};

use Binding::*;
use K::Char;

impl Display for Binding {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Normal(k) => write!(f, "{k}"),
            Goto(k) => write!(f, "g{k}"),
            View(k) => write!(f, "z{k}"),
            Match(k) => write!(f, "m{k}"),
            Next(k) => write!(f, "]{k}"),
            Prev(k) => write!(f, "[{k}"),
            Control(k) => write!(f, "Ctrl-{k}"),
            Alt(k) => write!(f, "Alt-{k}"),
            AltArrow(k) => write!(f, "Alt-{k}"),
            Insert(k) => write!(f, "Insert: {k}"),
            InsertControl(k) => write!(f, "Insert: Ctrl-{k}"),
            InsertAlt(k) => write!(f, "Insert: Alt-{k}"),
        }
    }
}

macro_rules! actions {
    ($($variant:ident: $name:literal => $($group:ident($($key:tt)+))|+),+ $(,)?) => {
        #[derive(Debug, Copy, Clone, Eq, PartialEq)]
        pub enum Action { $($variant),+ }

        impl Action {
            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }
            pub fn parse(name: &str) -> Option<Self> {
                match name { $($name => Some(Self::$variant),)+ _ => None }
            }
            pub fn names() -> impl Iterator<Item = &'static str> {
                [$($name),+].into_iter()
            }
            pub(super) fn bound(binding: Binding) -> Option<Self> {
                match binding { $($($group($($key)+) => Some(Self::$variant),)+)+ _ => None }
            }
            pub(super) fn bindings(self) -> &'static [Binding] {
                match self { $(Self::$variant => &[$($group($($key)+)),+],)+ }
            }
        }
    };
}

actions! {
    MoveCharLeft: "move-char-left" => Normal(Char('h')) | Normal(K::Left) | Insert(K::Left),
    MoveCharRight: "move-char-right" => Normal(Char('l')) | Normal(K::Right) | Insert(K::Right),
    MoveVisualLineDown: "move-visual-line-down" => Normal(Char('j')) | Normal(K::Down),
    MoveVisualLineUp: "move-visual-line-up" => Normal(Char('k')) | Normal(K::Up),
    MoveNextWordStart: "move-next-word-start" => Normal(Char('w')),
    MovePrevWordStart: "move-prev-word-start" => Normal(Char('b')),
    MoveNextWordEnd: "move-next-word-end" => Normal(Char('e')),
    MoveNextLongWordStart: "move-next-long-word-start" => Normal(Char('W')),
    MovePrevLongWordStart: "move-prev-long-word-start" => Normal(Char('B')),
    MoveNextLongWordEnd: "move-next-long-word-end" => Normal(Char('E')),
    FindTillChar: "find-till-char" => Normal(Char('t')),
    FindNextChar: "find-next-char" => Normal(Char('f')),
    TillPrevChar: "till-prev-char" => Normal(Char('T')),
    FindPrevChar: "find-prev-char" => Normal(Char('F')),
    GotoLine: "goto-line" => Normal(Char('G')) | Goto(Char('G')),
    PageUp: "page-up" => Control('b') | Normal(K::PageUp),
    PageDown: "page-down" => Control('f') | Normal(K::PageDown),
    AlignViewCenter: "align-view-center" => View(Char('z')) | View(Char('c')),
    PageCursorHalfUp: "page-cursor-half-up" => Control('u'),
    PageCursorHalfDown: "page-cursor-half-down" => Control('d'),
    Replace: "replace" => Normal(Char('r')),
    ReplaceWithYanked: "replace-with-yanked" => Normal(Char('R')),
    SwitchCase: "switch-case" => Normal(Char('~')),
    InsertMode: "insert-mode" => Normal(Char('i')),
    AppendMode: "append-mode" => Normal(Char('a')),
    InsertAtLineStart: "insert-at-line-start" => Normal(Char('I')),
    InsertAtLineEnd: "insert-at-line-end" => Normal(Char('A')),
    OpenBelow: "open-below" => Normal(Char('o')),
    OpenAbove: "open-above" => Normal(Char('O')),
    Undo: "undo" => Normal(Char('u')),
    Redo: "redo" => Normal(Char('U')),
    Yank: "yank" => Normal(Char('y')),
    PasteAfter: "paste-after" => Normal(Char('p')),
    PasteBefore: "paste-before" => Normal(Char('P')),
    Indent: "indent" => Normal(Char('>')),
    Unindent: "unindent" => Normal(Char('<')),
    DeleteSelection: "delete-selection" => Normal(Char('d')),
    ChangeSelection: "change-selection" => Normal(Char('c')),
    Increment: "increment" => Control('a'),
    Decrement: "decrement" => Control('x'),
    ShellPipe: "shell-pipe" => Normal(Char('|')),
    ShellInsertOutput: "shell-insert-output" => Normal(Char('!')),
    SelectRegex: "select-regex" => Normal(Char('s')),
    SplitSelectionOnNewline: "split-selection-on-newline" => Alt('s'),
    AlignSelections: "align-selections" => Normal(Char('&')),
    TrimSelections: "trim-selections" => Normal(Char('_')),
    CollapseSelection: "collapse-selection" => Normal(Char('\\')),
    ExpandSelection: "expand-selection" => Alt('o') | AltArrow(K::Up),
    ShrinkSelection: "shrink-selection" => Alt('i') | AltArrow(K::Down),
    FlipSelections: "flip-selections" => Alt(';'),
    KeepPrimarySelection: "keep-primary-selection" => Normal(Char(',')),
    RemovePrimarySelection: "remove-primary-selection" => Alt(','),
    CopySelectionOnNextLine: "copy-selection-on-next-line" => Normal(Char('C')),
    RotateSelectionsBackward: "rotate-selections-backward" => Normal(Char('(')),
    RotateSelectionsForward: "rotate-selections-forward" => Normal(Char(')')),
    SelectAll: "select-all" => Normal(Char('%')),
    ExtendLineBelow: "extend-line-below" => Normal(Char('x')),
    JoinSelections: "join-selections" => Normal(Char('J')),
    KeepSelections: "keep-selections" => Normal(Char('K')),
    RemoveSelections: "remove-selections" => Alt('K'),
    Search: "search" => Normal(Char('/')),
    Rsearch: "rsearch" => Normal(Char('?')),
    SearchNext: "search-next" => Normal(Char('n')),
    SearchPrev: "search-prev" => Normal(Char('N')),
    SearchSelectionDetectWordBoundaries: "search-selection-detect-word-boundaries" => Normal(Char('*')),
    SearchSelection: "search-selection" => Alt('*'),
    SelectMode: "select-mode" => Normal(Char('v')),
    CommandMode: "command-mode" => Normal(Char(':')) | Normal(Char(';')),
    GotoFileStart: "goto-file-start" => Goto(Char('g')),
    GotoColumn: "goto-column" => Goto(Char('|')),
    GotoLastLine: "goto-last-line" => Goto(Char('e')),
    GotoLastModification: "goto-last-modification" => Goto(Char('.')),
    GotoLineStart: "goto-line-start" => Goto(Char('h')) | Normal(K::Home),
    GotoLineEnd: "goto-line-end" => Goto(Char('l')) | Normal(K::End),
    GotoFirstNonwhitespace: "goto-first-nonwhitespace" => Goto(Char('s')),
    GotoWindowTop: "goto-window-top" => Goto(Char('t')),
    GotoWindowCenter: "goto-window-center" => Goto(Char('c')),
    GotoWindowBottom: "goto-window-bottom" => Goto(Char('b')),
    MoveLineDown: "move-line-down" => Goto(Char('j')) | Insert(K::Down),
    MoveLineUp: "move-line-up" => Goto(Char('k')) | Insert(K::Up),
    SurroundAdd: "surround-add" => Match(Char('s')),
    SurroundReplace: "surround-replace" => Match(Char('r')),
    SurroundDelete: "surround-delete" => Match(Char('d')),
    SelectTextobjectAround: "select-textobject-around" => Match(Char('a')),
    SelectTextobjectInner: "select-textobject-inner" => Match(Char('i')),
    GotoNextParagraph: "goto-next-paragraph" => Next(Char('p')),
    GotoPrevParagraph: "goto-prev-paragraph" => Prev(Char('p')),
    NormalMode: "normal-mode" => Normal(K::Esc) | Insert(K::Esc),
    DeleteWordBackward: "delete-word-backward" => InsertControl(Char('w')) | InsertAlt(K::Backspace),
    DeleteWordForward: "delete-word-forward" => InsertAlt(Char('d')) | InsertAlt(K::Delete),
    KillToLineStart: "kill-to-line-start" => InsertControl(Char('u')),
    KillToLineEnd: "kill-to-line-end" => InsertControl(Char('k')),
    DeleteCharBackward: "delete-char-backward" => Insert(K::Backspace),
    DeleteCharForward: "delete-char-forward" => Insert(K::Delete) | InsertControl(Char('d')),
    InsertNewline: "insert-newline" => Insert(K::Enter) | InsertControl(Char('j')),
}
