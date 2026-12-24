#[cfg(all(feature = "ime", test))]
use std::borrow::Cow;

#[cfg(test)]
use named::command_bindings;
use serde_json::from_str;
use session::Session;
#[cfg(test)]
use untitled_text::ByteEdit;
use untitled_layout::RowIndex;

use super::*;

#[test]
fn status_tracks_mixed_line_endings_through_edits_and_history() {
    let mut e = Editor::from_text("a\nb\n".into());
    assert!(!e.buffer.has_crlf());
    assert!(e.apply_review_edits(&[(3..4, "\n", "\r\n")]));
    assert!(e.buffer.has_crlf());
    e.key(K::Char('u'));
    assert!(!e.buffer.has_crlf());
    e.key(K::Char('U'));
    assert!(e.buffer.has_crlf());
    assert!(e.apply_review_edits(&[(3..5, "\r\n", "\n")]));
    assert!(!e.buffer.has_crlf());
}

#[test]
fn indexed_input_offsets_match_utf16_after_replacement_and_undo() {
    use untitled_text::{Surrogate, Utf16Range};

    let prefix = "猫🙂".repeat(600);
    let mut e = Editor::from_text(format!("{prefix}🌍a"));
    let at = prefix.len();
    e.set_mode(Mode::Insert);
    e.set_external_selection(at..at);
    assert_eq!(e.replace(at, at + 4, "雨🙂"), at..at + 7);
    let check = |e: &Editor, expected_tail: &str| {
        let s = e.buffer.text();
        assert_eq!(&s[at..], expected_tail);
        for start in [1799, 1800, 1801, 1802, 1803, usize::MAX] {
            for end in [start, usize::MAX] {
                let expected = Utf16Range(start..end).resolve(s, Surrogate::After);
                let actual = e.buffer.resolve_utf16(Utf16Range(start..end));
                assert_eq!(actual.bytes, expected.bytes);
                assert_eq!(actual.actual.0, expected.actual.0);
                assert_eq!(e.buffer.utf16_range(actual.bytes).0, expected.actual.0);
            }
        }
    };
    check(&e, "雨🙂a");
    e.key(K::Esc);
    e.key(K::Char('u'));
    check(&e, "🌍a");
}

#[test]
fn key_help_keeps_alternatives_submenus_and_capabilities_separate() {
    let space = Pending::Space.key_help().unwrap().hints();
    let window = space.iter().find(|hint| hint.submenu).unwrap();
    assert_eq!(window.keys, ["w"]);
    assert_eq!(window.command, Some(PrefixCommand::WindowMenu));
    assert!(
        space
            .iter()
            .any(|hint| matches!(hint.command, Some(PrefixCommand::Gui(_))))
    );
    let window = Pending::Window.key_help().unwrap();
    assert_eq!(window.prefix, ["Ctrl-w"]);
    assert!(window.hints().iter().any(|hint| hint.keys == ["+"]));
    assert_eq!(Pending::View.key_help().unwrap().hints()[0].keys, ["z", "c"]);
    let goto = Pending::Goto.key_help().unwrap().hints();
    assert_eq!(goto.last().unwrap().keys, ["."]);
    assert!(goto.iter().all(|hint| !hint.keys.is_empty() && !hint.submenu));
}

#[test]
fn key_help_tracks_nested_match_prefixes_and_unbound_instructions() {
    let mut e = Editor::from_text("(word)".into());
    e.key(K::Char('m'));
    let menu = e.pending().key_help().unwrap();
    assert!(menu.hints().iter().all(|hint| hint.submenu && !hint.keys.is_empty()));
    e.key(K::Char('i'));
    let inside = e.pending().key_help().unwrap();
    assert_eq!(inside.prefix, ["m", "i"]);
    assert_eq!(inside.title, "Select inside");
    assert_eq!(inside.hints().last().unwrap().keys, ["<char>"]);
    let replace = Pending::Match(MatchKey::With('(')).key_help().unwrap();
    assert_eq!(replace.prefix, ["m", "r"]);
    let hints = replace.hints();
    assert!(hints[0].keys.is_empty());
    assert_eq!(hints[0].description, "Type the new surround character");
}

#[test]
fn command_completion_returns_unformatted_visible_names() {
    let mut e = Editor::default();
    e.set_mode(Mode::Command);
    e.apply_candidates(
        0,
        ["open-preview", "toggle-task", "toggle-input-origins", "copy-selection-on-next-line"]
            .map(Into::into)
            .into(),
        false,
    );
    assert!(e.completing_command());
    let rows = e.menu_rows(3);
    assert!(matches!(&rows[0], MenuRow::Completion { name, .. } if name == "open-preview"));
    assert!(matches!(&rows[1], MenuRow::Completion { name, .. } if name == "toggle-task"));
    assert_eq!(
        rows[2],
        MenuRow::Completion {
            name: "toggle-input-origins".into(),
            selected: false
        }
    );
}

#[test]
fn command_completion_shows_shortcuts_for_the_active_frontend() {
    let mac = cfg!(target_os = "macos");
    for (name, gui, expected) in [
        ("new", true, if mac { "Space n / Cmd-t" } else { "Space n / Ctrl-t" }),
        ("new", false, "Space n"),
        ("new-in-project", false, "Space N"),
        ("reopen-closed-tab", true, if mac { "Cmd-Shift-t" } else { "Ctrl-Shift-t" }),
        ("chat", true, "Ctrl-Shift-e"),
        ("open-preview", true, ""),
        ("toggle-preview", true, "Space v"),
        ("toggle-file-browser", true, "Ctrl-Shift-b"),
        ("toggle-outline", true, "Ctrl-Shift-o"),
        ("toggle-terminal", true, "F12"),
        ("vsplit", true, "Ctrl-w v / Space w v"),
        ("hsplit", true, "Ctrl-w s / Space w s"),
        ("only", true, "Ctrl-w o / Space w o"),
        ("goto-next-buffer", true, "gn / Ctrl-Tab"),
        ("goto-previous-buffer", false, "gp / Ctrl-Shift-Tab"),
        ("zoom-in", true, "Ctrl-+ / Ctrl-="),
        ("zoom-out", true, "Ctrl--"),
        ("zoom-reset", true, "Ctrl-0"),
        ("goto-next-finding", true, "Alt-n"),
        ("goto-previous-finding", true, "Alt-p"),
        ("paste-from-clipboard", true, "Ctrl-Shift-v"),
        ("paste-as-markdown", true, "Space p"),
        ("paste-as-markdown", false, "Space p"),
    ] {
        let bindings =
            command_bindings(name, |cmd| gui || matches!(cmd, PrefixCommand::Workspace(_)));
        assert_eq!(bindings.keys.join(" / "), expected, "{name}");
    }
}

#[test]
fn goto_command_and_numeric_shorthand_move_to_logical_lines() {
    let text = "長い行abc\r\nsecond\r\nthird\r\n";
    let mut e = Editor {
        buffer: Buffer { text: text.to_owned().into(), ..Default::default() },
        wrap_cols: 4,
        ..Default::default()
    };
    for (command, line) in [(":goto 2", "second"), (":goto 99", "third"), (":1", "長い行abc")] {
        for c in command.chars() {
            e.key(K::Char(c));
        }
        e.key(K::Enter);
        assert_eq!(e.buffer.head, text.find(line).unwrap(), "{command}");
    }
}

