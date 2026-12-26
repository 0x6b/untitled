use alloc::{format, string::String};

use crate::{CursorStatus, MenuRow, Mode, RemoteStatus};

pub fn menu_label(row: MenuRow) -> String {
    match row {
        MenuRow::Registration { reading, text, preedit } => {
            format!("Register {reading}: {text}{preedit}▏")
        }
        MenuRow::RegistrationHelp => "Enter: confirm / save · Esc: cancel".into(),
        MenuRow::Notice(text)
        | MenuRow::Completion { name: text, .. }
        | MenuRow::Candidate { text, .. } => text,
        MenuRow::FindCharacter => "Type the character to find".into(),
        MenuRow::ReplaceCharacter => "Type the replacement character".into(),
    }
}

pub fn tab_title(
    name: &str,
    dirty: bool,
    disk_conflict: bool,
    remote: Option<RemoteStatus>,
) -> String {
    let mut title = name.replace(char::is_control, "◆");
    if dirty {
        title.push_str(" •");
    }
    if disk_conflict {
        title.push_str(" [disk!]");
    }
    title.push_str(match remote {
        Some(RemoteStatus::Saving) => " ↑",
        Some(RemoteStatus::Unconfirmed) => " ?",
        Some(RemoteStatus::Offline) => " ○",
        Some(RemoteStatus::NeedsCheck) => " !",
        None => "",
    });
    title
}

pub fn mode_badge(mode: Mode) -> Option<(&'static str, &'static str)> {
    match mode {
        Mode::Normal => Some(("NOR", "ui.statusline.normal")),
        Mode::Insert => Some(("INS", "ui.statusline.insert")),
        Mode::Select => Some(("SEL", "ui.statusline.select")),
        _ => None,
    }
}

pub fn cursor_details(status: &CursorStatus, cols: usize, crlf: bool) -> String {
    let CursorStatus { selections, row, column, percent } = status;
    let mut details = format!("{selections} sel  {row}:{column}  {percent}%");
    if cols >= 52 {
        details.push_str(if crlf { "  CRLF" } else { "  LF" });
    }
    details
}
