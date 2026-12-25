use std::{
    path::PathBuf,
    result,
    sync::{
        Arc, LazyLock, Weak, mpsc,
        mpsc::{RecvTimeoutError, SendError, channel},
    },
    thread::spawn,
    time::Duration,
};

use async_channel::{Sender, bounded};
use textlint_v8::{LintMessage, Textlint};
use tokio::runtime::Builder;
use untitled_review::{Finding, Graphemes, ProjectEdits};

type Result = result::Result<Vec<Finding>, String>;
type Request = (Arc<String>, Sender<(Arc<String>, Result)>);

// Create, reuse and drop the V8 isolate on the same thread.
static WORKER: LazyLock<mpsc::Sender<Request>> = LazyLock::new(|| {
    let (send, receive) = channel::<Request>();
    spawn(move || {
        let mut cached = None;
        loop {
            let (text, reply) = match receive.recv_timeout(Duration::from_mins(5)) {
                Ok(request) => request,
                Err(RecvTimeoutError::Timeout) => {
                    cached = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            if reply.is_closed() {
                continue;
            }
            let engine = cached.get_or_insert_with(Textlint::new);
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
            if let Ok(engine) = engine {
                engine.request_gc();
            }
        }
    });
    send
});

pub async fn lint(text: Arc<String>) -> (Arc<String>, Result) {
    let (reply, response) = bounded(1);
    if let Err(SendError((text, _))) = WORKER.send((text, reply)) {
        return (text, Err("textlint worker stopped.".into()));
    }
    response
        .recv()
        .await
        .unwrap_or_else(|_| (Arc::default(), Err("textlint worker stopped.".into())))
}

pub fn lint_project(
    files: impl Iterator<Item = (PathBuf, Option<Arc<String>>)>,
    run: &Weak<()>,
) -> (Vec<ProjectEdits<Finding>>, usize) {
    let runtime = Builder::new_current_thread().build().unwrap();
    let mut results = Vec::new();
    let mut skipped = 0;
    for (path, text) in files {
        if run.strong_count() == 0 {
            break;
        }
        let Some(text) = text else {
            skipped += 1;
            continue;
        };
        let (text, result) = runtime.block_on(lint(text));
        match result {
            Ok(changes) if !changes.is_empty() => {
                results.push(ProjectEdits { path, text, changes });
            }
            Ok(_) => (),
            Err(_) => skipped += 1,
        }
    }
    (results, skipped)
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
    let graphemes = Graphemes::new(text);
    let exact = |[start, end]: [usize; 2]| {
        let &Some(start) = bytes.get(start)? else { return None };
        let &Some(end) = bytes.get(end)? else { return None };
        graphemes.exact(start..end)
    };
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
            Some(Finding {
                range: graphemes.covering(start..end),
                reason: format!("{} · {}", message.message, message.rule_id),
                fix: message.fix.and_then(|fix| Some((exact(fix.range)?, fix.text))),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn project_lint_keeps_the_shared_snapshot() {
        let text = Arc::new(String::from("三回試します。"));
        let run = Arc::new(());
        let files = [(PathBuf::from("test.md"), Some(text.clone()))];
        let (results, skipped) = lint_project(files.into_iter(), &Arc::downgrade(&run));
        assert_eq!(skipped, 0);
        assert!(Arc::ptr_eq(&results[0].text, &text));
    }

    use crossterm::event::KeyCode;
    use untitled_app::editor::Editor;
    use untitled_assistant::ed::decide_review;

    use super::*;
    use crate::review::Review;

    #[test]
    fn partial_graphemes_are_highlighted_but_not_replaced() {
        use textlint_v8::{LintFix, LintLocation, LintPosition};

        let text = "😀e\u{301}猫";
        let messages = [[0, 1], [2, 3], [5, 5]].map(|range| LintMessage {
            rule_id: "test".into(),
            message: "test".into(),
            index: range[0],
            line: 1,
            column: range[0] + 1,
            severity: 1,
            range: range.into(),
            loc: LintLocation {
                start: LintPosition { line: 1, column: range[0] + 1 },
                end: LintPosition { line: 1, column: range[1] + 1 },
            },
            fix: Some(LintFix { range, text: "!".into() }),
        });
        let findings = resolve(text, messages.into());
        assert_eq!(
            findings.iter().map(|f| f.fix.is_some()).collect::<Vec<_>>(),
            [false, false, true]
        );
        let mut editor = Editor::default();
        editor.replace(0, 0, text);
        let mut review = Review::start(&mut editor.buffer);
        review.finish(&mut editor.buffer, text, Ok(findings));
        let marks: Vec<_> = review.marks().into_iter().map(|(r, _)| &text[r]).collect();
        assert_eq!(marks, ["😀", "e\u{301}", "猫"]);
    }

    #[test]
    fn lint_jumps_to_diagnostic_and_applies_only_its_distinct_fix() {
        let text = "😀 三回試します。\n\n次に四回試します。";
        let mut engine = Textlint::new().unwrap();
        let findings = resolve(text, engine.lint(text, "buffer.md").unwrap().messages);
        let mut editor = Editor::default();
        editor.replace(0, 0, text);
        let mut review = Review::start(&mut editor.buffer);
        review.finish(&mut editor.buffer, text, Ok(findings));
        review.step(true, |range| editor.set_external_selection(range));
        assert_eq!(&editor.buffer.text()[review.marks()[0].0.clone()], "😀");
        decide_review(&mut review, &mut editor, false);
        review.step(true, |range| editor.set_external_selection(range));
        assert_eq!(editor.buffer.head(), 5);
        assert_eq!(&editor.buffer.text()[review.marks()[0].0.clone()], "三");
        decide_review(&mut review, &mut editor, true);
        assert_eq!(editor.buffer.text(), "😀 3回試します。\n\n次に四回試します。");
        assert_eq!(&editor.buffer.text()[review.marks()[0].0.clone()], "四");
        editor.key_with_register(KeyCode::Char('u'), &mut Vec::new());
        assert_eq!(editor.buffer.text(), text);
        assert_eq!(review.marks().len(), 1);

        let findings = resolve(text, engine.lint(text, "buffer.md").unwrap().messages);
        let mut review = Review::start(&mut editor.buffer);
        review.finish(&mut editor.buffer, text, Ok(findings));
        // Editing 回 leaves the marked 三 intact but invalidates its wider fix.
        let unit = text.find('回').unwrap();
        assert!(editor.apply_review_edits(&[(unit..unit + '回'.len_utf8(), "回", "度")]));
        let marks: Vec<_> = review
            .marks()
            .into_iter()
            .map(|(range, _)| &editor.buffer.text()[range])
            .collect();
        assert!(!marks.contains(&"三"));
        assert!(marks.contains(&"四"));
    }
}