#[test]
fn quit_all_alias_uses_the_same_session_exit() {
    for command in [":qa", ":qa!"] {
        let mut session = Session {
            tabs: vec![Editor::default()],
            ..Default::default()
        };
        for key in command.chars() {
            session.active().key(K::Char(key));
        }
        assert_eq!(
            session.submit_command(&mut Vec::new(), |_| unreachable!()),
            named::Outcome::QuitAll,
            "{command}"
        );
    }
}

#[test]
fn small_edits_can_undo_past_64_steps() {
    let mut e = Editor::default();
    for _ in 0..128 {
        e.replace(0, 0, "猫");
    }
    for _ in 0..128 {
        e.key(K::Char('u'));
    }
    assert_eq!(e.buffer.text.as_str(), "");
    for _ in 0..128 {
        e.key(K::Char('U'));
    }
    assert_eq!(e.buffer.text.as_str(), "猫".repeat(128));
}

#[test]
fn large_edits_evict_old_steps_but_remain_reversible() {
    let half = "a".repeat(8 * 1024 * 1024);
    let mut e = Editor::default();
    e.replace(0, 0, &half);
    e.replace(0, 0, &half);
    e.key(K::Char('u'));
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), half);
    e.key(K::Char('U'));
    e.key(K::Char('%'));
    e.key(K::Char('d')); // deleting the whole document exceeds the budget
    e.key(K::Char('u'));
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), half.repeat(2));
    e.key(K::Char('U'));
    assert!(e.buffer.text.is_empty());
}

#[test]
fn page_motion_uses_display_rows_not_logical_lines() {
    let mut e = Editor {
        buffer: Buffer {
            text: "abcdefghijklmnopqrstuvwxyz".to_owned().into(),
            ..Default::default()
        },
        wrap_cols: 2,
        rows: 4,
        ..Default::default()
    };
    e.key(K::Char('l'));
    e.control('d');
    assert_eq!((e.top, e.buffer.head), (2, 5));
    e.control('u');
    assert_eq!((e.top, e.buffer.head), (0, 1));
    e.key(K::PageDown);
    assert_eq!((e.top, e.buffer.head), (4, 10));
    e.key(K::PageUp);
    assert_eq!((e.top, e.buffer.head), (0, 4));
}

#[test]
fn wheel_scroll_leaves_room_below_the_last_display_row() {
    let mut e = Editor {
        buffer: Buffer {
            text: "abcdefg".to_owned().into(),
            ..Default::default()
        },
        wrap_cols: 2,
        rows: 3,
        ..Default::default()
    };
    e.set_external_selection(6..6);
    e.scroll_rows(10, 0);
    assert_eq!((e.top, e.buffer.head), (1, 6));
    e.scroll_rows(10, 1);
    assert_eq!((e.top, e.buffer.head), (2, 6));
    e.scroll_rows(-1, 1);
    assert_eq!((e.top, e.buffer.head), (1, 4));
    e.rows = 1;
    e.scroll_rows(10, 1);
    assert_eq!((e.top, e.buffer.head), (3, 6));
}

#[test]
fn delete_inclusive_selection_in_either_direction() {
    for keys in ["lvld", "llvhd"] {
        let mut editor = Editor {
            buffer: Buffer {
                text: "aか\u{3099}👩‍💻z\r\n".to_owned().into(),
                ..Default::default()
            },
            ..Default::default()
        };
        for c in keys.chars() {
            editor.key(K::Char(c));
        }
        assert_eq!(editor.buffer.text.as_str(), "az\r\n");
    }
}

