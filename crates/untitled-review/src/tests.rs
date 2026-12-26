use alloc::{borrow::ToOwned, vec, vec::Vec};

use crossterm::event::KeyCode;
use untitled_app::editor::Editor;

use super::{Finding, Graphemes, Review, changes};

fn lint(editor: &mut Editor, text: &str, fixes: &[(&str, Option<&str>)]) -> Review {
    let mut review = Review::start(&mut editor.buffer);
    let boundaries = Graphemes::new(text);
    let findings = fixes
        .iter()
        .map(|&(quote, replacement)| {
            let at = text.rfind(quote).unwrap();
            let range = boundaries.exact(at..at + quote.len()).unwrap();
            Finding {
                fix: replacement.map(|s| (range.clone(), s.to_owned())),
                range,
                reason: "指摘".into(),
            }
        })
        .collect();
    review.finish(&mut editor.buffer, text, Ok(findings));
    review
}

fn decide(review: &mut Review, editor: &mut Editor, accept: bool) {
    let document = editor.buffer.document_id().clone();
    review
        .decide(&document, editor.buffer.head(), accept, |edits| editor.apply_review_edits(edits));
}

#[test]
fn wrong_document_and_failed_edits_leave_the_finding_pending() {
    let mut editor = Editor::from_text("abc".into());
    let mut review = lint(&mut editor, "abc", &[("abc", Some("ABC"))]);
    let other = Editor::from_text("abc".into());
    assert!(
        review
            .decide(other.buffer.document_id(), 0, true, |_| unreachable!())
            .is_none()
    );
    assert_eq!(review.active_id(), None);
    let result = review.decide(editor.buffer.document_id(), 0, true, |edits| {
        assert_eq!(edits, &[(0..3, "abc", "ABC")]);
        false
    });
    assert!(result.is_none());
    assert_eq!(review.active_id(), Some(0));
    assert_eq!(review.pending_count(), 1);
}

#[test]
fn only_changed_graphemes_are_colored() {
    let before = "**旧👨‍👩‍👧案**を見る";
    let after = "**新👨‍👩‍👧案**を観る";
    let (removed, added) = changes(before, after);
    assert_eq!(removed.into_iter().map(|r| &before[r]).collect::<Vec<_>>(), ["旧", "見"]);
    assert_eq!(added.into_iter().map(|r| &after[r]).collect::<Vec<_>>(), ["新", "観"]);
    let (removed, _) = changes("aか\u{3099}b", "aきb");
    assert_eq!(&"aか\u{3099}b"[removed[0].clone()], "か\u{3099}");
}

#[test]
fn overlapping_marks_keep_the_active_style_only_inside_the_active_range() {
    let text = "abcdefghijk";
    let mut editor = Editor::default();
    editor.replace(0, 0, text);
    let mut review = lint(&mut editor, text, &[("def", None), ("bcdefgh", None), ("fghi", None)]);
    review.follow_cursor(8);
    review.step(false, |range| editor.set_external_selection(range));
    let mut mark = review.mark_at();
    assert_eq!(
        [0, 2, 3, 3, 5, 6, 8, 9].map(&mut mark),
        [None, Some(false), Some(true), Some(true), Some(true), Some(false), Some(false), None],
    );
}

#[test]
fn decisions_target_the_marker_under_the_cursor_not_the_last_preview() {
    let text = "前 abc xyz 後";
    let mut editor = Editor::default();
    editor.replace(0, 0, text);
    let mut review = lint(&mut editor, text, &[("abc", Some("ABC")), ("xyz", Some("XYZ"))]);
    let first = text.find("abc").unwrap();
    let second = text.find("xyz").unwrap();
    editor.set_external_selection(first + 1..first + 1);
    review.follow_cursor(editor.buffer.head());
    assert_eq!(review.marks(), [(first..first + 3, true), (second..second + 3, false)]);
    editor.set_external_selection(first + 3..first + 3);
    decide(&mut review, &mut editor, true);
    assert_eq!(editor.buffer.text(), text);
    assert_eq!(review.marks().len(), 2);
    editor.set_external_selection(second..second);
    review.visible = false;
    decide(&mut review, &mut editor, false);
    assert_eq!(review.marks().len(), 2);
    review.visible = true;
    decide(&mut review, &mut editor, false);
    assert_eq!(review.marks(), [(first..first + 3, false)]);
    editor.set_external_selection(first + 2..first + 2);
    decide(&mut review, &mut editor, true);
    assert_eq!(editor.buffer.text(), "前 ABC xyz 後");
}

