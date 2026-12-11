use std::{ops::Range, result, sync::LazyLock, thread::spawn};

use async_channel::{Sender, bounded, unbounded};
use textlint_v8::{LintMessage, Textlint};
use unicode_segmentation::UnicodeSegmentation;

use crate::review::Finding;

type Result = result::Result<Vec<Finding>, String>;
type Request = (String, Sender<(String, Result)>);

// An isolate is thread-affine. Keep it warm on one thread, off the UI executor.
static WORKER: LazyLock<Sender<Request>> = LazyLock::new(|| {
    let (send, receive) = unbounded::<Request>();
    spawn(move || {
        let mut engine = Textlint::new();
        while let Ok((text, reply)) = receive.recv_blocking() {
            if reply.is_closed() {
                continue;
            }
            let result = engine
                .as_mut()
                .map_err(|_| "Could not initialize textlint.")
                .and_then(|engine| {
                    engine
                        .lint(&text, "buffer.md")
                        .map_err(|_| "textlint could not lint this buffer.")
                })
                .map(|result| resolve(&text, result.messages))
                .map_err(str::to_owned);
            let _ = reply.try_send((text, result));
        }
    });
    send
});

pub async fn lint(text: String) -> (String, Result) {
    let (reply, response) = bounded(1);
    if let Err(err) = WORKER.try_send((text, reply)) {
        return (err.into_inner().0, Err("textlint worker stopped.".into()));
    }
    response
        .recv()
        .await
        .unwrap_or_else(|_| (String::new(), Err("textlint worker stopped.".into())))
}

fn resolve(text: &str, messages: Vec<LintMessage>) -> Vec<Finding> {
    let mut bytes = Vec::new();
    for (byte, ch) in text.char_indices() {
        bytes.push(Some(byte));
        if ch.len_utf16() == 2 {
            bytes.push(None);
        }
    }
    bytes.push(Some(text.len()));
    let to_bytes = |[start, end]: [usize; 2]| -> Option<Range<usize>> {
        (start <= end).then_some(())?;
        Some(bytes.get(start).copied().flatten()?..bytes.get(end).copied().flatten()?)
    };
    let graphemes: Vec<_> = text
        .grapheme_indices(true)
        .map(|(byte, _)| byte)
        .chain([text.len()])
        .collect();
    messages
        .into_iter()
        .filter_map(|message| {
            let &[start, end] = message.range.as_slice() else { return None };
            if start > end {
                return None;
            }
            // A rule may mark only one UTF-16 code unit of a surrogate pair.
            // Expand the display range, but never round a proposed edit.
            let start = bytes.get(start)?.unwrap_or_else(|| bytes[start - 1].unwrap());
            let end = bytes.get(end)?.unwrap_or_else(|| bytes[end + 1].unwrap());
            // Point diagnostics (including at EOF) need a visible grapheme to mark.
            let start = graphemes
                .partition_point(|&at| at <= start)
                .saturating_sub(1)
                .min(graphemes.len().saturating_sub(2));
            let end = graphemes
                .partition_point(|&at| at < end)
                .max((start + 1).min(graphemes.len() - 1));
            Some(Finding {
                range: graphemes[start]..graphemes[end],
                reason: message.message,
                fix: message.fix.and_then(|fix| Some((to_bytes(fix.range)?, fix.text))),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;
    use untitled_core::editor::Editor;

    use super::*;
    use crate::review::{Review, Source};

    #[test]
    fn lint_jumps_to_diagnostic_and_applies_only_its_distinct_fix() {
        let text = "😀 三回試します。\n\n次に四回試します。";
        let mut engine = Textlint::new().unwrap();
        let findings = resolve(text, engine.lint(text, "buffer.md").unwrap().messages);
        let mut editor = Editor::default();
        editor.replace(0, 0, text);
        let mut review = Review::start(&mut editor, 0..text.len(), Source::Textlint);
        review.finish(&mut editor.buffer, text, Ok(findings));
        review.step(&mut editor, true);
        assert_eq!(&editor.buffer.text[review.marks()[0].0.clone()], "😀");
        review.decide(&mut editor, false);
        review.step(&mut editor, true);
        assert_eq!(editor.buffer.head, 5);
        assert_eq!(&editor.buffer.text[review.marks()[0].0.clone()], "三");
        review.decide(&mut editor, true);
        assert_eq!(editor.buffer.text.as_str(), "😀 3回試します。\n\n次に四回試します。");
        assert_eq!(&editor.buffer.text[review.marks()[0].0.clone()], "四");
        editor.key_with_register(KeyCode::Char('u'), &mut Vec::new());
        assert_eq!(editor.buffer.text.as_str(), text);
        assert_eq!(review.marks().len(), 1);

        let findings = resolve(text, engine.lint(text, "buffer.md").unwrap().messages);
        let mut review = Review::start(&mut editor, 0..text.len(), Source::Textlint);
        review.finish(&mut editor.buffer, text, Ok(findings));
        // Editing 回 leaves the marked 三 intact but invalidates its wider fix.
        let unit = text.find('回').unwrap();
        assert!(editor.apply_review_edit(unit..unit + '回'.len_utf8(), "回", "度"));
        let marks: Vec<_> = review
            .marks()
            .into_iter()
            .map(|(range, _)| &editor.buffer.text[range])
            .collect();
        assert!(!marks.contains(&"三"));
        assert!(marks.contains(&"四"));
    }
}