#[test]
fn join_selects_inserted_spaces_once_across_ranges() {
    let original = "猫猫\r\n\t犬\r\n  \r\n　魚";
    let mut e = Editor {
        buffer: Buffer {
            text: original.to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    for c in "%s猫".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Enter);
    e.key(K::Char('J'));
    assert_eq!(e.buffer.text.as_str(), "猫猫 犬\r\n  \r\n　魚");
    e.key(K::Char('u'));
    for c in "%J".chars() {
        e.key(K::Char(c));
    }
    assert_eq!(e.buffer.text.as_str(), "猫猫 犬 　魚");
    e.key(K::Char('d'));
    assert_eq!(e.buffer.text.as_str(), "猫猫犬　魚");
    for c in "uu".chars() {
        e.key(K::Char(c));
    }
    assert_eq!(e.buffer.text.as_str(), original);
}

#[test]
fn auto_pairs_follow_each_insertion_point() {
    let mut e = Editor {
        buffer: Buffer {
            text: "猫: x/犬:y".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    for c in "%s:".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Enter);
    for c in "a(".chars() {
        e.key(K::Char(c));
    }
    assert_eq!(e.buffer.text.as_str(), "猫:() x/犬:(y");
    e.key(K::Backspace);
    assert_eq!(e.buffer.text.as_str(), "猫: x/犬:y");
    for c in "(a)b".chars() {
        e.key(K::Char(c));
    }
    assert_eq!(e.buffer.text.as_str(), "猫:(a)b x/犬:(a)by");
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "猫: x/犬:y");
}

#[test]
fn composition_at_two_selections_restores_as_one_edit() {
    let mut e = Editor {
        buffer: Buffer {
            text: "猫犬/猫犬".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    for c in "%s猫犬".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Enter);
    e.key(K::Char(')'));
    e.alt(';');
    e.key(K::Char('i'));
    let mark = e.replace(e.buffer.head, e.buffer.head, "か");
    assert_eq!(mark, 10..13);
    let mark = e.replace(mark.start, mark.end, "仮名");
    assert_eq!(mark, 13..19);
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert_eq!((e.buffer.text.as_str(), e.buffer.head), ("猫犬/猫犬", 7));
    e.key(K::Char(','));
    e.key(K::Char('U'));
    assert_eq!((e.buffer.text.as_str(), e.buffer.head), ("仮名猫犬/仮名猫犬", 16));
    assert_eq!(e.buffer.highlight(3), Some(false));
    assert_eq!(e.buffer.highlight(16), Some(true));
}

#[test]
fn yank_across_buffers_adapts_line_endings_and_selection_count() {
    let mut register = Vec::new();
    let mut source = Editor {
        buffer: Buffer {
            text: "猫\n犬\n".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut dest = Editor {
        buffer: Buffer {
            text: "a\r\nb\r\nc\r\n".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut send = |e: &mut Editor, keys: &str| {
        for c in keys.chars() {
            e.key_with_register(if c == '\n' { K::Enter } else { K::Char(c) }, &mut register);
        }
    };
    send(&mut source, "%s.\\n\ny");
    send(&mut dest, "%s[a-c]\n)2p");
    assert_eq!(dest.buffer.text.as_str(), "a\r\n猫\r\n猫\r\nb\r\n犬\r\n犬\r\nc\r\n犬\r\n犬\r\n");
    send(&mut dest, "u");
    assert_eq!(dest.buffer.text.as_str(), "a\r\nb\r\nc\r\n");
}

#[test]
fn counted_j_and_k_follow_line_numbers_even_with_an_explicit_one() {
    let mut e = Editor::from_text("abcdefghijklmnopq\nB\nC\nD\nE".into());
    e.wrap_cols = 4;
    let moves = [("3j", 'D'), ("3k", 'a'), ("1j", 'B'), ("k", 'q'), ("j", 'B'), ("1k", 'a')];
    for (keys, expected) in moves {
        for key in keys.chars() {
            e.key(K::Char(key));
        }
        assert!(e.buffer.text[e.buffer.head..].starts_with(expected), "{keys}");
    }
}

#[test]
fn wrapped_navigation_keeps_graphemes_and_logical_lines_intact() {
    let text = "abc👩‍💻か\u{3099}Z\r\nnext";
    let mut e = Editor {
        buffer: Buffer { text: text.to_owned().into(), ..Default::default() },
        wrap_cols: 4,
        ..Default::default()
    };
    e.key(K::Char('j'));
    assert_eq!(&e.buffer.text[e.buffer.head..], "👩‍💻か\u{3099}Z\r\nnext");
    e.key(K::Char('g'));
    e.key(K::Char('j'));
    assert!(e.buffer.head >= text.find("next").unwrap());
    let rows = RowIndex::default().layout(text, 4);
    assert_eq!(
        rows.cells_from_row(0)
            .filter(|c| c.line_start)
            .map(|c| c.number(1))
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(e.buffer.text.as_str(), text);
}

#[test]
fn hanging_indent_survives_row_restarts_edits_and_margin_clicks() {
    let text = "  abcdefghijklmn猫Z\r\n1234567890XYZ";
    let mut index = RowIndex::default();
    assert_eq!(index.layout(text, 10).at_col(1, 0).col, 0);
    index.set_wrap_indent(2);
    let layout = index.layout(text, 10);
    let starts: Vec<_> = (0..=layout.last_row())
        .map(|row| {
            let cell = layout.at_col(row, 0);
            (cell.glyph, cell.col)
        })
        .collect();
    assert_eq!(starts, [(" ", 0), ("i", 4), ("猫", 4), ("1", 0), ("X", 2)]);
    assert_eq!(layout.at_col(2, 5).glyph, "猫");
    assert_eq!(layout.at_col(2, 6).glyph, "Z");
    let new = text.replacen("  ", "\t", 1);
    index.update(&new, &[ByteEdit { old: 0..2, new_end: 1 }]);
    assert_eq!(index.layout(&new, 10).at_col(1, 0).col, 6);
    let narrow = index.layout(&new, 7);
    assert_eq!(narrow.at_col(1, 0).col, 0);
    let wide = index.layout(&new, 12);
    assert_eq!(wide.at_col(1, 0).col, 6);
    for cell in wide.cells_from_row(0) {
        let restarted = wide.at(cell.at);
        assert_eq!((restarted.row, restarted.col), (cell.row, cell.col));
    }
}

#[test]
fn wrapped_motion_tracks_reload_undo_and_resize() {
    let mut e = Editor {
        buffer: Buffer {
            text: "abcdefghi".to_owned().into(),
            ..Default::default()
        },
        wrap_cols: 4,
        ..Default::default()
    };
    let next_row = |e: &mut Editor| {
        for key in ['g', 'g', 'j'] {
            e.key(K::Char(key));
        }
        e.buffer.head
    };
    assert_eq!(next_row(&mut e), 4);
    e.accept_disk_text("a\ncdefghi"); // same byte length, different row starts
    assert_eq!(next_row(&mut e), 2);
    e.key(K::Char('u'));
    assert_eq!(next_row(&mut e), 4);
    e.wrap_cols = 3;
    assert_eq!(next_row(&mut e), 3);
}

#[test]
fn inline_suggestions_are_virtual_until_accepted_and_undo_individually() {
    let mut e = Editor::default();
    e.key(K::Char('i'));
    assert!(!e.can_suggest());
    e.key(K::Char('猫'));
    assert!(e.can_suggest());
    e.wrap_cols = 20;
    let display = e.suggestion_display(&e.buffer.layout(20), "と犬");
    assert_eq!(display.layout().text, "猫と犬");
    assert_eq!(display.source(6), (3, Some(3)));
    assert_eq!(display.source(9), (3, None));
    assert_eq!(e.buffer.text(), "猫");
    e.accept_suggestion("と犬");
    e.accept_suggestion("\n鳥");
    assert_eq!(e.buffer.head(), "猫と犬\n鳥".len());
    assert_eq!(e.buffer.input_origin(0), Some(InputOrigin::Typed));
    assert_eq!(e.buffer.input_origin(3), Some(InputOrigin::Review));
    assert_eq!(e.buffer.typed_percent(), Some(25));
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), "猫と犬");
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text(), "猫");
}

#[test]
fn input_origins_follow_review_and_manual_edits_through_history() {
    let mut e = Editor::default();
    assert_eq!(e.buffer.typed_percent(), None);
    e.clipboard_paste("猫 old 犬".into());
    let origins = |e: &Editor| {
        e.buffer
            .text
            .char_indices()
            .map(|(at, _)| e.buffer.input_origin(at))
            .collect::<Vec<_>>()
    };
    let paste = Some(InputOrigin::Paste);
    let review = Some(InputOrigin::Review);
    assert_eq!(origins(&e), [paste; 7]);
    assert_eq!(e.buffer.typed_percent(), Some(0));
    assert!(e.apply_review_edits(&[(0..11, "猫 old 犬", "猫 NEW 犬")]));
    let accepted = [paste, paste, review, review, review, paste, paste];
    assert_eq!(e.buffer.text.as_str(), "猫 NEW 犬");
    assert_eq!(origins(&e), accepted);
    e.replace(5, 6, "字");
    assert_eq!(e.buffer.text.as_str(), "猫 N字W 犬");
    assert_eq!(origins(&e), [paste, paste, review, Some(InputOrigin::Typed), review, paste, paste]);
    assert_eq!(e.buffer.typed_percent(), Some(20));
    e.key(K::Char('u'));
    assert_eq!(origins(&e), accepted);
    assert_eq!(e.buffer.typed_percent(), Some(0));
    e.key(K::Char('U'));
    assert_eq!(e.buffer.typed_percent(), Some(20));
    e.key(K::Char('u'));
    e.key(K::Char('u'));
    assert_eq!(origins(&e), [paste; 7]);
    e.key(K::Char('U'));
    assert_eq!(origins(&e), accepted);
    let restored: Editor = from_str(&serde_json::to_string(&e).unwrap()).unwrap();
    assert_eq!(origins(&restored), [None; 7]);
    assert_eq!(restored.buffer.typed_percent(), None);
}

#[test]
fn url_paste_wraps_a_mouse_selection_without_retyping_the_label() {
    let mut e = Editor {
        path: "note.MD".into(),
        wrap_cols: 60,
        ..Default::default()
    };
    e.replace(0, 0, "参考資料です");
    e.press_text(0, 6, 1);
    e.drag_text(0, 0);
    e.release_text(true);
    e.clipboard_paste("https://example.org/a)b".into());
    assert_eq!(e.buffer.text.as_str(), "[参考資料](<https://example.org/a)b>)です");
    assert_eq!(e.buffer.input_origin(1), Some(InputOrigin::Typed));
    assert_eq!(e.buffer.input_origin(15), Some(InputOrigin::Paste));
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "参考資料です");
    assert_eq!(e.external_selection(), 0..12);
}

#[test]
fn url_paste_requires_a_plain_markdown_selection_and_a_single_web_url() {
    let url = "https://example.org";
    for (path, text, selection, value, expected) in [
        ("", "ab", 0..1, url, "[a](https://example.org)b"),
        ("a.md", "ab", 0..0, url, "https://example.orgab"),
        ("a.json", "ab", 0..2, url, "ahttps://example.orgb"),
        ("a.md", "`ab`", 1..3, url, "`ahttps://example.orgb`"),
        ("a.md", "[ab](x)", 1..3, url, "[ahttps://example.orgb](x)"),
        ("a.md", "ab", 0..2, "https://x y", "ahttps://x yb"),
    ] {
        let mut e = Editor {
            path: path.into(),
            buffer: Buffer { text: text.to_owned().into(), ..Default::default() },
            ..Default::default()
        };
        e.set_external_selection(selection);
        e.clipboard_paste(value.into());
        assert_eq!(e.buffer.text.as_str(), expected, "{path}: {text}");
    }
}

#[test]
fn space_p_pastes_markdown_in_one_undo_step() {
    let mut e = Editor::default();
    assert!(e.space_key(K::Char(' '), |_| unreachable!()));
    assert!(e.space_key(K::Char('p'), |request| {
        assert!(matches!(request, named::ClipboardRequest::ReadMarkdown));
        Ok("**確認**\n\n- 資料".into())
    }));
    assert_eq!(e.buffer.text.as_str(), "**確認**\n\n- 資料");
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "");
}

#[test]
fn clipboard_paste_inserts_at_each_caret_and_keeps_the_register() {
    let mut e = Editor {
        buffer: Buffer {
            text: "a猫\r\nb犬".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut register = Vec::new();
    for c in "ylCi".chars() {
        e.key_with_register(K::Char(c), &mut register);
    }
    e.clipboard_paste("字\n".into());
    e.key(K::Char('!'));
    assert_eq!(e.buffer.text.as_str(), "a字\r\n!猫\r\nb字\r\n!犬");
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "a猫\r\nb犬");
    assert_eq!(register, ["a"]);
}

#[cfg(not(feature = "ime"))]
#[test]
fn disabled_ime_leaves_editing_keys_and_mode_alone() {
    let mut e = Editor::default();
    for key in [K::F(2), K::F(13), K::F(14)] {
        assert!(!e.japanese_key(key, KeyModifiers::NONE));
    }
    assert!(e.mode() == Mode::Normal);
    e.key(K::Char('i'));
    for c in "kana".chars() {
        let key = K::Char(c);
        assert!(!e.japanese_key(key, KeyModifiers::NONE));
        e.key(key);
    }
    assert_eq!(e.buffer.text.as_str(), "kana");
    assert!(!e.japanese_enabled());
    assert!(e.japanese_preedit().is_none());
    assert!(e.japanese_active_clause().is_none());
}

#[cfg(feature = "ime")]
#[test]
fn normal_f2_starts_japanese_insert_and_undo_restores_the_selection() {
    let mut e = Editor {
        buffer: Buffer {
            text: "xyz".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    e.key(K::Char('l'));
    assert!(e.japanese_key(K::F(2), KeyModifiers::NONE));
    assert!(e.mode() == Mode::Insert);
    for c in "nihongo".chars() {
        assert!(e.japanese_key(K::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(e.buffer.typed_percent(), None);
    assert_eq!(e.japanese_preedit().as_deref(), Some("日本語"));
    assert!(!e.can_suggest());
    assert!(e.japanese_key(K::F(2), KeyModifiers::NONE));
    assert_eq!(e.buffer.text.as_str(), "x日本語yz");
    assert_eq!(e.buffer.typed_percent(), Some(100));
    assert!(!e.japanese_enabled());
    assert!(e.mode() == Mode::Insert);
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "xyz");
    assert_eq!(e.buffer.head, 1);
    assert_eq!(e.buffer.typed_percent(), None);
}

#[cfg(feature = "ime")]
#[test]
fn japanese_regex_prompt_commits_at_the_prompt_cursor_before_selecting_matches() {
    let text = "日本語! English 日本語?";
    let mut e = Editor {
        buffer: Buffer { text: text.to_owned().into(), ..Default::default() },
        ..Default::default()
    };
    for c in "%s[!?]".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Home);
    assert!(e.japanese_key(K::F(2), KeyModifiers::NONE));
    for c in "nihongo".chars() {
        assert!(e.japanese_key(K::Char(c), KeyModifiers::NONE));
    }
    assert!(e.japanese_key(K::Char(' '), KeyModifiers::NONE));
    assert!(!e.menu_rows(10).is_empty());
    assert_eq!(e.command_line(), "[あ] select: 日本語▏[!?]");
    assert_eq!(e.cmd, "[!?]");
    assert!(e.japanese_key(K::Enter, KeyModifiers::NONE));
    assert!(e.mode() == Mode::Pattern);
    assert_eq!(e.cmd, "日本語[!?]");
    assert!(!e.japanese_key(K::Enter, KeyModifiers::NONE));
    e.key(K::Enter);
    assert!(e.mode() == Mode::Normal);
    assert!(!e.japanese_enabled());
    assert_eq!(e.buffer.text.as_str(), text);
    assert_eq!(e.buffer.cursors(&e.buffer.layout(80)).count(), 2);
}

#[cfg(feature = "ime")]
#[test]
fn kana_key_enables_japanese_in_search_and_regex_filters() {
    let mut e = Editor {
        buffer: Buffer {
            text: "before 日本語 after".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mods = KeyModifiers::NONE;
    for prompt in ['/', '?', 'K', 'R'] {
        if prompt == 'R' {
            e.alt('K');
            assert!(e.mode() == Mode::Remove);
        } else {
            e.key(K::Char(prompt));
            assert!(e.mode() == if prompt == 'K' { Mode::Keep } else { Mode::Search });
        }
        assert!(e.japanese_key(K::F(14), mods));
        for c in "nihongo".chars() {
            assert!(e.japanese_key(K::Char(c), mods));
        }
        assert!(e.cmd.is_empty());
        assert!(e.japanese_key(K::F(13), mods));
        assert!(!e.japanese_enabled());
        assert_eq!(e.cmd, "日本語");
        if prompt == '/' {
            assert_eq!(&e.buffer.text[e.buffer.primary_range()], "日本語");
        }
        e.key(K::Esc);
        assert!(e.mode() == Mode::Normal);
    }
}

#[cfg(feature = "ime")]
#[test]
fn picker_filters_committed_japanese_and_preserves_results_with_ime_on() {
    let mut e = Editor {
        buffer: Buffer {
            text: "# 日本語\n# English\n".to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    e.start_toc();
    assert!(e.mode() == Mode::Files);
    let mods = KeyModifiers::NONE;
    assert!(e.japanese_key(K::F(14), mods));
    e.rows = 10;
    assert!(matches!(
        e.picker_page().unwrap().rows[1],
        PickerRow::Heading { title: "English", .. }
    ));
    for c in "nihongo".chars() {
        assert!(e.japanese_key(K::Char(c), mods));
    }
    assert!(e.japanese_key(K::Char(' '), mods));
    assert!(e.picker_page().is_none());
    assert!(e.japanese_key(K::Enter, mods));
    assert_eq!(e.cmd, "日本語");
    let rows = e.picker_page().unwrap().rows;
    assert!(matches!(rows.as_slice(), [PickerRow::Heading { title: "日本語", .. }]));
    assert!(!e.japanese_key(K::Enter, mods));
    e.key(K::Enter);
    assert!(e.mode() == Mode::Normal);
    assert!(!e.japanese_enabled());
}

#[test]
fn semicolon_collapses_selection_and_is_literal_in_insert() {
    let mut e = Editor::from_text("abc".into());
    e.key(K::Char('%'));
    e.key(K::Char(':'));
    assert!(e.mode() == Mode::Command);
    assert_eq!(e.buffer.primary_range(), 0..3);
    e.key(K::Esc);
    e.key(K::Char(';'));
    assert_eq!(e.buffer.primary_range(), 2..3);
    e.key(K::Char('i'));
    e.key(K::Char(';'));
    assert_eq!(e.buffer.text(), "ab;c");
}

#[cfg(feature = "ime")]
#[test]
fn command_palette_starts_in_ascii_and_allows_explicit_japanese_input() {
    let mut e = Editor::default();
    let mods = KeyModifiers::NONE;
    assert!(e.japanese_key(K::F(2), mods));
    assert!(e.japanese_key(K::Char('a'), mods));
    e.set_mode(Mode::Command);
    assert!(!e.japanese_enabled());
    assert!(!e.has_japanese_preedit());
    e.key(K::Esc);
    for _ in 0..2 {
        e.key(K::Char(':'));
        assert!(e.mode() == Mode::Command);
        e.enable_palette_ime();
        assert!(!e.japanese_enabled());
        assert!(!e.japanese_key(K::Char('w'), mods));
        e.key(K::Char('w'));
        assert_eq!(e.cmd, "w");
        assert!(e.japanese_key(K::F(2), mods));
        e.enable_palette_ime();
        assert!(e.japanese_key(K::Char('a'), mods));
        assert_eq!(e.japanese_preedit().as_deref(), Some("あ"));
        assert!(e.japanese_key(K::Enter, mods));
        assert_eq!(e.cmd, "wあ");
        e.key(K::Esc);
    }
}

#[cfg(feature = "ime")]
#[test]
fn japanese_command_input_is_limited_to_open_and_write_paths() {
    let mut e = Editor::default();
    let mods = KeyModifiers::NONE;
    for name in ["open", "w"] {
        for c in format!(":{name}").chars() {
            e.key(K::Char(c));
        }
        assert!(!e.japanese_key(K::F(14), mods));
        e.key(K::Char(' '));
        assert!(e.japanese_key(K::F(14), mods));
        for c in "nihongo".chars() {
            assert!(e.japanese_key(K::Char(c), mods));
        }
        assert!(e.japanese_key(K::Enter, mods));
        assert_eq!(e.cmd, format!("{name} 日本語"));
        assert!(e.japanese_key(K::F(13), mods));
        e.key(K::Char('.'));
        assert_eq!(e.cmd, format!("{name} 日本語."));
        assert!(e.japanese_key(K::F(14), mods));
        e.key(K::Home);
        assert!(!e.japanese_key(K::F(14), mods));
        assert!(!e.japanese_enabled());
        e.key(K::Esc);
    }
    e.key(K::Char('|'));
    assert!(e.mode() == Mode::Shell(false));
    assert!(!e.japanese_key(K::F(14), mods));
}

#[cfg(feature = "ime")]
#[test]
fn shift_tap_resumes_kana_after_literal_english() {
    use KeyModifiers as M;
    use crossterm::event::ModifierKeyCode;

    let mut e = Editor::default();
    assert!(e.japanese_key(K::F(2), M::NONE));
    for c in "GitHub to".chars() {
        assert!(e.japanese_key(K::Char(c), M::NONE));
    }
    assert_eq!(e.japanese_preedit().as_deref(), Some("to"));
    assert!(e.japanese_key(K::Modifier(ModifierKeyCode::RightShift), M::NONE));
    assert_eq!(e.buffer.text.as_str(), "GitHub to");
    assert!(e.japanese_enabled());
    for c in "wo".chars() {
        assert!(e.japanese_key(K::Char(c), M::NONE));
    }
    assert_eq!(e.japanese_preedit().as_deref(), Some("を"));
    assert!(e.japanese_key(K::Enter, M::NONE));
    assert_eq!(e.buffer.text.as_str(), "GitHub toを");
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "GitHub to");
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "GitHub ");
    e.key(K::Char('u'));
    assert!(e.buffer.text.is_empty());
}

#[cfg(feature = "ime")]
#[test]
fn shift_release_keeps_mixed_readings_pending() {
    use KeyModifiers as M;

    // Both GUI / enhanced-terminal release events and legacy terminal key presses.
    for report_release in [true, false] {
        for prefix in ["", "sorosoro"] {
            let mut e = Editor::default();
            assert!(e.japanese_key(K::F(2), M::NONE));
            for c in prefix.chars() {
                assert!(e.japanese_key(K::Char(c), M::NONE));
            }
            let before = e.japanese_preedit().unwrap_or_default().into_owned();
            for c in "EOS".chars() {
                assert!(e.japanese_key(K::Char(c), M::SHIFT));
                assert!(e.buffer.text.is_empty());
                if report_release {
                    // Also cover pressing and releasing Shift separately for each letter.
                    assert!(e.japanese_shift_released());
                }
            }
            assert_eq!(e.japanese_preedit().unwrap(), format!("{before}EOS"));
            for c in "de".chars() {
                assert!(e.japanese_key(K::Char(c), M::NONE));
            }
            assert_eq!(e.japanese_preedit().unwrap(), format!("{before}EOSで"));
            assert!(e.buffer.text.is_empty());
            assert!(e.japanese_key(K::Enter, M::NONE));
            assert_eq!(e.buffer.text.as_str(), format!("{before}EOSで"));
            e.key(K::Esc);
            e.key(K::Char('u'));
            assert!(e.buffer.text.is_empty());
        }
    }
}

#[cfg(feature = "ime")]
#[test]
fn mixed_candidates_skip_literal_english_and_cancel_together() {
    use KeyModifiers as M;

    let mut e = Editor::default();
    let key = |e: &mut Editor, k| assert!(e.japanese_key(k, M::NONE));
    let focused =
        |e: &Editor| e.japanese_preedit().unwrap()[e.japanese_active_clause().unwrap()].to_owned();
    key(&mut e, K::F(2));
    for c in "nihongo".chars() {
        key(&mut e, K::Char(c));
    }
    key(&mut e, K::Char(' '));
    assert_eq!(focused(&e), "日本語");
    for c in "EOS".chars() {
        assert!(e.japanese_key(K::Char(c), M::SHIFT));
    }
    assert!(e.japanese_active_clause().is_none());
    assert!(e.buffer.text.is_empty());
    for c in "henkan".chars() {
        key(&mut e, K::Char(c));
    }
    key(&mut e, K::Char(' '));
    assert_eq!(focused(&e), "日本語");
    key(&mut e, K::Right);
    assert_eq!(focused(&e), "日本語");
    key(&mut e, K::Down);
    assert_eq!(focused(&e), "変換");
    assert_eq!(e.japanese_preedit().as_deref(), Some("日本語EOS変換"));
    key(&mut e, K::Esc);
    assert_eq!(e.japanese_preedit().as_deref(), Some("にほんごEOSへんかん"));
    key(&mut e, K::Esc);
    assert!(e.japanese_preedit().is_none());
    assert!(e.buffer.text.is_empty());
}

#[cfg(feature = "ime")]
#[test]
fn japanese_display_maps_wrapped_preedits_back_to_each_document_caret() {
    let mut e = Editor {
        buffer: Buffer {
            text: "a猫b犬\r\nc鳥".to_owned().into(),
            ..Default::default()
        },
        wrap_cols: 6,
        ..Default::default()
    };
    assert!(e.japanese_key(K::F(2), KeyModifiers::NONE));
    e.buffer.spans = Spans {
        ranges: vec![(1, 1), (5, 5), (11, 11)],
        primary: 1,
        ..Default::default()
    };
    e.buffer.head = 5;
    for c in "henkan ".chars() {
        assert!(e.japanese_key(K::Char(c), KeyModifiers::NONE));
    }
    let original = e.buffer.layout(e.wrap_cols);
    let display = e.japanese_display(&original).unwrap();
    let cells = display.layout();
    assert_eq!(cells.text, "a変換猫b変換犬\r\nc変換鳥");
    assert_eq!(display.primary, 11..17);
    assert_eq!(display.clause, Some(0..6));
    assert_eq!(display.primary_clause(), Some(11..17));
    let expected = [(1, 1), (5, 11), (11, 23)];
    for (source, start) in expected {
        assert_eq!(display.source(start), (source, Some(0)));
        assert_eq!(display.source(start + 3), (source, Some(3)));
        assert_eq!(display.source(start + 6), (source, None));
    }
    assert_eq!((cells.at(11).row, cells.at(11).col), (1, 3));
    assert_eq!(cells.at(14).row, 2);
    assert_eq!(display.source(cells.text.len()), (original.text.len(), None));
    assert_eq!(e.buffer.text.as_str(), "a猫b犬\r\nc鳥");
}

#[cfg(feature = "ime")]
#[test]
fn japanese_candidate_commit_is_one_undo_step_across_carets() {
    let original = "a猫\r\nb犬";
    let mut e = Editor {
        buffer: Buffer {
            text: original.to_owned().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    for c in "lCi".chars() {
        e.key(K::Char(c));
    }
    e.key(K::Char('!'));
    assert!(e.japanese_key(K::F(2), KeyModifiers::NONE));
    for c in "henkan ".chars() {
        assert!(e.japanese_key(K::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(e.buffer.text.as_str(), "a!猫\r\nb!犬");
    assert_eq!(e.japanese_preedit().as_deref(), Some("変換"));
    assert!(e.japanese_key(K::Char(' '), KeyModifiers::SHIFT)); // wrap backward
    assert!(e.japanese_key(K::Char(' '), KeyModifiers::NONE)); // wrap forward
    assert!(e.japanese_key(K::Char(' '), KeyModifiers::NONE));
    assert!(e.menu_rows(6).iter().any(
        |row| matches!(row, MenuRow::Candidate { text, selected: true, .. } if text == "返還")
    ));
    assert!(e.japanese_key(K::Enter, KeyModifiers::NONE));
    assert_eq!(e.buffer.text.as_str(), "a!返還猫\r\nb!返還犬");
    assert!(!e.japanese_key(K::Esc, KeyModifiers::NONE));
    e.key(K::Char('!'));
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "a!返還猫\r\nb!返還犬");
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), "a!猫\r\nb!犬");
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), original);
    e.key(K::Char('U'));
    assert_eq!(e.buffer.text.as_str(), "a!猫\r\nb!犬");
    e.key(K::Char('U'));
    assert_eq!(e.buffer.text.as_str(), "a!返還猫\r\nb!返還犬");
}

#[cfg(feature = "ime")]
#[test]
fn japanese_live_preedit_survives_arrow_keys_without_committing() {
    use KeyModifiers as M;

    let mut e = Editor::default();
    assert!(e.japanese_key(K::F(2), M::NONE));
    let arrows = [K::Left, K::Right, K::Up, K::Down];
    for key in arrows {
        assert!(!e.japanese_key(key, M::NONE));
    }
    for c in "nihongow".chars() {
        assert!(e.japanese_key(K::Char(c), M::NONE));
    }
    assert_eq!(e.japanese_preedit().as_deref(), Some("日本語w"));
    for (key, mods) in [(K::Tab, M::NONE), (K::BackTab, M::SHIFT)] {
        assert!(e.japanese_key(key, mods));
        assert_eq!(e.japanese_preedit().as_deref(), Some("日本語w"));
        assert!(e.japanese_active_clause().is_none());
    }
    for mods in [M::NONE, M::SHIFT, M::CONTROL] {
        for key in arrows {
            assert!(e.japanese_key(key, mods), "{key:?} with {mods:?} reached the editor");
            assert_eq!(e.japanese_preedit().as_deref(), Some("日本語w"));
            assert!(e.japanese_active_clause().is_none());
            assert!(e.buffer.text.is_empty());
        }
    }
    assert!(e.japanese_key(K::Char('o'), M::NONE));
    assert!(e.japanese_key(K::Enter, M::NONE));
    assert_eq!(e.buffer.text.as_str(), "日本語を");
    assert!(e.japanese_preedit().is_none());
}

#[cfg(feature = "ime")]
#[test]
fn japanese_cancellation_never_changes_or_checkpoints_the_document() {
    let mut e = Editor::default();
    e.key(K::Char('i'));
    let plain = serde_json::to_string(&e).unwrap();
    let key = |e: &mut Editor, k| e.japanese_key(k, KeyModifiers::NONE);
    assert!(key(&mut e, K::F(2)));
    for c in "gakkou ".chars() {
        assert!(key(&mut e, K::Char(c)));
    }
    assert_eq!(e.japanese_preedit().as_deref(), Some("学校"));
    assert!(key(&mut e, K::Esc));
    assert_eq!(e.japanese_preedit().as_deref(), Some("がっこう"));
    assert!(e.menu_rows(5).is_empty());
    assert!(key(&mut e, K::Backspace));
    assert_eq!(e.japanese_preedit().as_deref(), Some("がっこ"));
    assert_eq!(serde_json::to_string(&e).unwrap(), plain);
    assert!(key(&mut e, K::Esc));
    assert!(!key(&mut e, K::Esc));
    e.key(K::Esc);
    assert!(e.mode() == Mode::Normal && !e.japanese_enabled());
    e.key(K::Char('i'));
    assert!(key(&mut e, K::F(2)));
    assert!(key(&mut e, K::Char('a')));
    assert!(key(&mut e, K::Esc));
    assert!(key(&mut e, K::F(2)));
    assert!(!key(&mut e, K::Char('a')));
    e.key(K::Char('a'));
    assert_eq!(e.buffer.text.as_str(), "a");
}

#[cfg(feature = "ime")]
#[test]
fn japanese_input_converts_phrases_and_preserves_unconverted_kana() {
    let mut e = Editor::default();
    e.key(K::Char('i'));
    let key = |e: &mut Editor, k| e.japanese_key(k, KeyModifiers::NONE);
    assert!(key(&mut e, K::F(2)));
    for c in "konnichiha,".chars() {
        assert!(key(&mut e, K::Char(c)));
    }
    assert!(key(&mut e, K::Enter));
    for c in "nihongowokakimasu.".chars() {
        assert!(key(&mut e, K::Char(c)));
    }
    assert!(key(&mut e, K::Enter));
    assert_eq!(e.buffer.text.as_str(), "こんにちは、日本語を書きます。");
    assert!(key(&mut e, K::Char('n')));
    assert!(key(&mut e, K::Enter));
    assert!(e.buffer.text.ends_with('ん'));
}

#[cfg(feature = "ime")]
#[test]
fn japanese_live_conversion_keeps_the_readable_prefix_before_an_unfinished_syllable() {
    let mut e = Editor::default();
    assert!(e.japanese_key(K::F(2), KeyModifiers::NONE));
    for c in "nihongononyuuryokumoiikanj".chars() {
        assert!(e.japanese_key(K::Char(c), KeyModifiers::NONE));
    }
    let preview = e.japanese_preedit().unwrap();
    assert!(preview.starts_with("日本語の"), "{preview}");
    assert!(preview.ends_with('j'), "{preview}");
    assert!(e.buffer.text.is_empty());
    assert!(e.japanese_key(K::Char('i'), KeyModifiers::NONE));
    let preview = e.japanese_preedit().unwrap().into_owned();
    assert!(preview.starts_with("日本語の") && !preview.contains('j'), "{preview}");
    assert!(e.japanese_key(K::Enter, KeyModifiers::NONE));
    assert_eq!(e.buffer.text.as_str(), preview);
}

#[cfg(feature = "ime")]
#[test]
fn japanese_live_preview_and_english_space_commit_the_displayed_text() {
    use KeyModifiers as M;
    let mut e = Editor::default();
    e.key(K::Char('i'));
    assert!(e.japanese_key(K::F(2), M::NONE));
    for (raw, preview, confirm, expected) in [
        ("henkan", "変換", K::Enter, "変換"),
        ("test", "test", K::Char(' '), "変換test "),
        ("GitHub", "GitHub", K::Enter, "変換test GitHub"),
    ] {
        let before = e.buffer.text.to_string();
        for c in raw.chars() {
            assert!(e.japanese_key(K::Char(c), M::NONE));
        }
        assert_eq!(e.japanese_preedit().as_deref(), Some(preview));
        assert!(e.menu_rows(12).is_empty());
        assert_eq!(e.buffer.text.as_str(), before);
        assert!(e.japanese_key(confirm, M::NONE));
        assert_eq!(e.buffer.text.as_str(), expected);
    }
}

#[cfg(feature = "ime")]
#[test]
fn japanese_shift_space_and_transliteration_use_the_same_preedit() {
    use KeyModifiers as M;
    let mut e = Editor { rows: 4, ..Default::default() };
    e.key(K::Char('i'));
    assert!(e.japanese_key(K::F(2), M::NONE));
    assert!(!e.japanese_key(K::Char('j'), M::CONTROL));
    for c in "Henkan".chars() {
        assert!(e.japanese_key(K::Char(c), M::NONE));
    }
    assert!(e.japanese_key(K::Char(' '), M::SHIFT));
    assert_eq!(e.japanese_preedit().as_deref(), Some("変換"));
    assert!(e.japanese_key(K::Char(' '), M::NONE));
    assert_eq!(e.japanese_preedit().as_deref(), Some("返還"));
    assert!(e.japanese_key(K::Char(' '), M::SHIFT));
    assert_eq!(e.japanese_preedit().as_deref(), Some("変換"));
    for (key, expected) in [('j', "へんかん"), ('k', "ヘンカン")] {
        assert!(e.japanese_key(K::Char(key), M::CONTROL));
        assert_eq!(e.japanese_preedit().as_deref(), Some(expected));
    }
    assert!(e.japanese_key(K::Backspace, M::NONE));
    assert_eq!(e.japanese_preedit().as_deref(), Some("Henkan"));
    assert!(e.japanese_key(K::Char(' '), M::SHIFT));
    assert!(e.japanese_key(K::Char(' '), M::NONE));
    let rows = e.menu_rows(4);
    assert_eq!(rows[0], MenuRow::Candidate { text: "返還".into(), selected: true, digit: '1' });
    assert!(e.japanese_key(K::Char('1'), M::NONE));
    assert_eq!(e.buffer.text.as_str(), "返還");
}

#[cfg(feature = "ime")]
#[test]
fn japanese_symbol_sequences_and_explicit_language_switches() {
    use KeyModifiers as M;
    let mut e = Editor::default();
    assert!(e.japanese_key(K::F(13), M::NONE));
    assert!(e.mode() == Mode::Normal && !e.japanese_enabled());
    assert!(e.japanese_key(K::F(14), M::NONE));
    assert!(e.mode() == Mode::Insert && e.japanese_enabled());
    for (keys, symbol) in
        [("z/", "・"), ("z.", "…"), ("zh", "←"), ("zj", "↓"), ("zk", "↑"), ("zl", "→")]
    {
        for c in keys.chars() {
            assert!(e.japanese_key(K::Char(c), M::NONE));
        }
        assert!(e.japanese_key(K::F(14), M::NONE)); // already in Japanese; preserve preedit
        assert_eq!(e.japanese_preedit().as_deref(), Some(symbol));
        assert!(e.menu_rows(12).is_empty());
        assert!(e.japanese_key(K::Enter, M::NONE));
    }
    for c in "nihongo".chars() {
        assert!(e.japanese_key(K::Char(c), M::NONE));
    }
    assert_eq!(e.japanese_preedit().as_deref(), Some("日本語"));
    assert!(e.japanese_key(K::F(13), M::NONE));
    assert!(!e.japanese_enabled());
    assert_eq!(e.buffer.text.as_str(), "・…←↓↑→日本語");
    assert!(!e.japanese_key(K::Char('b'), M::NONE));
    e.key(K::Char('b'));
    assert_eq!(e.buffer.text.as_str(), "・…←↓↑→日本語b");
}

#[cfg(feature = "ime")]
#[test]
fn japanese_punctuation_opens_candidates_and_fullwidth_input_stays_halfwidth() {
    use KeyModifiers as M;
    let mut e = Editor { rows: 12, ..Default::default() };
    e.key(K::Char('i'));
    assert!(e.japanese_key(K::F(2), M::NONE));
    for (raw, suffix) in
        [("henkan,", '、'), ("henkan.", '。'), ("henkan？", '？'), ("henkan！", '！')]
    {
        for c in raw.chars() {
            assert!(e.japanese_key(K::Char(c), M::NONE));
        }
        assert_eq!(e.japanese_preedit().unwrap(), format!("変換{suffix}"));
        assert!(
            e.menu_rows(12).iter().all(
                |row| matches!(row, MenuRow::Candidate { text, .. } if text.ends_with(suffix))
            )
        );
        assert!(!e.menu_rows(12).is_empty());
        assert!(e.japanese_key(K::Esc, M::NONE));
        assert!(e.japanese_key(K::Esc, M::NONE));
    }
    assert!(e.buffer.text.is_empty());
    for c in "ａＢ１２".chars() {
        assert!(e.japanese_key(K::Char(c), M::NONE));
    }
    assert_eq!(e.japanese_preedit().as_deref(), Some("aB12"));
    assert!(e.japanese_key(K::Enter, M::NONE));
    assert_eq!(e.buffer.text.as_str(), "aB12");
}

#[cfg(feature = "ime")]
#[test]
fn typing_after_japanese_punctuation_confirms_the_selected_candidate() {
    use KeyModifiers as M;
    let mut e = Editor { rows: 12, ..Default::default() };
    assert!(e.japanese_key(K::F(2), M::NONE));
    for c in "nihongo. ".chars() {
        assert!(e.japanese_key(K::Char(c), M::NONE));
    }
    let selected = e.japanese_preedit().unwrap().into_owned();
    assert_ne!(selected, "日本語。");
    assert!(selected.ends_with('。'));
    assert!(e.buffer.text.is_empty());
    for c in "henkan".chars() {
        assert!(e.japanese_key(K::Char(c), M::NONE));
    }
    assert_eq!(e.buffer.text.as_str(), selected);
    assert_eq!(e.japanese_preedit().as_deref(), Some("変換"));
    assert!(e.japanese_active_clause().is_none());
    assert!(e.japanese_key(K::Enter, M::NONE));
    assert_eq!(e.buffer.text.as_str(), format!("{selected}変換"));
    e.key(K::Esc);
    e.key(K::Char('u'));
    assert_eq!(e.buffer.text.as_str(), selected);
    e.key(K::Char('u'));
    assert!(e.buffer.text.is_empty());
    e.key(K::Char('U'));
    assert_eq!(e.buffer.text.as_str(), selected);
    e.key(K::Char('U'));
    assert_eq!(e.buffer.text.as_str(), format!("{selected}変換"));
}

#[cfg(feature = "ime")]
#[test]
fn japanese_tabs_cycle_over_literal_runs_in_both_directions() {
    use KeyModifiers as M;
    let mut e = Editor::default();
    assert!(e.japanese_key(K::F(2), M::NONE));
    for c in "nihongoXhenkanYgakkou".chars() {
        let mods = if c.is_ascii_uppercase() { M::SHIFT } else { M::NONE };
        assert!(e.japanese_key(K::Char(c), mods));
    }
    for (mods, clauses) in
        [(M::NONE, ["変換", "学校", "日本語"]), (M::SHIFT, ["学校", "変換", "日本語"])]
    {
        for clause in clauses {
            assert!(e.japanese_key(K::Tab, mods));
            let text = e.japanese_preedit().unwrap();
            assert_eq!(text, "日本語X変換Y学校");
            assert_eq!(&text[e.japanese_active_clause().unwrap()], clause);
            assert!(e.buffer.text.is_empty());
        }
    }
}

#[cfg(feature = "ime")]
#[test]
fn japanese_clause_focus_resize_and_cancel_leave_the_buffer_untouched() {
    use KeyModifiers as M;
    let mut e = Editor { rows: 12, ..Default::default() };
    e.key(K::Char('i'));
    assert!(e.japanese_key(K::F(2), M::NONE));
    for c in "kyouhaiitenkidesune".chars() {
        assert!(e.japanese_key(K::Char(c), M::NONE));
    }
    let focused =
        |e: &Editor| e.japanese_preedit().unwrap()[e.japanese_active_clause().unwrap()].to_owned();
    let live = e.japanese_preedit().unwrap().into_owned();
    assert!(e.japanese_key(K::BackTab, M::SHIFT));
    assert_eq!(focused(&e), "天気ですね");
    assert!(e.japanese_key(K::Tab, M::NONE));
    assert_eq!(focused(&e), "強はいい");
    assert!(e.japanese_key(K::Up, M::NONE));
    assert_eq!(focused(&e), "強はいい");
    assert!(e.japanese_key(K::Tab, M::NONE));
    assert_eq!(e.japanese_preedit().unwrap(), live);
    assert_eq!(focused(&e), "天気ですね");
    assert!(e.japanese_key(K::BackTab, M::NONE));
    assert_eq!(focused(&e), "強はいい");
    assert!(e.japanese_key(K::Char(' '), M::NONE));
    let edited = focused(&e);
    assert_ne!(edited, "強はいい");
    assert!(e.japanese_key(K::Down, M::NONE));
    assert_eq!(focused(&e), "天気ですね");
    assert!(e.japanese_preedit().unwrap().starts_with(&edited));
    let snapshot = |e: &mut Editor| {
        (e.japanese_preedit().map(Cow::into_owned), e.japanese_active_clause(), e.menu_rows(12))
    };
    let before = snapshot(&mut e);
    for back in [K::Tab, K::BackTab] {
        assert!(e.japanese_key(back, M::SHIFT));
        assert_eq!(focused(&e), edited);
        assert!(e.japanese_key(back, M::SHIFT));
        assert_eq!(snapshot(&mut e), before);
        assert!(e.japanese_key(K::Tab, M::NONE));
        assert_eq!(focused(&e), edited);
        assert!(e.japanese_key(K::Tab, M::NONE));
        assert_eq!(snapshot(&mut e), before);
    }
    for (key, modifiers) in [
        (K::Down, M::NONE),
        (K::Char('l'), M::CONTROL),
        (K::Char(';'), M::CONTROL),
        (K::Char('\''), M::CONTROL),
        (K::Home, M::NONE),
    ] {
        assert!(e.japanese_key(key, modifiers));
        assert_eq!(snapshot(&mut e), before);
        assert!(e.buffer.text.is_empty());
    }
    assert!(e.japanese_key(K::Up, M::NONE));
    assert_eq!(focused(&e), edited);
    assert!(e.japanese_key(K::Left, M::NONE));
    assert_eq!(focused(&e), "強杯");
    assert!(e.japanese_key(K::Right, M::NONE));
    assert_eq!(focused(&e), "強はいい");
    assert!(e.japanese_key(K::Esc, M::NONE));
    assert_eq!(e.japanese_preedit().as_deref(), Some("きょうはいいてんきですね"));
    assert!(e.japanese_active_clause().is_none());
    assert!(e.buffer.text.is_empty());
    assert!(e.japanese_key(K::Esc, M::NONE));
    assert!(!e.japanese_key(K::Tab, M::NONE));
}

#[test]
fn japanese_word_motions_distinguish_scripts_but_long_words_join_them() {
    for (keys, selected) in [
        ("wy", "日本語"),
        ("2wy", "を"),
        ("3ey", "テスト"),
        ("Wby", "テスト"),
        ("Ey", "日本語をテスト"),
        ("glBy", "Rust"),
        ("v2wy", "日本語を"),
    ] {
        let mut e = Editor {
            buffer: Buffer {
                text: "日本語をテストRust".to_owned().into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut register = Vec::new();
        for c in keys.chars() {
            e.key_with_register(K::Char(c), &mut register);
        }
        assert_eq!(register, [selected], "{keys}");
    }
}