#[test]
fn review_skips_declined_and_accepted_findings_even_after_undo() {
    let text = "**試験公開**\n事前にあらかじめ\n事前にあらかじめ\n\n事前にあらかじめ\n\n参加者を絞ります。";
    let mut editor = Editor::default();
    editor.apply_review_edits(&[(0..0, "", text)]);
    let mut review = lint(
        &mut editor,
        text,
        &[("事前にあらかじめ", Some("事前に")), ("参加者を絞ります。", None)],
    );
    assert_eq!(review.marks().len(), 2);
    review.step(false, |range| editor.set_external_selection(range));
    decide(&mut review, &mut editor, false);
    assert_eq!(editor.buffer.text(), text);
    review.step(true, |range| editor.set_external_selection(range));
    decide(&mut review, &mut editor, true);
    assert_eq!(editor.buffer.text(), text.replace("\n\n事前にあらかじめ\n\n", "\n\n事前に\n\n"));
    assert!(review.marks().is_empty());
    editor.key_with_register(KeyCode::Char('u'), &mut Vec::new());
    assert_eq!(editor.buffer.text(), text);
    assert!(review.marks().is_empty());
}

#[test]
fn review_follows_untouched_quotes_through_edits_and_undo() {
    let text = "**試験公開**\n参加者を絞ります。\n事前にあらかじめ";
    let mut editor = Editor::default();
    editor.replace(0, 0, text);
    let mut review = lint(
        &mut editor,
        text,
        &[
            ("**試験公開**", Some("**先行公開**")),
            ("参加者を絞ります。", None),
            ("事前にあらかじめ", Some("事前に")),
        ],
    );
    let keys = |editor: &mut Editor, chars: &str| {
        let mut register = Vec::new();
        for c in chars.chars() {
            editor.key_with_register(KeyCode::Char(c), &mut register);
        }
    };
    review.step(true, |range| editor.set_external_selection(range));
    keys(&mut editor, "rX");
    let at = editor.buffer.text().find("事前に").unwrap();
    editor.set_external_selection(at..at);
    editor.replace(at, at, "前置き："); // Insert right at the start of a finding.
    let quotes = |review: &Review, editor: &Editor| {
        review
            .marks()
            .into_iter()
            .map(|(r, _)| editor.buffer.text()[r].to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(quotes(&review, &editor), ["参加者を絞ります。", "事前にあらかじめ"]);
    keys(&mut editor, "uu");
    assert_eq!(editor.buffer.text(), text);
    assert_eq!(quotes(&review, &editor), ["参加者を絞ります。", "事前にあらかじめ"]);
    review.step(true, |range| editor.set_external_selection(range));
    assert_eq!(editor.buffer.head(), text.find("参加者").unwrap());
    review.step(true, |range| editor.set_external_selection(range));
    decide(&mut review, &mut editor, true);
    assert_eq!(editor.buffer.text(), "**試験公開**\n参加者を絞ります。\n事前に");
}

#[test]
fn pending_lint_rejects_a_changed_buffer() {
    let mut editor = Editor::default();
    let text = "前\nabc xyz";
    editor.replace(0, 0, text);
    let mut review = Review::<()>::start(&mut editor.buffer);
    assert!(review.marks().is_empty());
    editor.replace(0, 0, "新");
    review.finish(&mut editor.buffer, text, Ok(vec![]));
    assert!(review.marks().is_empty());
    assert!(matches!(review.preview().status, super::Status::Changed));
}
